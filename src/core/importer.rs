use std::collections::{HashMap, HashSet};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use aes_gcm::aead::Aead;
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use anyhow::{Context, Result, anyhow, bail};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD as BASE64_STD, URL_SAFE_NO_PAD};
use serde::Deserialize;
use serde_json::Value;

use crate::bridge::upstream::parse_upstream_url;
use crate::core::models::{
    AccountRecord, BRIDGE_PORT_MAX, BRIDGE_PORT_MIN, BridgeMode, BrowserRegistrySummary,
    DeviceProfile, OAuthToken, ProxyNode,
};
use crate::core::storage::Store;

/// 已知已清退或标记离线特征，导入时自动标红禁用防误用。
fn detect_risky_upstream(_url: &str, name: &str, retired: bool) -> Option<&'static str> {
    if retired {
        return Some("已在代理台账中标记清退，默认禁用");
    }
    let lower = name.to_ascii_lowercase();
    if lower.contains("retired") || lower.ends_with("-down") {
        return Some("节点名称标记为离线/清退，已默认禁用");
    }
    None
}

#[derive(Deserialize)]
struct LegacyRelayEntry {
    listen: Option<u16>,
    proxy: String,
    hop: Option<String>,
    name: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BrowserRegistryFile {
    proxies: HashMap<String, BrowserRegistryProxy>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BrowserRegistryProxy {
    listen_port: u16,
    upstream: String,
    #[serde(default)]
    hop: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    nature: Option<String>,
    #[serde(default)]
    external_relay: Option<String>,
    #[serde(default)]
    default_country: Option<String>,
    #[serde(default)]
    retired: Option<bool>,
    #[serde(default)]
    last_probe: Option<BrowserRegistryProbe>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BrowserRegistryProbe {
    #[serde(default)]
    exit_ip: Option<String>,
    #[serde(default)]
    latency_ms: Option<u64>,
    #[serde(default)]
    country_code: Option<String>,
    #[serde(default)]
    isp: Option<String>,
}

/// 快速扫描指定外部浏览器台账 `registry.json` 并统计此刻正在本机监听的 108XX 桥接端口数。
pub fn detect_browser_registry(path: &Path) -> BrowserRegistrySummary {
    let now = chrono::Utc::now().timestamp();
    let path_str = path.display().to_string();
    let Ok(raw) = std::fs::read_to_string(path) else {
        return BrowserRegistrySummary {
            registry_path: path_str,
            exists: false,
            total_nodes: 0,
            active_108xx_ports: 0,
            detected_at: now,
        };
    };
    let trimmed = raw.trim_start_matches('\u{feff}');
    let Ok(reg) = serde_json::from_str::<BrowserRegistryFile>(trimmed) else {
        return BrowserRegistrySummary {
            registry_path: path_str,
            exists: true,
            total_nodes: 0,
            active_108xx_ports: 0,
            detected_at: now,
        };
    };

    let total_nodes = reg.proxies.len();
    let mut active_108xx_ports = 0usize;
    for p in reg.proxies.values() {
        let addr = SocketAddr::from(([127, 0, 0, 1], p.listen_port));
        if TcpStream::connect_timeout(&addr, Duration::from_millis(25)).is_ok() {
            active_108xx_ports += 1;
        }
    }

    BrowserRegistrySummary {
        registry_path: path_str,
        exists: true,
        total_nodes,
        active_108xx_ports,
        detected_at: now,
    }
}

/// 一键同步外部浏览器台账 `registry.json` 的桥接配置（保留名称/地区/ISP/性质/实测IP 与 108XX 原端口）。
/// 返回 `(新增数, 更新数, 风险拦截告警列表)`，且已存在节点原地更新元数据不破坏账号 1:1 绑定。
pub fn import_from_browser_registry(
    store: &Store,
    path: &Path,
    mode: BridgeMode,
    default_hop: Option<&str>,
) -> Result<(usize, usize, Vec<String>)> {
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("读取外部代理台账失败: {}", path.display()))?;
    import_browser_registry_str(store, &raw, mode, default_hop)
}

pub fn import_browser_registry_str(
    store: &Store,
    raw: &str,
    mode: BridgeMode,
    default_hop: Option<&str>,
) -> Result<(usize, usize, Vec<String>)> {
    let trimmed = raw.trim_start_matches('\u{feff}').trim();
    let reg: BrowserRegistryFile =
        serde_json::from_str(trimmed).context("解析代理台账 JSON (registry.json) 失败")?;

    let mut entries: Vec<BrowserRegistryProxy> = reg.proxies.into_values().collect();
    entries.sort_by_key(|e| e.listen_port);

    let existing = store.list_proxies()?;
    let mut by_upstream: HashMap<String, ProxyNode> = existing
        .iter()
        .map(|p| (p.upstream_url.trim().to_string(), p.clone()))
        .collect();
    let mut used_ports: HashSet<u16> = existing.iter().map(|p| p.local_port).collect();

    let mut alloc_port = || -> Result<u16> {
        for p in BRIDGE_PORT_MIN..=BRIDGE_PORT_MAX {
            if !used_ports.contains(&p) {
                used_ports.insert(p);
                return Ok(p);
            }
        }
        bail!("10900-10999 端口段已用尽")
    };

    let mut added = 0usize;
    let mut updated = 0usize;
    let mut warnings = Vec::new();

    for e in entries {
        let upstream = e.upstream.trim().to_string();
        if parse_upstream_url(&upstream).is_err() {
            warnings.push(format!("跳过无效上游 (:{})", e.listen_port));
            continue;
        }
        let name = e
            .name
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("relay-{}", e.listen_port));
        let retired = e.retired.unwrap_or(false);
        let risk = detect_risky_upstream(&upstream, &name, retired);
        let hk_known: Option<bool> = None;
        let hop = e
            .hop
            .filter(|s| !s.trim().is_empty())
            .or_else(|| default_hop.filter(|s| !s.trim().is_empty()).map(str::to_string));

        let probe_exit = e
            .last_probe
            .as_ref()
            .and_then(|p| p.exit_ip.clone())
            .filter(|s| !s.trim().is_empty() && !s.contains("已清退"));
        let country = e
            .last_probe
            .as_ref()
            .and_then(|p| p.country_code.clone())
            .filter(|s| !s.trim().is_empty())
            .or(e.default_country.filter(|s| !s.trim().is_empty()));
        let isp = e
            .last_probe
            .as_ref()
            .and_then(|p| p.isp.clone())
            .filter(|s| !s.trim().is_empty());
        let latency = e.last_probe.as_ref().and_then(|p| p.latency_ms);
        let nature = e.nature.unwrap_or_default();
        if let Some(msg) = risk {
            warnings.push(format!("{name}: {msg}"));
        }

        if let Some(mut old) = by_upstream.get(&upstream).cloned() {
            old.name = name;
            old.local_hop = hop;
            old.external_port = Some(e.listen_port);
            old.bridge_mode = mode;
            if !nature.is_empty() {
                old.nature = nature;
            }
            if country.is_some() {
                old.country_code = country;
            }
            if isp.is_some() {
                old.isp = isp;
            }
            if e.external_relay.is_some() {
                old.external_relay = e.external_relay;
            }
            if old.last_egress_ip.is_none() {
                old.last_egress_ip = probe_exit;
            }
            if old.last_latency_ms.is_none() {
                old.last_latency_ms = latency;
            }
            if let Some(hk) = hk_known {
                old.hk_redirected = Some(hk);
            }
            if let Some(msg) = risk {
                old.enabled = false;
                old.notes = msg.to_string();
            }
            old.source = "browser_registry".to_string();
            store.upsert_proxy(&old)?;
            by_upstream.insert(upstream, old);
            updated += 1;
        } else {
            let local_port = alloc_port()?;
            let node = ProxyNode {
                id: uuid::Uuid::new_v4().to_string(),
                name,
                local_port,
                upstream_url: upstream.clone(),
                local_hop: hop,
                prefer_ipv6_local_dns: false,
                nature,
                enabled: risk.is_none(),
                bridge_mode: mode,
                external_port: Some(e.listen_port),
                country_code: country,
                isp,
                external_relay: e.external_relay,
                source: "browser_registry".to_string(),
                last_egress_ip: probe_exit,
                last_latency_ms: latency,
                hk_redirected: hk_known,
                last_checked_at: None,
                last_error: None,
                notes: risk.unwrap_or("").to_string(),
            };
            store.upsert_proxy(&node)?;
            by_upstream.insert(upstream, node);
            added += 1;
        }
    }

    Ok((added, updated, warnings))
}

/// 从外部 `registry.json`、`relays.json` 或多行代理文本导入出口节点到数据库。
pub fn import_proxies_from_text(
    store: &Store,
    raw: &str,
    default_hop: Option<&str>,
) -> Result<(usize, usize, Vec<String>)> {
    let trimmed = raw.trim_start_matches('\u{feff}').trim();
    if trimmed.is_empty() {
        bail!("导入内容为空");
    }

    // 自动识别外部浏览器台账 registry.json 格式
    if trimmed.starts_with('{') && trimmed.contains("\"proxies\"") {
        return import_browser_registry_str(store, trimmed, BridgeMode::Managed, default_hop);
    }

    let existing = store.list_proxies()?;
    let mut existing_upstreams: HashSet<String> = existing
        .iter()
        .map(|p| p.upstream_url.trim().to_string())
        .collect();
    let mut used_ports: HashSet<u16> = existing.iter().map(|p| p.local_port).collect();

    let mut alloc_port = || -> Result<u16> {
        for p in BRIDGE_PORT_MIN..=BRIDGE_PORT_MAX {
            if !used_ports.contains(&p) {
                used_ports.insert(p);
                return Ok(p);
            }
        }
        bail!("10900-10999 端口段已用尽")
    };

    let mut candidates: Vec<(String, String, Option<String>, Option<u16>, &'static str)> = Vec::new();
    let mut warnings = Vec::new();

    if trimmed.starts_with('[') {
        let entries: Vec<LegacyRelayEntry> =
            serde_json::from_str(trimmed).context("解析 relays.json 数组失败")?;
        for (idx, e) in entries.into_iter().enumerate() {
            let label = e.name.unwrap_or_else(|| {
                if let Some(lp) = e.listen {
                    format!("relay-{lp}")
                } else {
                    format!("relay-{}", idx + 1)
                }
            });
            let hop = e
                .hop
                .filter(|s| !s.trim().is_empty())
                .or_else(|| default_hop.filter(|s| !s.trim().is_empty()).map(str::to_string));
            candidates.push((label, e.proxy, hop, e.listen, "relays_json"));
        }
    } else {
        for (idx, line) in trimmed.lines().enumerate() {
            let l = line.trim();
            if l.is_empty() || l.starts_with('#') {
                continue;
            }
            // 仅当 `|` 左侧不包含协议且右侧看似代理串时当作 `name|url`；避免误拆 `host|port|user|pass`
            let (explicit_name, url_raw) = if let Some((n, u)) = l.split_once('|') {
                if !n.contains("://") && !u.contains('|') && (u.contains("://") || u.contains(':')) {
                    (Some(n.trim().to_string()), u.trim().to_string())
                } else {
                    (None, l.to_string())
                }
            } else {
                (None, l.to_string())
            };
            let parsed_opt = parse_upstream_url(&url_raw).ok();
            let name = explicit_name
                .filter(|s| !s.is_empty())
                .or_else(|| parsed_opt.as_ref().and_then(|p| p.remark.clone()))
                .unwrap_or_else(|| {
                    parsed_opt
                        .as_ref()
                        .map(|p| format!("{}-{}", p.host, p.port))
                        .unwrap_or_else(|| format!("proxy-{}", idx + 1))
                });
            let canonical_url = parsed_opt
                .as_ref()
                .map(|p| p.to_canonical_url())
                .unwrap_or(url_raw);
            candidates.push((
                name,
                canonical_url,
                default_hop.filter(|s| !s.trim().is_empty()).map(str::to_string),
                None,
                "manual",
            ));
        }
    }

    let mut added = 0usize;
    let mut skipped = 0usize;

    for (name, url, hop, ext_port, src) in candidates {
        let Ok(parsed) = parse_upstream_url(&url) else {
            warnings.push(format!("跳过无效代理格式: {name}"));
            skipped += 1;
            continue;
        };
        let canonical = parsed.to_canonical_url();
        if existing_upstreams.contains(canonical.trim()) || existing_upstreams.contains(url.trim()) {
            skipped += 1;
            continue;
        }
        let port = alloc_port()?;
        let risk = detect_risky_upstream(&canonical, &name, false);
        let url = canonical;
        let enabled = risk.is_none();
        let notes = risk.unwrap_or("").to_string();
        if let Some(msg) = risk {
            warnings.push(format!("{name}: {msg}"));
        }
        let node = ProxyNode {
            id: uuid::Uuid::new_v4().to_string(),
            name,
            local_port: port,
            upstream_url: url.trim().to_string(),
            local_hop: hop,
            prefer_ipv6_local_dns: false,
            nature: String::new(),
            enabled,
            bridge_mode: BridgeMode::Managed,
            external_port: ext_port,
            country_code: None,
            isp: None,
            external_relay: None,
            source: src.to_string(),
            last_egress_ip: None,
            last_latency_ms: None,
            hk_redirected: None,
            last_checked_at: None,
            last_error: None,
            notes,
        };
        store.upsert_proxy(&node)?;
        existing_upstreams.insert(node.upstream_url);
        added += 1;
    }

    Ok((added, skipped, warnings))
}

#[derive(Clone, Debug)]
pub struct ParsedImportAccount {
    pub email: String,
    pub name: Option<String>,
    pub token: OAuthToken,
    pub device_profile: Option<DeviceProfile>,
    pub notes: Option<String>,
    pub disabled: bool,
    pub disabled_reason: Option<String>,
}

/// 多源账号导入解析统计报告（严格离线解析，不触发并发网络请求）。
#[derive(Clone, Debug, Default)]
pub struct ImportParseReport {
    pub accounts: Vec<ParsedImportAccount>,
    /// 标记为 `pending_oauth` 或仅有邮箱资料、缺少 `refresh_token` 的待授权占位记录数
    pub skipped_pending_oauth: usize,
    /// 含 `refresh_token` 但缺少可离线解析邮箱的记录数
    pub skipped_missing_email: usize,
    /// 解析过程中的非致命提示（如跳过损坏或非目标格式文件）
    pub warnings: Vec<String>,
}

const COCKPIT_DATA_TRANSFER_SCHEMA: &str = "cockpit-tools.data-transfer";
const COCKPIT_ACCOUNT_TRANSFER_SCHEMA: &str = "cockpit-tools.account-transfer";
const COCKPIT_SECURE_KEY_FILE: &str = "secure-account-storage.key";
const COCKPIT_LEGACY_TOKEN_KEY_FILE: &str = "account-token.key";

/// 展开用户输入路径中的首尾引号与 `~/` 主目录前缀。
pub fn expand_user_path(raw: &str) -> PathBuf {
    let trimmed = raw
        .trim()
        .trim_matches('"')
        .trim_matches('\'')
        .trim();
    if trimmed == "~" {
        if let Some(home) = dirs::home_dir() {
            return home;
        }
    } else if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix(r"~\"))
    {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    }
    PathBuf::from(trimmed)
}

/// 按 Cockpit Tools 官方 `data_paths.rs` 优先级只读探测本机 Cockpit Tools 的 Antigravity 账号目录：
/// `COCKPIT_TOOLS_DATA_DIR` -> `~/.cockpit_tools-data-root.json` -> 已存在的 `~/.antigravity_cockpit` -> `~/.cockpit_tools`。
pub fn detect_cockpit_tools_accounts_dir() -> PathBuf {
    if let Ok(env_dir) = std::env::var("COCKPIT_TOOLS_DATA_DIR") {
        let t = env_dir.trim();
        if !t.is_empty() {
            return PathBuf::from(t).join("accounts");
        }
    }
    if let Some(home) = dirs::home_dir() {
        let pref_path = home.join(".cockpit_tools-data-root.json");
        if let Ok(raw) = std::fs::read_to_string(&pref_path) {
            if let Ok(Some(custom_root)) =
                serde_json::from_str::<Option<PathBuf>>(raw.trim_start_matches('\u{feff}').trim())
            {
                if custom_root.is_absolute() {
                    return custom_root.join("accounts");
                }
            }
        }
        let legacy = home.join(".antigravity_cockpit");
        let current = home.join(".cockpit_tools");
        if legacy.is_dir() {
            return legacy.join("accounts");
        }
        return current.join("accounts");
    }
    PathBuf::from("~/.cockpit_tools/accounts")
}

/// 只读探测本机 Antigravity Tools（如 `Antigravity-Manager`）的账号凭据目录：
/// 优先级：`ANTIGRAVITY_TOOLS_DATA_DIR` -> `~/.antigravity_tools/accounts` -> `%APPDATA%/.antigravity_tools/accounts` (Win) /
/// `~/Library/Application Support/antigravity-tools/accounts` (macOS) -> 默认 `~/.antigravity_tools/accounts`。
pub fn detect_antigravity_tools_accounts_dir() -> PathBuf {
    if let Ok(env_dir) = std::env::var("ANTIGRAVITY_TOOLS_DATA_DIR") {
        let trimmed = env_dir.trim();
        if !trimmed.is_empty() {
            let root = expand_user_path(trimmed);
            let sub = root.join("accounts");
            return if sub.is_dir() { sub } else { root };
        }
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(home) = dirs::home_dir() {
        candidates.push(home.join(".antigravity_tools").join("accounts"));
        candidates.push(home.join(".antigravity_tools"));
    }
    if let Some(cfg) = dirs::config_dir() {
        candidates.push(cfg.join(".antigravity_tools").join("accounts"));
        candidates.push(cfg.join("antigravity-tools").join("accounts"));
        candidates.push(cfg.join("Antigravity Tools").join("accounts"));
    }
    for cand in &candidates {
        if cand.is_dir() {
            let sub = cand.join("accounts");
            return if sub.is_dir() { sub } else { cand.clone() };
        }
    }
    dirs::home_dir()
        .map(|h| h.join(".antigravity_tools").join("accounts"))
        .unwrap_or_else(|| PathBuf::from("~/.antigravity_tools/accounts"))
}

/// 校验解析报告是否包含至少一条可入库账号；若为空则返回可读的精确原因。
pub fn ensure_non_empty_import(report: &ImportParseReport) -> Result<()> {
    if !report.accounts.is_empty() {
        return Ok(());
    }
    if report.skipped_pending_oauth > 0 && report.skipped_missing_email == 0 {
        bail!(
            "共识别到 {} 条记录，但均为未完成 OAuth 授权的占位账号（缺少 refresh_token）",
            report.skipped_pending_oauth
        );
    }
    if report.skipped_missing_email > 0 {
        bail!(
            "识别到 {} 条 refresh_token 但缺少邮箱字段；无邮箱单条 Token 请使用「账号导入 → 凭证直录」经代理自动识别邮箱",
            report.skipped_missing_email
        );
    }
    if !report.warnings.is_empty() {
        bail!("{}", report.warnings.join("；"));
    }
    bail!("未找到有效的 Antigravity 账号凭据（需包含 email 与 refresh_token）")
}

/// 生成统一的离线账号导入完成提示文案。
pub fn format_import_summary(added: usize, updated: usize, report: &ImportParseReport) -> String {
    let mut extras = Vec::new();
    if report.skipped_pending_oauth > 0 {
        extras.push(format!(
            "跳过 {} 条待授权占位记录",
            report.skipped_pending_oauth
        ));
    }
    if report.skipped_missing_email > 0 {
        extras.push(format!(
            "跳过 {} 条缺少邮箱条目",
            report.skipped_missing_email
        ));
    }
    if extras.is_empty() {
        format!("账号导入完成（仅落盘，未触发网络刷新）：新增 {added}，更新 {updated}")
    } else {
        format!(
            "账号导入完成（仅落盘，未触发网络刷新）：新增 {added}，更新 {updated}（{}）",
            extras.join("；")
        )
    }
}

/// 解析多源历史账号路径（兼容 Cockpit Tools 本机加密/明文目录、导出的单平台/多平台/全局备份 JSON、
/// 四横线分隔文本文件、Antigravity Tools 账号目录及逐邮箱 JSON）。
/// 严格仅只读解析与本地落盘，绝不修改源目录任何文件，也不触发网络并发刷新。
pub fn parse_accounts_from_path(path: &Path) -> Result<Vec<ParsedImportAccount>> {
    Ok(parse_accounts_from_path_report(path)?.accounts)
}

pub fn parse_accounts_from_path_report(raw_path: &Path) -> Result<ImportParseReport> {
    let raw_str = raw_path.to_string_lossy();
    let expanded = expand_user_path(&raw_str);
    let path = expanded.as_path();

    let mut report = ImportParseReport::default();
    let mut seen_emails = HashSet::new();

    if path.is_dir() {
        // 若用户传入的是数据根目录（如 ~/.cockpit_tools、~/.antigravity_cockpit 或 ~/.antigravity_tools），
        // 自动定位到其下的 `accounts` 子目录，避免误扫其他平台目录（如 codex_accounts）或纯摘要索引 accounts.json。
        let sub_accounts = path.join("accounts");
        let (scan_dir, explicit_root) = if sub_accounts.is_dir() {
            (sub_accounts, Some(path))
        } else {
            (path.to_path_buf(), None)
        };

        let mut files: Vec<PathBuf> = std::fs::read_dir(&scan_dir)
            .with_context(|| format!("读取目录失败: {}", scan_dir.display()))?
            .filter_map(|e| e.ok().map(|ent| ent.path()))
            .filter(|p| {
                p.is_file()
                    && p.extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|s| s.eq_ignore_ascii_case("json") || s.eq_ignore_ascii_case("txt"))
            })
            .collect();
        files.sort();

        for p in files {
            let Ok(content) = std::fs::read_to_string(&p) else {
                continue;
            };
            let decoded = match decode_cockpit_storage_content_if_needed(&content, &p, explicit_root) {
                Ok(Some(plain)) => plain,
                Ok(None) => continue,
                Err(e) => {
                    report.warnings.push(e.to_string());
                    continue;
                }
            };
            let fallback_email = infer_email_from_filename(&p);
            if let Ok(sub) = parse_accounts_from_text_report(&decoded, fallback_email.as_deref()) {
                merge_parse_report(&mut report, sub, &mut seen_emails);
            }
        }
    } else if path.is_file() {
        // 智能容错：若用户选中的是 `<root>/accounts.json`（Cockpit Tools / Antigravity Tools 的纯摘要索引文件），
        // 且同级存在 `<root>/accounts/` 详情目录，自动转向读取 `<root>/accounts/` 真实凭据目录。
        if path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("accounts.json"))
        {
            if let Some(parent) = path.parent() {
                let sibling_accounts_dir = parent.join("accounts");
                let raw_preview = std::fs::read_to_string(path).unwrap_or_default();
                if is_cockpit_account_index_only(&raw_preview) {
                    if sibling_accounts_dir.is_dir() {
                        return parse_accounts_from_path_report(parent);
                    } else {
                        bail!(
                            "accounts.json 仅为账号索引摘要（不含 refresh_token），请选择包含 accounts 子目录的完整数据目录，或在 Cockpit Tools 中使用「导出 JSON」"
                        );
                    }
                }
            }
        }

        let content = std::fs::read_to_string(path)
            .with_context(|| format!("读取文件失败: {}", path.display()))?;
        let decoded = match decode_cockpit_storage_content_if_needed(&content, path, None)? {
            Some(plain) => plain,
            None => bail!("该加密账号文件不属于 Antigravity 平台，已拒绝跨平台导入"),
        };
        let fallback_email = infer_email_from_filename(path);
        let sub = parse_accounts_from_text_report(&decoded, fallback_email.as_deref())?;
        merge_parse_report(&mut report, sub, &mut seen_emails);
    } else {
        bail!("路径不存在: {}", path.display());
    }

    Ok(report)
}

fn merge_parse_report(
    target: &mut ImportParseReport,
    sub: ImportParseReport,
    seen_emails: &mut HashSet<String>,
) {
    target.skipped_pending_oauth += sub.skipped_pending_oauth;
    target.skipped_missing_email += sub.skipped_missing_email;
    for w in sub.warnings {
        if !target.warnings.contains(&w) {
            target.warnings.push(w);
        }
    }
    for item in sub.accounts {
        if seen_emails.insert(item.email.to_ascii_lowercase()) {
            target.accounts.push(item);
        }
    }
}

fn infer_email_from_filename(path: &Path) -> Option<String> {
    let stem = path.file_stem()?.to_str()?.trim();
    let candidate = stem.replace("_at_", "@").replace("_AT_", "@");
    is_probable_email(&candidate).then_some(candidate)
}

fn is_probable_email(value: &str) -> bool {
    let trimmed = value.trim();
    let Some((local, domain)) = trimmed.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && !domain.is_empty()
        && !domain.contains('@')
        && domain.contains('.')
        && !trimmed.contains(char::is_whitespace)
}

fn is_cockpit_account_index_only(raw: &str) -> bool {
    let clean = raw.trim_start_matches('\u{feff}').trim();
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(clean) else {
        return false;
    };
    let Some(Value::Array(arr)) = map.get("accounts") else {
        return false;
    };
    if !map.contains_key("current_account_id") && !map.contains_key("version") {
        return false;
    }
    // 索引摘要条目仅含 id/email/name/created_at/last_used，不含 token 与 refresh_token
    !arr.is_empty()
        && arr.iter().all(|item| {
            item.as_object().is_some_and(|o| {
                o.get("token").is_none()
                    && o.get("refresh_token").is_none()
                    && o.get("refreshToken").is_none()
                    && o.get("pending_oauth").is_none()
                    && o.get("pendingOAuth").is_none()
            })
        })
}

fn find_cockpit_key_bytes(
    source_path: &Path,
    explicit_root: Option<&Path>,
    key_filename: &str,
) -> Result<Option<[u8; 32]>> {
    let mut candidate_dirs: Vec<PathBuf> = Vec::new();
    if let Some(root) = explicit_root {
        candidate_dirs.push(root.to_path_buf());
    }
    if source_path.is_dir() {
        candidate_dirs.push(source_path.to_path_buf());
        if let Some(parent) = source_path.parent() {
            candidate_dirs.push(parent.to_path_buf());
        }
    } else if let Some(parent) = source_path.parent() {
        candidate_dirs.push(parent.to_path_buf());
        if let Some(grand) = parent.parent() {
            candidate_dirs.push(grand.to_path_buf());
        }
    }

    for dir in candidate_dirs {
        let key_path = dir.join(key_filename);
        if key_path.is_file() {
            let raw = std::fs::read_to_string(&key_path)
                .with_context(|| format!("读取 Cockpit 加密密钥失败: {}", key_path.display()))?;
            let bytes = BASE64_STD
                .decode(raw.trim())
                .with_context(|| format!("解析 Cockpit 加密密钥 Base64 失败: {}", key_path.display()))?;
            let key: [u8; 32] = bytes
                .try_into()
                .map_err(|_| anyhow!("Cockpit 加密密钥长度无效（非 32 字节）: {}", key_path.display()))?;
            return Ok(Some(key));
        }
    }
    Ok(None)
}

fn decrypt_cockpit_aes256_gcm(
    key: &[u8; 32],
    nonce_b64: &str,
    ciphertext_b64: &str,
) -> Result<Vec<u8>> {
    let cipher =
        Aes256Gcm::new_from_slice(key).map_err(|e| anyhow!("初始化 AES-256-GCM 失败: {e}"))?;
    let nonce_bytes = BASE64_STD
        .decode(nonce_b64.trim())
        .context("解析 Cockpit 密文 nonce 失败")?;
    if nonce_bytes.len() != 12 {
        bail!("Cockpit 密文 nonce 长度无效 ({})", nonce_bytes.len());
    }
    let ct_bytes = BASE64_STD
        .decode(ciphertext_b64.trim())
        .context("解析 Cockpit 密文 ciphertext 失败")?;
    cipher
        .decrypt(Nonce::from_slice(&nonce_bytes), ct_bytes.as_ref())
        .map_err(|_| anyhow!("AES-256-GCM 解密 Cockpit 账号文件失败（密钥不匹配或文件已损坏）"))
}

/// 只读识别并解密 Cockpit Tools 本地加密账号文件：
/// - 新版整文件 `SecureAccountEnvelope` (`secure-account-storage.key`)
/// - 历史半加密 `token_encrypted` (`account-token.key`)
/// - 明文文件原样返回 `Ok(Some(content))`
/// - 非 Antigravity 平台的加密文件（如 `kind == "codex"`）返回 `Ok(None)` 跳过。
fn decode_cockpit_storage_content_if_needed(
    content: &str,
    source_path: &Path,
    explicit_root: Option<&Path>,
) -> Result<Option<String>> {
    let clean = content.trim_start_matches('\u{feff}').trim();
    if !clean.starts_with('{') {
        return Ok(Some(clean.to_string()));
    }
    let Ok(Value::Object(mut obj)) = serde_json::from_str::<Value>(clean) else {
        return Ok(Some(clean.to_string()));
    };

    // 1. 新版整文件 AES-256-GCM 信封
    if let (Some(nonce), Some(ciphertext)) = (
        obj.get("nonce").and_then(Value::as_str),
        obj.get("ciphertext").and_then(Value::as_str),
    ) {
        if let Some(kind) = obj.get("kind").and_then(Value::as_str) {
            if !is_antigravity_platform_tag(kind) {
                return Ok(None);
            }
        }
        if let Some(alg) = obj.get("algorithm").and_then(Value::as_str) {
            if !alg.eq_ignore_ascii_case("AES-256-GCM") {
                bail!("不支持的 Cockpit 账号加密算法: {alg}");
            }
        }
        let key = find_cockpit_key_bytes(source_path, explicit_root, COCKPIT_SECURE_KEY_FILE)?
            .ok_or_else(|| {
                anyhow!(
                    "检测到 Cockpit Tools 加密账号文件，但未找到密钥文件 {}（请选择完整 Cockpit 数据目录或在 Cockpit Tools 中导出 JSON）",
                    COCKPIT_SECURE_KEY_FILE
                )
            })?;
        let plain_bytes = decrypt_cockpit_aes256_gcm(&key, nonce, ciphertext)?;
        let plain_str =
            String::from_utf8(plain_bytes).context("解密后的 Cockpit 账号内容不是有效 UTF-8")?;
        return Ok(Some(plain_str));
    }

    // 2. 过渡版仅 token_encrypted 字段加密
    if !obj.contains_key("token") {
        if let Some(te) = obj.get("token_encrypted").and_then(Value::as_object) {
            if let (Some(nonce), Some(ciphertext)) = (
                te.get("nonce").and_then(Value::as_str),
                te.get("ciphertext").and_then(Value::as_str),
            ) {
                let key = find_cockpit_key_bytes(
                    source_path,
                    explicit_root,
                    COCKPIT_LEGACY_TOKEN_KEY_FILE,
                )?
                .ok_or_else(|| {
                    anyhow!(
                        "检测到 Cockpit Tools 历史加密令牌，但未找到密钥文件 {}",
                        COCKPIT_LEGACY_TOKEN_KEY_FILE
                    )
                })?;
                let plain_bytes = decrypt_cockpit_aes256_gcm(&key, nonce, ciphertext)?;
                let token_val: Value = serde_json::from_slice(&plain_bytes)
                    .context("解析解密后的历史 token JSON 失败")?;
                obj.remove("token_encrypted");
                obj.insert("token".to_string(), token_val);
                return Ok(Some(serde_json::to_string(&Value::Object(obj))?));
            }
        }
    }

    Ok(Some(clean.to_string()))
}

fn is_antigravity_platform_tag(tag: &str) -> bool {
    let lower = tag.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "antigravity" | "antigravity_ide" | "antigravity-ide" | "agy" | "google_antigravity"
    )
}

pub fn parse_accounts_from_json_str(content: &str) -> Result<Vec<ParsedImportAccount>> {
    Ok(parse_accounts_from_text_report(content, None)?.accounts)
}

/// 解析 JSON 或分隔文本字符串中的 Antigravity 账号列表：
/// 支持：
/// 1. Cockpit Tools 单平台 / 回收站导出 JSON（数组或单对象，兼容 `refresh_token` / `refreshToken` / `tags` / `notes` / `pending_oauth`）
/// 2. Cockpit Tools 多平台账号迁移包（`schema: "cockpit-tools.account-transfer"`，仅提取 `antigravity` / `antigravity_ide`）
/// 3. Cockpit Tools 全局数据备份包（`schema: "cockpit-tools.data-transfer"`）
/// 4. VS Code Antigravity Cockpit 插件结构（`{ "accounts": { "user@example.com": { "refreshToken": "..." } } }`）
/// 5. Cockpit Tools `----` 四横线批量文本（`email----pwd----aux----2fa----1//rt` 等 2~5 段）及通用 `email|1//rt` 行
/// 6. Antigravity Tools 历史账号 JSON（含 `device_profile`）
pub fn parse_accounts_from_text_report(
    content: &str,
    fallback_email: Option<&str>,
) -> Result<ImportParseReport> {
    let clean = content.trim_start_matches('\u{feff}').trim();
    if clean.is_empty() {
        bail!("导入内容为空");
    }

    if !clean.starts_with('{') && !clean.starts_with('[') {
        return parse_delimited_accounts_text(clean);
    }

    let val: Value = serde_json::from_str(clean).context("JSON 语法解析失败")?;
    let mut report = ImportParseReport::default();
    let mut seen_emails = HashSet::new();

    match val {
        Value::Array(ref arr) => {
            extract_accounts_from_array(arr, fallback_email, &mut report, &mut seen_emails);
        }
        Value::Object(ref map) => {
            let schema = map.get("schema").and_then(Value::as_str).unwrap_or_default();
            if schema.eq_ignore_ascii_case(COCKPIT_DATA_TRANSFER_SCHEMA) {
                let accounts_enabled = map
                    .get("sections")
                    .and_then(Value::as_object)
                    .and_then(|s| s.get("accounts"))
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let Some(accounts_section) = map.get("accounts") else {
                    if !accounts_enabled {
                        bail!("该 Cockpit Tools 备份包导出时未勾选「账号」分区（仅含配置）");
                    }
                    bail!("该 Cockpit Tools 备份包缺少 accounts 数据分区");
                };
                extract_from_cockpit_account_transfer_value(
                    accounts_section,
                    &mut report,
                    &mut seen_emails,
                )?;
            } else if schema.eq_ignore_ascii_case(COCKPIT_ACCOUNT_TRANSFER_SCHEMA)
                || map.get("platforms").is_some_and(Value::is_object)
            {
                extract_from_cockpit_account_transfer_value(&val, &mut report, &mut seen_emails)?;
            } else if let Some(accounts_val) = map.get("accounts") {
                match accounts_val {
                    Value::Array(arr) => {
                        if is_cockpit_account_index_only(clean) {
                            bail!(
                                "该 JSON 为账号索引摘要（accounts.json，不含 refresh_token），请选择包含 accounts 子目录的数据目录或使用「导出 JSON」"
                            );
                        }
                        extract_accounts_from_array(
                            arr,
                            fallback_email,
                            &mut report,
                            &mut seen_emails,
                        );
                    }
                    Value::Object(acc_obj) => {
                        if acc_obj.get("platforms").is_some_and(Value::is_object)
                            || acc_obj
                                .get("schema")
                                .and_then(Value::as_str)
                                .is_some_and(|s| s.eq_ignore_ascii_case(COCKPIT_ACCOUNT_TRANSFER_SCHEMA))
                        {
                            extract_from_cockpit_account_transfer_value(
                                accounts_val,
                                &mut report,
                                &mut seen_emails,
                            )?;
                        } else {
                            // 兼容 vscode-antigravity-cockpit 插件 Map: { "accounts": { "a@b.com": { "refreshToken": "..." } } }
                            let mut keys: Vec<&String> = acc_obj.keys().collect();
                            keys.sort();
                            for k in keys {
                                if let Some(item) = acc_obj.get(k) {
                                    let fb = is_probable_email(k).then_some(k.as_str()).or(fallback_email);
                                    if let Some(parsed) = extract_one_account_entry(item, fb, &mut report) {
                                        if seen_emails.insert(parsed.email.to_ascii_lowercase()) {
                                            report.accounts.push(parsed);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    _ => bail!("不支持的 accounts 字段类型"),
                }
            } else if let Some(parsed) = extract_one_account_entry(&val, fallback_email, &mut report) {
                if seen_emails.insert(parsed.email.to_ascii_lowercase()) {
                    report.accounts.push(parsed);
                }
            }
        }
        _ => bail!("不支持的 JSON 顶层类型"),
    }

    Ok(report)
}

fn extract_accounts_from_array(
    arr: &[Value],
    fallback_email: Option<&str>,
    report: &mut ImportParseReport,
    seen_emails: &mut HashSet<String>,
) {
    for item in arr {
        if let Some(parsed) = extract_one_account_entry(item, fallback_email, report) {
            if seen_emails.insert(parsed.email.to_ascii_lowercase()) {
                report.accounts.push(parsed);
            }
        }
    }
}

fn extract_from_cockpit_account_transfer_value(
    bundle_val: &Value,
    report: &mut ImportParseReport,
    seen_emails: &mut HashSet<String>,
) -> Result<()> {
    let Some(bundle_obj) = bundle_val.as_object() else {
        bail!("Cockpit Tools 账号迁移包格式无效");
    };
    let Some(platforms) = bundle_obj.get("platforms").and_then(Value::as_object) else {
        bail!("Cockpit Tools 账号迁移包缺少 platforms 字段");
    };

    // Cockpit Tools 中 `antigravity` 与 `antigravity_ide` 共享同一套账号池，
    // 用 `seen_pending_emails` 避免同一待授权占位账号在两个平台键下被重复统计 2 次。
    let mut seen_pending_emails = HashSet::new();

    for platform_key in ["antigravity", "antigravity_ide"] {
        let Some(section) = platforms.get(platform_key) else {
            continue;
        };
        let payload = resolve_cockpit_platform_exported_data(section)?;
        let mut sub_report = ImportParseReport::default();
        match payload {
            Value::Array(ref arr) => {
                for item in arr {
                    if is_pending_oauth_item(item) {
                        let em = item
                            .as_object()
                            .and_then(|o| o.get("email"))
                            .and_then(Value::as_str)
                            .map(|s| s.trim().to_ascii_lowercase())
                            .unwrap_or_default();
                        if em.is_empty() || seen_pending_emails.insert(em) {
                            report.skipped_pending_oauth += 1;
                        }
                        continue;
                    }
                    if let Some(parsed) = extract_one_account_entry(item, None, &mut sub_report) {
                        if seen_emails.insert(parsed.email.to_ascii_lowercase()) {
                            report.accounts.push(parsed);
                        }
                    }
                }
            }
            Value::Object(_) => {
                if let Some(parsed) = extract_one_account_entry(&payload, None, &mut sub_report) {
                    if seen_emails.insert(parsed.email.to_ascii_lowercase()) {
                        report.accounts.push(parsed);
                    }
                }
            }
            Value::Null => {}
            _ => {}
        }
        report.skipped_missing_email += sub_report.skipped_missing_email;
    }

    if report.accounts.is_empty() && report.skipped_pending_oauth == 0 {
        let has_other_platforms = platforms.iter().any(|(k, v)| {
            !is_antigravity_platform_tag(k)
                && v.as_object()
                    .and_then(|o| o.get("account_count"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
                    > 0
        });
        if has_other_platforms {
            bail!(
                "该 Cockpit Tools 迁移/备份包中不含 Antigravity 账号（已自动忽略 Codex / Cursor 等其他平台账号，防止凭据串号）"
            );
        }
    }

    Ok(())
}

fn resolve_cockpit_platform_exported_data(section: &Value) -> Result<Value> {
    match section {
        Value::Null => Ok(Value::Array(Vec::new())),
        Value::Array(_) => Ok(section.clone()),
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                Ok(Value::Array(Vec::new()))
            } else {
                serde_json::from_str(t).context("解析迁移包内嵌 Antigravity JSON 字符串失败")
            }
        }
        Value::Object(map) => {
            let inner = map
                .get("exported_data")
                .or_else(|| map.get("data"))
                .or_else(|| map.get("accounts"));
            match inner {
                Some(Value::String(s)) => {
                    let t = s.trim();
                    if t.is_empty() {
                        Ok(Value::Array(Vec::new()))
                    } else {
                        serde_json::from_str(t)
                            .context("解析迁移包 exported_data JSON 字符串失败")
                    }
                }
                Some(other) => Ok(other.clone()),
                None => {
                    if map.contains_key("account_count") {
                        Ok(Value::Array(Vec::new()))
                    } else {
                        Ok(section.clone())
                    }
                }
            }
        }
        _ => Ok(Value::Null),
    }
}

fn parse_delimited_accounts_text(clean: &str) -> Result<ImportParseReport> {
    let mut report = ImportParseReport::default();
    let mut seen_emails = HashSet::new();
    let mut any_recognized_line = false;

    for (idx, raw_line) in clean.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
            continue;
        }

        if line.contains("----") {
            any_recognized_line = true;
            let parts: Vec<&str> = line.split("----").map(str::trim).collect();
            let email = parts.first().copied().unwrap_or_default();
            if !is_probable_email(email) {
                bail!("第 {} 行分隔格式邮箱无效: {}", idx + 1, email);
            }
            // Cockpit Tools 标准分隔行：
            // 5 段: email----password----aux_email----2fa----refresh_token
            // 4 段: email----password----2fa----refresh_token（若第 4 段不是 RT 则为 mail_url 待授权行）
            // 2 段: email----refresh_token
            // 注意：绝不将 password / 2fa_secret 写入明文 notes。
            let rt_opt = match parts.len() {
                2 => nonempty_token_candidate(parts[1]),
                5 => nonempty_token_candidate(parts[4]),
                4 => {
                    if looks_like_google_rt_or_long_token(parts[3]) {
                        Some(parts[3].to_string())
                    } else {
                        None
                    }
                }
                _ => parts[1..]
                    .iter()
                    .copied()
                    .find(|p| p.starts_with("1//") && p.len() > 16)
                    .map(str::to_string),
            };

            let Some(rt) = rt_opt else {
                report.skipped_pending_oauth += 1;
                continue;
            };

            if seen_emails.insert(email.to_ascii_lowercase()) {
                report.accounts.push(build_minimal_parsed_account(email, &rt));
            }
            continue;
        }

        // 通用双列分隔行：email|1//... 或 email,1//... 或 email 1//...
        let tokens: Vec<&str> = line
            .split(|c: char| c.is_whitespace() || matches!(c, '|' | ',' | ';'))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        let email_opt = tokens.iter().copied().find(|t| is_probable_email(t));
        let rt_opt = tokens
            .iter()
            .copied()
            .find(|t| t.starts_with("1//") && t.len() > 16);

        if let (Some(email), Some(rt)) = (email_opt, rt_opt) {
            any_recognized_line = true;
            if seen_emails.insert(email.to_ascii_lowercase()) {
                report.accounts.push(build_minimal_parsed_account(email, rt));
            }
        } else if rt_opt.is_some() && email_opt.is_none() {
            any_recognized_line = true;
            report.skipped_missing_email += 1;
        }
    }

    if !any_recognized_line {
        bail!("未能识别为有效的 JSON 或分隔行账号文本（支持 Cockpit Tools JSON / email----...----1//rt）");
    }

    Ok(report)
}

fn nonempty_token_candidate(s: &str) -> Option<String> {
    let t = s.trim();
    (!t.is_empty() && !t.contains(char::is_whitespace)).then(|| t.to_string())
}

fn looks_like_google_rt_or_long_token(s: &str) -> bool {
    let t = s.trim();
    t.starts_with("1//")
        || (t.len() >= 24
            && !t.contains('@')
            && !t.starts_with("http://")
            && !t.starts_with("https://")
            && !t.contains(char::is_whitespace))
}

fn build_minimal_parsed_account(email: &str, refresh_token: &str) -> ParsedImportAccount {
    ParsedImportAccount {
        email: email.trim().to_string(),
        name: None,
        token: OAuthToken {
            access_token: String::new(),
            refresh_token: refresh_token.trim().to_string(),
            expiry_timestamp: 0,
            id_token: None,
            project_id: None,
            oauth_client_key: None,
        },
        device_profile: None,
        notes: None,
        disabled: false,
        disabled_reason: None,
    }
}

fn is_pending_oauth_item(v: &Value) -> bool {
    let Some(obj) = v.as_object() else {
        return false;
    };
    let flag = obj
        .get("pending_oauth")
        .or_else(|| obj.get("pendingOAuth"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if flag {
        return true;
    }
    obj.get("authorization_status")
        .or_else(|| obj.get("authorizationStatus"))
        .and_then(Value::as_str)
        .map(str::trim)
        .is_some_and(|s| s.eq_ignore_ascii_case("pending") || s.eq_ignore_ascii_case("pending_oauth"))
}

fn extract_email_from_jwt_id_token(id_token: &str) -> Option<String> {
    let payload_seg = id_token.trim().split('.').nth(1)?;
    let bytes = URL_SAFE_NO_PAD
        .decode(payload_seg)
        .or_else(|_| {
            let mut padded = payload_seg.to_string();
            while padded.len() % 4 != 0 {
                padded.push('=');
            }
            base64::engine::general_purpose::URL_SAFE.decode(padded)
        })
        .ok()?;
    let v: Value = serde_json::from_slice(&bytes).ok()?;
    v.get("email")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| is_probable_email(s))
        .map(str::to_string)
}

fn merge_cockpit_tags_and_notes(obj: &serde_json::Map<String, Value>) -> Option<String> {
    let tags: Vec<String> = obj
        .get("tags")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::trim))
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    let note = ["notes", "note", "account_note", "accountNote", "remark"]
        .iter()
        .find_map(|k| obj.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty());

    match (tags.is_empty(), note) {
        (true, None) => None,
        (true, Some(n)) => Some(n.to_string()),
        (false, None) => Some(format!("[标签: {}]", tags.join(", "))),
        (false, Some(n)) => Some(format!("[标签: {}] {n}", tags.join(", "))),
    }
}

fn extract_one_account_entry(
    v: &Value,
    fallback_email: Option<&str>,
    report: &mut ImportParseReport,
) -> Option<ParsedImportAccount> {
    let obj = v.as_object()?;

    // 若条目显式声明了其他平台（如 provider: "codex" / platform: "cursor"），直接拒绝导入防串号
    if let Some(provider) = obj
        .get("platform")
        .or_else(|| obj.get("provider"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !is_antigravity_platform_tag(provider)
            && !provider.eq_ignore_ascii_case("google")
            && !provider.eq_ignore_ascii_case("gemini")
        {
            return None;
        }
    }

    let token_obj = obj
        .get("token")
        .or_else(|| obj.get("tokens"))
        .and_then(Value::as_object)
        .unwrap_or(obj);

    let id_token = token_obj
        .get("id_token")
        .or_else(|| token_obj.get("idToken"))
        .or_else(|| obj.get("id_token"))
        .or_else(|| obj.get("idToken"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let email_opt = obj
        .get("email")
        .or_else(|| obj.get("id_token_email"))
        .or_else(|| token_obj.get("email"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| is_probable_email(s))
        .map(str::to_string)
        .or_else(|| id_token.as_deref().and_then(extract_email_from_jwt_id_token))
        .or_else(|| {
            fallback_email
                .map(str::trim)
                .filter(|s| is_probable_email(s))
                .map(str::to_string)
        });

    let pending_oauth = is_pending_oauth_item(v);
    let refresh_token_opt = token_obj
        .get("refresh_token")
        .or_else(|| token_obj.get("refreshToken"))
        .or_else(|| obj.get("refresh_token"))
        .or_else(|| obj.get("refreshToken"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    if pending_oauth {
        report.skipped_pending_oauth += 1;
        return None;
    }

    let Some(refresh_token) = refresh_token_opt else {
        if email_opt.is_some()
            && (obj.contains_key("pending_oauth")
                || obj.contains_key("pendingOAuth")
                || obj.contains_key("refresh_token")
                || obj.contains_key("refreshToken")
                || obj.contains_key("account_password")
                || obj.contains_key("two_factor_secret"))
        {
            report.skipped_pending_oauth += 1;
        }
        return None;
    };

    let Some(email) = email_opt else {
        report.skipped_missing_email += 1;
        return None;
    };

    let access_token = token_obj
        .get("access_token")
        .or_else(|| token_obj.get("accessToken"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let project_id = token_obj
        .get("project_id")
        .or_else(|| token_obj.get("projectId"))
        .or_else(|| obj.get("project_id"))
        .or_else(|| obj.get("projectId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let oauth_client_key = token_obj
        .get("oauth_client_key")
        .or_else(|| token_obj.get("oauthClientKey"))
        .or_else(|| obj.get("oauth_client_key"))
        .or_else(|| obj.get("oauthClientKey"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let raw_expiry_ts = token_obj
        .get("expiry_timestamp")
        .or_else(|| token_obj.get("expiryTimestamp"))
        .or_else(|| token_obj.get("expires_at"))
        .or_else(|| token_obj.get("expiresAt"))
        .and_then(Value::as_i64)
        .or_else(|| {
            token_obj
                .get("expiry")
                .or_else(|| obj.get("expired"))
                .or_else(|| obj.get("expiry"))
                .and_then(Value::as_str)
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| dt.timestamp())
        })
        .unwrap_or(0);
    let expiry_timestamp = crate::core::oauth::normalize_expiry_secs(raw_expiry_ts);

    let name = ["name", "displayName", "label"]
        .iter()
        .find_map(|k| obj.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let notes = merge_cockpit_tags_and_notes(obj);
    let disabled = obj
        .get("disabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let disabled_reason = obj
        .get("disabled_reason")
        .or_else(|| obj.get("disabledReason"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    // 若原 Antigravity Tools 文件自带 device_profile，保留其桌面端指纹并补齐 agy_installation_id
    let device_profile = obj.get("device_profile").and_then(|dp| {
        let m = dp.get("machine_id")?.as_str()?.to_string();
        let mm = dp.get("mac_machine_id")?.as_str()?.to_string();
        let dd = dp.get("dev_device_id")?.as_str()?.to_string();
        let sqm = dp.get("sqm_id")?.as_str()?.to_string();
        let agy_id = dp
            .get("agy_installation_id")
            .and_then(|x| x.as_str())
            .map(str::to_string)
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let hub_id = dp
            .get("hub_installation_id")
            .and_then(|x| x.as_str())
            .map(str::to_string)
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        Some(DeviceProfile {
            machine_id: m,
            mac_machine_id: mm,
            dev_device_id: dd,
            sqm_id: sqm,
            agy_installation_id: agy_id,
            hub_installation_id: Some(hub_id),
        })
    });

    Some(ParsedImportAccount {
        email,
        name,
        token: OAuthToken {
            access_token,
            refresh_token,
            expiry_timestamp,
            id_token,
            project_id,
            oauth_client_key,
        },
        device_profile,
        notes,
        disabled,
        disabled_reason,
    })
}

/// 将解析出的账号批量写入 SQLite（已存在邮箱更新 token 并补充空白元数据，绝不覆盖已有代理绑定、指纹与手写备注）。
pub fn commit_imported_accounts(
    store: &Store,
    items: Vec<ParsedImportAccount>,
) -> Result<(usize, usize)> {
    let mut added = 0usize;
    let mut updated = 0usize;
    let now = chrono::Utc::now().timestamp();

    for item in items {
        if let Some(mut existing) = store.find_account_by_email(&item.email)? {
            existing.token.refresh_token = item.token.refresh_token;
            if !item.token.access_token.is_empty() {
                existing.token.access_token = item.token.access_token;
                existing.token.expiry_timestamp = item.token.expiry_timestamp;
            }
            if existing.token.id_token.is_none() {
                existing.token.id_token = item.token.id_token;
            }
            if existing.token.project_id.is_none() {
                existing.token.project_id = item.token.project_id;
            }
            if existing.token.oauth_client_key.is_none() {
                existing.token.oauth_client_key = item.token.oauth_client_key;
            }
            if existing.name.is_none() {
                existing.name = item.name;
            }
            if existing.notes.trim().is_empty() {
                if let Some(n) = item.notes {
                    existing.notes = n;
                }
            }
            store.upsert_account(&existing)?;
            updated += 1;
        } else {
            let rec = AccountRecord {
                id: uuid::Uuid::new_v4().to_string(),
                email: item.email,
                name: item.name,
                token: item.token,
                bound_proxy_id: None,
                browser_profile_dir: None,
                device_profile: item.device_profile.unwrap_or_else(DeviceProfile::generate),
                quota: None,
                disabled: item.disabled,
                disabled_reason: if item.disabled {
                    item.disabled_reason
                } else {
                    None
                },
                created_at: now,
                last_used_at: None,
                notes: item.notes.unwrap_or_default(),
                cli_alias: String::new(),
                starred: false,
            };
            store.upsert_account(&rec)?;
            added += 1;
        }
    }
    Ok((added, updated))
}

/// 快速导入单条 `email + refresh_token`。
pub fn import_single_refresh_token(
    store: &Store,
    email: &str,
    refresh_token: &str,
    bound_proxy_id: Option<&str>,
) -> Result<AccountRecord> {
    let email = email.trim();
    let refresh_token = refresh_token.trim();
    if !email.contains('@') {
        bail!("请输入有效的邮箱地址");
    }
    if refresh_token.is_empty() {
        bail!("refresh_token 不能为空");
    }
    if let Some(pid) = bound_proxy_id {
        if store.get_proxy(pid)?.is_none() {
            return Err(anyhow!("所选出口代理不存在: {pid}"));
        }
    }
    let now = chrono::Utc::now().timestamp();
    let rec = AccountRecord {
        id: uuid::Uuid::new_v4().to_string(),
        email: email.to_string(),
        name: None,
        token: OAuthToken {
            access_token: String::new(),
            refresh_token: refresh_token.to_string(),
            expiry_timestamp: 0,
            id_token: None,
            project_id: None,
            oauth_client_key: Some("antigravity_enterprise".to_string()),
        },
        bound_proxy_id: bound_proxy_id.map(str::to_string),
        browser_profile_dir: None,
        device_profile: DeviceProfile::generate(),
        quota: None,
        disabled: false,
        disabled_reason: None,
        created_at: now,
        last_used_at: None,
        notes: String::new(),
        cli_alias: String::new(),
        starred: false,
    };
    store.upsert_account(&rec)?;
    Ok(rec)
}

/// 账号凭证导出格式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportCredentialFormat {
    /// 标准 JSON（兼容 agy-route / Antigravity Tools / Cockpit Tools 直接再导入）
    Json,
    /// `email----refresh_token` 分隔行文本（轻量通用）
    Delimited,
    /// 仅 `refresh_token`（单号纯 token，多号每行一条）
    RefreshTokenOnly,
}

impl ExportCredentialFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Delimited => "delimited",
            Self::RefreshTokenOnly => "refresh_token",
        }
    }

    pub fn from_str_loose(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "delimited" | "txt" | "lines" => Self::Delimited,
            "refresh_token" | "rt" | "token" => Self::RefreshTokenOnly,
            _ => Self::Json,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Json => "标准 JSON",
            Self::Delimited => "邮箱----RT",
            Self::RefreshTokenOnly => "仅 Refresh Token",
        }
    }

    pub fn file_ext(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Delimited | Self::RefreshTokenOnly => "txt",
        }
    }

    pub fn dialog_filter(self) -> (&'static str, &'static str) {
        match self {
            Self::Json => ("JSON 凭证文件 (*.json)", "*.json"),
            Self::Delimited | Self::RefreshTokenOnly => ("文本凭证文件 (*.txt)", "*.txt"),
        }
    }
}

/// 将指定账号列表序列化为通用可再导入的凭证文本。
///
/// 仅包含长期 OAuth `refresh_token` 与必要账号元数据（不含短期 `access_token` / `id_token` 与本机绝对路径），
/// 导出的标准 JSON 可直接被 `agy-route`、Antigravity Tools、Cockpit Tools 无损导入。
pub fn format_accounts_credentials(
    accounts: &[&AccountRecord],
    format: ExportCredentialFormat,
) -> Result<String> {
    let valid: Vec<&AccountRecord> = accounts
        .iter()
        .copied()
        .filter(|a| !a.token.refresh_token.trim().is_empty())
        .collect();
    if valid.is_empty() {
        bail!("所选账号缺少有效的 refresh_token，无可导出凭据");
    }

    match format {
        ExportCredentialFormat::Json => {
            let build_entry = |acc: &AccountRecord| {
                let mut obj = serde_json::Map::new();
                obj.insert("email".into(), Value::String(acc.email.clone()));
                if let Some(ref name) = acc.name {
                    if !name.trim().is_empty() {
                        obj.insert("name".into(), Value::String(name.clone()));
                    }
                }
                obj.insert(
                    "refresh_token".into(),
                    Value::String(acc.token.refresh_token.clone()),
                );
                if let Some(ref pid) = acc.token.project_id {
                    if !pid.trim().is_empty() {
                        obj.insert("project_id".into(), Value::String(pid.clone()));
                    }
                }
                if let Some(ref ck) = acc.token.oauth_client_key {
                    if !ck.trim().is_empty() {
                        obj.insert("oauth_client_key".into(), Value::String(ck.clone()));
                    }
                }
                if !acc.notes.trim().is_empty() {
                    obj.insert("notes".into(), Value::String(acc.notes.clone()));
                }
                if let Ok(dp) = serde_json::to_value(&acc.device_profile) {
                    obj.insert("device_profile".into(), dp);
                }
                Value::Object(obj)
            };
            let payload = if valid.len() == 1 {
                build_entry(valid[0])
            } else {
                Value::Array(valid.iter().map(|a| build_entry(a)).collect())
            };
            Ok(serde_json::to_string_pretty(&payload)?)
        }
        ExportCredentialFormat::Delimited => Ok(valid
            .iter()
            .map(|a| format!("{}----{}", a.email.trim(), a.token.refresh_token.trim()))
            .collect::<Vec<_>>()
            .join("\n")),
        ExportCredentialFormat::RefreshTokenOnly => Ok(valid
            .iter()
            .map(|a| a.token.refresh_token.trim().to_string())
            .collect::<Vec<_>>()
            .join("\n")),
    }
}

/// 生成干净安全的默认导出文件名（仅保留 ASCII 字母/数字/下划线/短横线）。
pub fn suggest_export_filename(
    accounts: &[&AccountRecord],
    format: ExportCredentialFormat,
) -> String {
    let ext = format.file_ext();
    if accounts.len() == 1 {
        let raw_stem = accounts[0].short_label();
        let safe: String = raw_stem
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .take(36)
            .collect();
        let stem = safe.trim_matches('_');
        let stem = if stem.is_empty() { "account" } else { stem };
        format!("agy-route-{stem}.{ext}")
    } else {
        let day = chrono::Local::now().format("%Y%m%d");
        format!("agy-route-accounts-{}-{day}.{ext}", accounts.len())
    }
}

/// 从用户粘贴的任意常见格式中提取 `refresh_token`：
/// 支持纯 `1//...`、Cockpit Tools `email----...----1//...` 分隔行、`email|1//...`、以及 Cockpit / Antigravity JSON。
pub fn extract_refresh_token_input(raw: &str) -> Result<String> {
    let trimmed = raw.trim().trim_start_matches('\u{feff}').trim();
    if trimmed.is_empty() {
        bail!("请粘贴 refresh_token (1//...) 或 JSON 凭证");
    }

    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        // 优先走平台感知解析器，防止在 Cockpit 多平台备份包中误抓 Codex/Cursor 的 refresh_token
        if let Ok(report) = parse_accounts_from_text_report(trimmed, None) {
            if let Some(first) = report.accounts.first() {
                return Ok(first.token.refresh_token.clone());
            }
        }
        if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
            if let Some(rt) = find_refresh_token_in_json(&v) {
                return Ok(rt);
            }
        }
    }

    for line in trimmed.lines() {
        let l = line.trim();
        if l.is_empty() {
            continue;
        }
        if l.contains("----") {
            for part in l.split("----").map(str::trim) {
                if part.starts_with("1//") && part.len() > 16 {
                    return Ok(part.to_string());
                }
            }
        }
        // 优先抓标准 Google OAuth refresh_token 片段（以 1// 开头）
        for tok in l.split(|c: char| c.is_whitespace() || matches!(c, '|' | ',' | ';' | '"' | '\'')) {
            let clean = tok.trim();
            if clean.starts_with("1//") && clean.len() > 16 {
                return Ok(clean.to_string());
            }
            if let Some((_, rhs)) = clean.split_once('=') {
                let r = rhs.trim().trim_matches('"').trim_matches('\'');
                if r.starts_with("1//") && r.len() > 16 {
                    return Ok(r.to_string());
                }
            }
        }
    }

    // 兜底：若用户贴的是单段无空格 token（非标准前缀但合法非空）
    if !trimmed.contains(char::is_whitespace)
        && trimmed.len() >= 16
        && !trimmed.contains('{')
        && !trimmed.contains("----")
    {
        return Ok(trimmed.to_string());
    }

    bail!("未能识别有效的 refresh_token，请粘贴 1//...、Cockpit 分隔行或包含 refresh_token 字段的 JSON")
}

fn find_refresh_token_in_json(v: &Value) -> Option<String> {
    match v {
        Value::Object(map) => {
            if let Some(provider) = map
                .get("platform")
                .or_else(|| map.get("provider"))
                .and_then(Value::as_str)
            {
                if !provider.trim().is_empty() && !is_antigravity_platform_tag(provider) {
                    return None;
                }
            }
            for key in ["refresh_token", "refreshToken"] {
                if let Some(s) = map.get(key).and_then(Value::as_str) {
                    let t = s.trim();
                    if !t.is_empty() {
                        return Some(t.to_string());
                    }
                }
            }
            if let Some(tok) = map.get("token").or_else(|| map.get("tokens")) {
                if let Some(found) = find_refresh_token_in_json(tok) {
                    return Some(found);
                }
            }
            for child in map.values() {
                if let Some(found) = find_refresh_token_in_json(child) {
                    return Some(found);
                }
            }
            None
        }
        Value::Array(arr) => arr.iter().find_map(find_refresh_token_in_json),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_multiple_account_formats() {
        // 1. 数组导出
        let s1 = r#"[{"email":"a@gmail.com","refresh_token":"1//aaa"}]"#;
        let r1 = parse_accounts_from_json_str(s1).unwrap();
        assert_eq!(r1.len(), 1);
        assert_eq!(r1[0].email, "a@gmail.com");

        // 2. Antigravity Tools 嵌套结构
        let s2 = r#"{
            "email":"b@gmail.com",
            "name":"User B",
            "token":{"access_token":"ya29.x","refresh_token":"1//bbb","expiry_timestamp":1800000000,"project_id":"p-1"}
        }"#;
        let r2 = parse_accounts_from_json_str(s2).unwrap();
        assert_eq!(r2.len(), 1);
        assert_eq!(r2[0].token.project_id.as_deref(), Some("p-1"));

        // 3. 逐邮箱平铺结构
        let s3 = r#"{"email":"c@gmail.com","access_token":"ya29.c","refresh_token":"1//ccc","expired":"2026-12-03T12:00:00Z"}"#;
        let r3 = parse_accounts_from_json_str(s3).unwrap();
        assert_eq!(r3.len(), 1);
        assert!(r3[0].token.expiry_timestamp > 0);
    }

    #[test]
    fn cockpit_single_platform_export_preserves_tags_notes_and_strips_secrets() {
        let raw = r#"[
            {
                "email": "alpha@gmail.com",
                "refresh_token": "1//0gALPHA_TEST_TOKEN_12345",
                "pending_oauth": false,
                "tags": ["主力", "US"],
                "notes": "日常开发号",
                "two_factor_secret": "JBSWY3DPEHPK3PXP",
                "account_password": "SuperSecretPassword!",
                "phone_number": "+12025550199",
                "aux_email": "recovery@example.com"
            },
            {
                "refreshToken": "1//0gBETA_CAMEL_TOKEN_67890",
                "token": {
                    "email": "beta@gmail.com",
                    "projectId": "gcp-proj-beta",
                    "expiryTimestamp": 1800000000000
                },
                "remark": "驼峰兼容备注"
            },
            {
                "email": "pending@gmail.com",
                "pending_oauth": true,
                "account_password": "PendingPassword"
            }
        ]"#;

        let report = parse_accounts_from_text_report(raw, None).unwrap();
        assert_eq!(report.accounts.len(), 2);
        assert_eq!(report.skipped_pending_oauth, 1);

        let a0 = &report.accounts[0];
        assert_eq!(a0.email, "alpha@gmail.com");
        assert_eq!(a0.token.refresh_token, "1//0gALPHA_TEST_TOKEN_12345");
        assert_eq!(a0.notes.as_deref(), Some("[标签: 主力, US] 日常开发号"));
        let notes_val = a0.notes.as_deref().unwrap_or_default();
        assert!(!notes_val.contains("SuperSecretPassword"));
        assert!(!notes_val.contains("JBSWY3DPEHPK3PXP"));

        let a1 = &report.accounts[1];
        assert_eq!(a1.email, "beta@gmail.com");
        assert_eq!(a1.token.refresh_token, "1//0gBETA_CAMEL_TOKEN_67890");
        assert_eq!(a1.token.project_id.as_deref(), Some("gcp-proj-beta"));
        assert_eq!(a1.token.expiry_timestamp, 1_800_000_000);
        assert_eq!(a1.notes.as_deref(), Some("驼峰兼容备注"));
    }

    #[test]
    fn cockpit_account_and_data_transfer_bundles_only_import_antigravity() {
        let data_bundle = r#"{
            "schema": "cockpit-tools.data-transfer",
            "version": 1,
            "exported_at": "2026-12-08T10:00:00Z",
            "sections": { "accounts": true, "config": true },
            "accounts": {
                "schema": "cockpit-tools.account-transfer",
                "version": 1,
                "exported_at": "2026-12-08T10:00:00Z",
                "summary": { "platform_count": 3, "account_count": 4 },
                "platforms": {
                    "antigravity": {
                        "account_count": 2,
                        "exported_data": [
                            { "email": "agy1@gmail.com", "refresh_token": "1//0gAGY_ONE_12345678" },
                            { "email": "wait@gmail.com", "pending_oauth": true }
                        ]
                    },
                    "antigravity_ide": {
                        "account_count": 2,
                        "exported_data": "[{\"email\":\"agy1@gmail.com\",\"refresh_token\":\"1//0gAGY_ONE_12345678\"},{\"email\":\"agy2@gmail.com\",\"refresh_token\":\"1//0gAGY_TWO_87654321\"},{\"email\":\"wait@gmail.com\",\"pending_oauth\":true}]"
                    },
                    "codex": {
                        "account_count": 1,
                        "exported_data": [
                            { "email": "codex_user@openai.com", "refresh_token": "rt_codex_should_never_import" }
                        ]
                    },
                    "cursor": {
                        "account_count": 1,
                        "exported_data": [
                            { "email": "cursor_user@cursor.sh", "refresh_token": "rt_cursor_should_never_import" }
                        ]
                    }
                }
            },
            "config": { "app_language": "zh-CN" }
        }"#;

        let report = parse_accounts_from_text_report(data_bundle, None).unwrap();
        assert_eq!(report.accounts.len(), 2);
        assert_eq!(report.skipped_pending_oauth, 1);
        assert_eq!(report.accounts[0].email, "agy1@gmail.com");
        assert_eq!(report.accounts[1].email, "agy2@gmail.com");
        assert!(
            report
                .accounts
                .iter()
                .all(|a| !a.email.contains("codex") && !a.email.contains("cursor"))
        );

        // 仅含非 Antigravity 平台的迁移包应报错拦截
        let codex_only = r#"{
            "schema": "cockpit-tools.account-transfer",
            "version": 1,
            "platforms": {
                "antigravity": { "account_count": 0, "exported_data": [] },
                "codex": {
                    "account_count": 1,
                    "exported_data": [{ "email": "only@codex.com", "refresh_token": "rt_codex" }]
                }
            }
        }"#;
        assert!(parse_accounts_from_text_report(codex_only, None).is_err());
    }

    #[test]
    fn cockpit_delimited_lines_and_vscode_extension_map_are_supported() {
        let lines = "\
            # Cockpit 四横线格式测试\n\
            five@gmail.com----pwd1----aux@gmail.com----2FASECRET----1//0gFIVE_SEGMENTS_TOKEN_123\n\
            four@gmail.com----pwd2----2FASECRET----1//0gFOUR_SEGMENTS_TOKEN_456\n\
            two@gmail.com----1//0gTWO_SEGMENTS_TOKEN_789\n\
            pending_line@gmail.com----pwd3----2FASECRET\n";
        let rep = parse_accounts_from_text_report(lines, None).unwrap();
        assert_eq!(rep.accounts.len(), 3);
        assert_eq!(rep.skipped_pending_oauth, 1);
        assert_eq!(rep.accounts[0].email, "five@gmail.com");
        assert_eq!(
            rep.accounts[0].token.refresh_token,
            "1//0gFIVE_SEGMENTS_TOKEN_123"
        );
        assert!(rep.accounts[0].notes.is_none());

        let ext_json = r#"{
            "accounts": {
                "ext_user@gmail.com": {
                    "refreshToken": "1//0gEXT_SECRET_STORAGE_TOKEN",
                    "projectId": "ext-proj-9"
                }
            }
        }"#;
        let ext_rep = parse_accounts_from_text_report(ext_json, None).unwrap();
        assert_eq!(ext_rep.accounts.len(), 1);
        assert_eq!(ext_rep.accounts[0].email, "ext_user@gmail.com");
        assert_eq!(
            ext_rep.accounts[0].token.project_id.as_deref(),
            Some("ext-proj-9")
        );
    }

    #[test]
    fn cockpit_local_encrypted_directory_and_index_redirect_decode_readonly() {
        let tmp_root =
            std::env::temp_dir().join(format!("agy_route_cockpit_test_{}", uuid::Uuid::new_v4()));
        let accounts_dir = tmp_root.join("accounts");
        std::fs::create_dir_all(&accounts_dir).unwrap();

        let full_key: [u8; 32] = [0x42; 32];
        let legacy_key: [u8; 32] = [0x24; 32];
        std::fs::write(
            tmp_root.join(COCKPIT_SECURE_KEY_FILE),
            BASE64_STD.encode(full_key),
        )
        .unwrap();
        std::fs::write(
            tmp_root.join(COCKPIT_LEGACY_TOKEN_KEY_FILE),
            BASE64_STD.encode(legacy_key),
        )
        .unwrap();

        // 1. 新版整文件 AES-256-GCM 密文 (kind = antigravity)
        let plain_acc_1 = serde_json::json!({
            "id": "acc-1",
            "email": "enc_full@gmail.com",
            "name": "Encrypted User",
            "tags": ["cockpit"],
            "notes": "本地密文直读",
            "account_password": "NeverLeakThisPassword",
            "disabled": false,
            "token": {
                "access_token": "ya29.enc",
                "refresh_token": "1//0gENC_FULL_REFRESH_TOKEN",
                "expires_in": 3600,
                "expiry_timestamp": 1800000100,
                "token_type": "Bearer",
                "project_id": "proj-enc-1",
                "oauth_client_key": "antigravity_enterprise"
            },
            "created_at": 1760000000,
            "last_used": 1760000000
        });
        let nonce_1 = [0x11u8; 12];
        let cipher_1 = Aes256Gcm::new_from_slice(&full_key).unwrap();
        let ct_1 = cipher_1
            .encrypt(
                Nonce::from_slice(&nonce_1),
                serde_json::to_vec(&plain_acc_1).unwrap().as_ref(),
            )
            .unwrap();
        let env_1 = serde_json::json!({
            "version": 1,
            "kind": "antigravity",
            "algorithm": "AES-256-GCM",
            "key_id": "local-secure-account-storage-v1",
            "nonce": BASE64_STD.encode(nonce_1),
            "ciphertext": BASE64_STD.encode(ct_1),
            "encrypted_at": 1760000000
        });
        std::fs::write(
            accounts_dir.join("acc-1.json"),
            serde_json::to_string_pretty(&env_1).unwrap(),
        )
        .unwrap();

        // 2. 混入一个非 Antigravity 平台密文 (kind = codex)，应被自动忽略
        let env_codex = serde_json::json!({
            "version": 1,
            "kind": "codex",
            "algorithm": "AES-256-GCM",
            "key_id": "local-secure-account-storage-v1",
            "nonce": BASE64_STD.encode(nonce_1),
            "ciphertext": BASE64_STD.encode([1u8, 2, 3, 4]),
            "encrypted_at": 1760000000
        });
        std::fs::write(
            accounts_dir.join("codex-ignore.json"),
            serde_json::to_string(&env_codex).unwrap(),
        )
        .unwrap();

        // 3. 历史过渡版 token_encrypted 半加密文件
        let legacy_tok = serde_json::json!({
            "access_token": "ya29.leg",
            "refresh_token": "1//0gENC_LEGACY_REFRESH_TOKEN",
            "expiry_timestamp": 1800000200
        });
        let nonce_2 = [0x22u8; 12];
        let cipher_2 = Aes256Gcm::new_from_slice(&legacy_key).unwrap();
        let ct_2 = cipher_2
            .encrypt(
                Nonce::from_slice(&nonce_2),
                serde_json::to_vec(&legacy_tok).unwrap().as_ref(),
            )
            .unwrap();
        let acc_2 = serde_json::json!({
            "id": "acc-2",
            "email": "enc_legacy@gmail.com",
            "token_encrypted": {
                "version": 1,
                "nonce": BASE64_STD.encode(nonce_2),
                "ciphertext": BASE64_STD.encode(ct_2)
            }
        });
        std::fs::write(
            accounts_dir.join("acc-2.json"),
            serde_json::to_string(&acc_2).unwrap(),
        )
        .unwrap();

        // 4. 文件名 _at_ 邮箱回退明文文件
        std::fs::write(
            accounts_dir.join("fallback_user_at_gmail.com.json"),
            r#"{"refresh_token":"1//0gFILENAME_FALLBACK_TOKEN"}"#,
        )
        .unwrap();

        // 5. 根目录 accounts.json 纯索引摘要文件
        let index_path = tmp_root.join("accounts.json");
        std::fs::write(
            &index_path,
            r#"{"version":"1.0","accounts":[{"id":"acc-1","email":"enc_full@gmail.com","created_at":1,"last_used":1}],"current_account_id":"acc-1"}"#,
        )
        .unwrap();

        // 测试 A：传入数据根目录 <tmp_root>
        let rep_root = parse_accounts_from_path_report(&tmp_root).unwrap();
        assert_eq!(rep_root.accounts.len(), 3);

        // 测试 B：传入子目录 <tmp_root>/accounts（自动从上级目录查找密钥）
        let rep_sub = parse_accounts_from_path_report(&accounts_dir).unwrap();
        assert_eq!(rep_sub.accounts.len(), 3);

        // 测试 C：用户误选 <tmp_root>/accounts.json 索引文件时自动转向同级 accounts 目录
        let rep_idx = parse_accounts_from_path_report(&index_path).unwrap();
        assert_eq!(rep_idx.accounts.len(), 3);

        let full_item = rep_root
            .accounts
            .iter()
            .find(|a| a.email == "enc_full@gmail.com")
            .unwrap();
        assert_eq!(full_item.token.refresh_token, "1//0gENC_FULL_REFRESH_TOKEN");
        assert_eq!(
            full_item.notes.as_deref(),
            Some("[标签: cockpit] 本地密文直读")
        );
        assert!(
            !full_item
                .notes
                .as_deref()
                .unwrap_or_default()
                .contains("NeverLeakThisPassword")
        );

        let _ = std::fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn extract_refresh_token_handles_raw_json_and_delimited_lines() {
        assert_eq!(
            extract_refresh_token_input("1//0gABCDEFGHIJKLMNOPQRSTUV").unwrap(),
            "1//0gABCDEFGHIJKLMNOPQRSTUV"
        );
        assert_eq!(
            extract_refresh_token_input("user@gmail.com|1//0gABCDEFGHIJKLMNOPQRSTUV").unwrap(),
            "1//0gABCDEFGHIJKLMNOPQRSTUV"
        );
        assert_eq!(
            extract_refresh_token_input(
                "user@gmail.com----pwd----aux@gmail.com----2FA----1//0gCOCKPITDELIMITED12345"
            )
            .unwrap(),
            "1//0gCOCKPITDELIMITED12345"
        );
        assert_eq!(
            extract_refresh_token_input(
                r#"{"token":{"refresh_token":"1//0gJSONTOKEN1234567890"}}"#
            )
            .unwrap(),
            "1//0gJSONTOKEN1234567890"
        );
        assert!(extract_refresh_token_input("not a valid token").is_err());
    }

    #[test]
    fn export_credentials_formats_roundtrip_cleanly() {
        let a1 = AccountRecord {
            id: "acc-1".into(),
            email: "alpha@example.com".into(),
            name: Some("Alpha".into()),
            token: OAuthToken {
                access_token: "ya29.ephemeral_should_not_export".into(),
                refresh_token: "1//0gEXPORT_TOKEN_ALPHA_123456".into(),
                expiry_timestamp: 1_800_000_000,
                id_token: Some("id-secret".into()),
                project_id: Some("proj-alpha".into()),
                oauth_client_key: Some("antigravity_enterprise".into()),
            },
            bound_proxy_id: None,
            browser_profile_dir: Some("/local/private/path".into()),
            device_profile: DeviceProfile::generate(),
            quota: None,
            disabled: false,
            disabled_reason: None,
            created_at: 1_700_000_000,
            last_used_at: None,
            notes: "主力号".into(),
            cli_alias: "main".into(),
            starred: true,
        };
        let a2 = AccountRecord {
            id: "acc-2".into(),
            email: "beta@example.com".into(),
            token: OAuthToken {
                refresh_token: "1//0gEXPORT_TOKEN_BETA_654321".into(),
                ..a1.token.clone()
            },
            cli_alias: String::new(),
            ..a1.clone()
        };

        // 1. 单号 JSON：不含短期 access_token / 本机路径，且可 100% 无损回读
        let single_json =
            format_accounts_credentials(&[&a1], ExportCredentialFormat::Json).unwrap();
        assert!(!single_json.contains("ya29.ephemeral_should_not_export"));
        assert!(!single_json.contains("/local/private/path"));
        let parsed_single = parse_accounts_from_json_str(&single_json).unwrap();
        assert_eq!(parsed_single.len(), 1);
        assert_eq!(parsed_single[0].email, "alpha@example.com");
        assert_eq!(
            parsed_single[0].token.refresh_token,
            "1//0gEXPORT_TOKEN_ALPHA_123456"
        );
        assert_eq!(
            parsed_single[0].token.project_id.as_deref(),
            Some("proj-alpha")
        );
        assert_eq!(parsed_single[0].notes.as_deref(), Some("主力号"));

        // 2. 多号 JSON + 分隔行均可无损回读
        let batch_json =
            format_accounts_credentials(&[&a1, &a2], ExportCredentialFormat::Json).unwrap();
        let parsed_batch = parse_accounts_from_json_str(&batch_json).unwrap();
        assert_eq!(parsed_batch.len(), 2);

        let delimited =
            format_accounts_credentials(&[&a1, &a2], ExportCredentialFormat::Delimited).unwrap();
        let parsed_delim = parse_accounts_from_text_report(&delimited, None)
            .unwrap()
            .accounts;
        assert_eq!(parsed_delim.len(), 2);
        assert_eq!(
            parsed_delim[1].token.refresh_token,
            "1//0gEXPORT_TOKEN_BETA_654321"
        );

        // 3. 仅 Refresh Token 可被直录提取器识别
        let rt_only =
            format_accounts_credentials(&[&a1], ExportCredentialFormat::RefreshTokenOnly).unwrap();
        assert_eq!(rt_only, "1//0gEXPORT_TOKEN_ALPHA_123456");
        assert_eq!(extract_refresh_token_input(&rt_only).unwrap(), rt_only);

        // 4. 默认文件名清理安全
        assert_eq!(
            suggest_export_filename(&[&a1], ExportCredentialFormat::Json),
            "agy-route-main.json"
        );
        assert!(
            suggest_export_filename(&[&a1, &a2], ExportCredentialFormat::Delimited)
                .starts_with("agy-route-accounts-2-")
        );
    }
}
