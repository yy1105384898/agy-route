//! 三端加密同步包（`.agybundle`）：在 Windows / macOS / Linux 之间安全迁移代理池、账号凭据、
//! DeviceProfile、接力顺位队列与可选 Camoufox 浏览器登录态。
//!
//! 容器格式（`agy-bundle-v1`）：
//! ```text
//! MAGIC (11 bytes): b"AGYBUNDLE1\n"
//! HEADER_LEN (4 bytes, big-endian u32)
//! HEADER_JSON (明文元信息 + KDF 参数 + salt + nonce，可免密 `inspect`，同时作为 AES-GCM AAD 防篡改)
//! CIPHERTEXT (AES-256-GCM 密文，解密后为 gzip 压缩 tar 归档：manifest.json + 可选 browser-profiles/<slug>/...)
//! ```

use std::collections::{HashMap, HashSet};
use std::io::{Cursor, Read, Write};
use std::path::{Component, Path, PathBuf};

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use anyhow::{Context, Result, anyhow, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use chrono::Utc;
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use crate::bridge::upstream::parse_upstream_url;
use crate::core::models::{AccountRecord, AppSettings, ProxyNode};
use crate::core::storage::Store;

const BUNDLE_MAGIC: &[u8; 11] = b"AGYBUNDLE1\n";
const BUNDLE_FORMAT_V1: &str = "agy-bundle-v1";
const KDF_NAME: &str = "pbkdf2-hmac-sha256";
const DEFAULT_KDF_ITERATIONS: u32 = 600_000;
const MIN_PASSPHRASE_LEN: usize = 4;

/// 跳过打包的 Camoufox / Firefox 大体积缓存与运行态锁目录/文件。
const EXCLUDED_PROFILE_NAMES: &[&str] = &[
    "cache2",
    "startupcache",
    "shader-cache",
    "jumplistcache",
    "thumbnails",
    "crash reports",
    "minidumps",
    "datareporting",
    "saved-telemetry-pings",
    "parent.lock",
    ".parentlock",
    "lock",
    "safebrowsing",
    "gmp",
];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BundleHeader {
    pub format: String,
    pub created_at: String,
    pub source_os: String,
    pub source_arch: String,
    pub account_count: usize,
    pub proxy_count: usize,
    pub browser_profile_count: usize,
    pub kdf: String,
    pub iterations: u32,
    pub salt_b64: String,
    pub nonce_b64: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct BundleAccountEntry {
    account: AccountRecord,
    /// 若导出包内包含该账号的 Camoufox Profile，记录归一化目录名用于跨平台重映射。
    #[serde(default)]
    profile_slug: Option<String>,
}

/// 跨平台安全可移植策略子集（绝不包含 Windows/macOS 本机绝对路径）。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct PortableSettings {
    #[serde(default)]
    default_local_hop: String,
    #[serde(default)]
    auto_switch_enabled: bool,
    #[serde(default)]
    auto_switch_quota_group: String,
    #[serde(default)]
    auto_switch_cooldown_secs: u64,
    #[serde(default)]
    auto_switch_min_pct: i32,
    #[serde(default)]
    auto_switch_trigger_pct: i32,
    #[serde(default)]
    auto_switch_mode: String,
    /// 以邮箱序列存储接力队列，导入时按目标端账号 ID 自动重建。
    #[serde(default)]
    auto_switch_order_emails: Vec<String>,
    #[serde(default)]
    auto_switch_fallback_pool: bool,
    #[serde(default)]
    acp_enabled: bool,
    #[serde(default)]
    acp_expose_mode: String,
    #[serde(default)]
    acp_allowed_emails: Vec<String>,
    #[serde(default)]
    acp_quota_floor_pct: i32,
    #[serde(default)]
    acp_strategy: String,
    #[serde(default)]
    acp_auto_failover: bool,
    #[serde(default)]
    acp_dangerously_skip_permissions: bool,
    #[serde(default)]
    mcp_expose_mode: String,
    #[serde(default)]
    mcp_allowed_emails: Vec<String>,
    #[serde(default)]
    mcp_quota_floor_pct: i32,
    #[serde(default)]
    mcp_allow_write_mode: bool,
    #[serde(default)]
    ide_route_mode: String,
    #[serde(default)]
    ide_split_fallback: String,
    #[serde(default)]
    ide_split_extra_account_domains: String,
    #[serde(default)]
    ide_split_hop_domains: String,
    #[serde(default)]
    ide_split_direct_domains: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct BundleManifest {
    format: String,
    exported_at: String,
    source_os: String,
    proxies: Vec<ProxyNode>,
    accounts: Vec<BundleAccountEntry>,
    settings: PortableSettings,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BundleImportMode {
    /// 按代理地址/名称与账号邮箱去重合并，保留目标端已有其余数据。
    Merge,
    /// 清空目标端现有代理与账号后全量导入（适合新机/平板一键克隆）。
    Replace,
}

#[derive(Clone, Debug)]
pub struct BundleExportOptions {
    pub with_browser_profiles: bool,
    /// 可选仅导出指定账号 ID（空表示全量导出）。
    pub only_account_ids: Option<HashSet<String>>,
    /// KDF 迭代次数（生产默认 600_000；测试可降低加快单测）。
    pub kdf_iterations: u32,
}

impl Default for BundleExportOptions {
    fn default() -> Self {
        Self {
            with_browser_profiles: false,
            only_account_ids: None,
            kdf_iterations: DEFAULT_KDF_ITERATIONS,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct BundleImportOptions {
    pub mode: Option<BundleImportMode>,
    /// 是否强制覆盖目标端 `default_local_hop`（跨 OS 导入时默认 false，避免把 Windows 的 127.0.0.1:10808 覆盖到 Linux VPS/平板）。
    pub sync_local_hop: bool,
    /// 是否同时导入策略设置（接力顺位、ACP/MCP 护栏、分流规则；默认 true）。
    pub sync_settings: bool,
}

impl BundleImportOptions {
    pub fn effective_mode(&self) -> BundleImportMode {
        self.mode.unwrap_or(BundleImportMode::Merge)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BundleExportSummary {
    pub output_path: String,
    pub file_size_bytes: u64,
    pub proxy_count: usize,
    pub account_count: usize,
    pub browser_profile_count: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BundleImportSummary {
    pub source_os: String,
    pub mode: String,
    pub proxies_added: usize,
    pub proxies_updated: usize,
    pub accounts_added: usize,
    pub accounts_updated: usize,
    pub browser_profiles_restored: usize,
    pub settings_synced: bool,
}

fn derive_key(passphrase: &str, salt: &[u8], iterations: u32) -> Result<[u8; 32]> {
    if passphrase.chars().count() < MIN_PASSPHRASE_LEN {
        bail!("加密口令长度至少需要 {MIN_PASSPHRASE_LEN} 个字符");
    }
    if iterations < 1_000 {
        bail!("KDF 迭代次数异常 ({iterations})");
    }
    let mut key = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<Sha256>(passphrase.as_bytes(), salt, iterations, &mut key);
    Ok(key)
}

fn sanitize_profile_slug(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == '.' {
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches(|c| c == '.' || c == '_');
    if trimmed.is_empty() {
        "profile".to_string()
    } else {
        trimmed.chars().take(64).collect()
    }
}

fn should_skip_profile_entry(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    EXCLUDED_PROFILE_NAMES.iter().any(|&ex| lower == ex)
}

fn append_filtered_dir<W: Write>(
    tar: &mut tar::Builder<W>,
    src_root: &Path,
    archive_prefix: &Path,
) -> Result<()> {
    let entries = match std::fs::read_dir(src_root) {
        Ok(e) => e,
        Err(_) => return Ok(()),
    };
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let name_str = file_name.to_string_lossy();
        if should_skip_profile_entry(&name_str) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        let rel = archive_prefix.join(&file_name);
        if meta.is_dir() {
            append_filtered_dir(tar, &path, &rel)?;
        } else if meta.is_file() {
            // 忽略单个超过 64MB 的异常缓存文件，防止同步包膨胀
            if meta.len() > 64 * 1024 * 1024 {
                continue;
            }
            let _ = tar.append_path_with_name(&path, &rel);
        }
    }
    Ok(())
}

fn canonical_proxy_key(p: &ProxyNode) -> Option<String> {
    parse_upstream_url(&p.upstream_url)
        .ok()
        .map(|u| u.to_canonical_url().to_ascii_lowercase())
}

fn build_portable_settings(settings: &AppSettings, accounts: &[AccountRecord]) -> PortableSettings {
    let id_to_email: HashMap<&str, String> = accounts
        .iter()
        .map(|a| (a.id.as_str(), a.email.clone()))
        .collect();
    let map_ids = |ids: &[String]| -> Vec<String> {
        ids.iter()
            .filter_map(|id| id_to_email.get(id.as_str()).cloned())
            .collect()
    };
    PortableSettings {
        default_local_hop: settings.default_local_hop.clone(),
        auto_switch_enabled: settings.auto_switch_enabled,
        auto_switch_quota_group: settings.auto_switch_quota_group.clone(),
        auto_switch_cooldown_secs: settings.auto_switch_cooldown_secs,
        auto_switch_min_pct: settings.auto_switch_min_pct,
        auto_switch_trigger_pct: settings.auto_switch_trigger_pct,
        auto_switch_mode: settings.auto_switch_mode.clone(),
        auto_switch_order_emails: map_ids(&settings.auto_switch_order),
        auto_switch_fallback_pool: settings.auto_switch_fallback_pool,
        acp_enabled: settings.acp_enabled,
        acp_expose_mode: settings.acp_expose_mode.clone(),
        acp_allowed_emails: map_ids(&settings.acp_allowed_accounts),
        acp_quota_floor_pct: settings.acp_quota_floor_pct,
        acp_strategy: settings.acp_strategy.clone(),
        acp_auto_failover: settings.acp_auto_failover,
        acp_dangerously_skip_permissions: settings.acp_dangerously_skip_permissions,
        mcp_expose_mode: settings.mcp_expose_mode.clone(),
        mcp_allowed_emails: map_ids(&settings.mcp_allowed_accounts),
        mcp_quota_floor_pct: settings.mcp_quota_floor_pct,
        mcp_allow_write_mode: settings.mcp_allow_write_mode,
        ide_route_mode: settings.ide_route_mode.clone(),
        ide_split_fallback: settings.ide_split_fallback.clone(),
        ide_split_extra_account_domains: settings.ide_split_extra_account_domains.clone(),
        ide_split_hop_domains: settings.ide_split_hop_domains.clone(),
        ide_split_direct_domains: settings.ide_split_direct_domains.clone(),
    }
}

/// 导出跨平台加密同步包（`.agybundle`）。
pub fn export_bundle(
    store: &Store,
    output_path: &Path,
    passphrase: &str,
    opts: &BundleExportOptions,
) -> Result<BundleExportSummary> {
    let mut salt = [0u8; 16];
    let mut nonce_bytes = [0u8; 12];
    rand::rngs::OsRng.fill_bytes(&mut salt);
    rand::rngs::OsRng.fill_bytes(&mut nonce_bytes);
    let key = derive_key(passphrase, &salt, opts.kdf_iterations)?;

    let settings = store.load_settings()?;
    let all_proxies = store.list_proxies()?;
    let all_accounts = store.list_accounts()?;

    let selected_accounts: Vec<AccountRecord> = match &opts.only_account_ids {
        Some(filter) if !filter.is_empty() => all_accounts
            .into_iter()
            .filter(|a| filter.contains(&a.id))
            .collect(),
        _ => all_accounts,
    };

    let selected_proxies: Vec<ProxyNode> = if opts.only_account_ids.is_some() {
        let used_pids: HashSet<&str> = selected_accounts
            .iter()
            .filter_map(|a| a.bound_proxy_id.as_deref())
            .collect();
        all_proxies
            .into_iter()
            .filter(|p| used_pids.contains(p.id.as_str()))
            .collect()
    } else {
        all_proxies
    };

    // 打包 tar.gz（manifest.json + 可选 browser-profiles/<slug>/...）
    let mut tar_gz_buf: Vec<u8> = Vec::new();
    let mut profile_sources: Vec<(String, PathBuf)> = Vec::new();
    let mut used_slugs: HashSet<String> = HashSet::new();
    let mut account_entries: Vec<BundleAccountEntry> = Vec::with_capacity(selected_accounts.len());

    for mut acc in selected_accounts {
        let mut slug_opt = None;
        if opts.with_browser_profiles
            && let Some(ref raw_dir) = acc.browser_profile_dir
        {
            let p = PathBuf::from(raw_dir.trim());
            if p.is_dir() {
                let base_slug = p
                    .file_name()
                    .and_then(|s| s.to_str())
                    .map(sanitize_profile_slug)
                    .unwrap_or_else(|| sanitize_profile_slug(&acc.email));
                let mut slug = base_slug.clone();
                let mut idx = 2usize;
                while !used_slugs.insert(slug.clone()) {
                    slug = format!("{base_slug}-{idx}");
                    idx += 1;
                }
                profile_sources.push((slug.clone(), p));
                slug_opt = Some(slug);
            }
        }
        // 不携带源机本机绝对路径，防止 Windows 路径污染 Linux/macOS
        acc.browser_profile_dir = None;
        account_entries.push(BundleAccountEntry {
            account: acc,
            profile_slug: slug_opt,
        });
    }

    let portable_settings = build_portable_settings(
        &settings,
        &account_entries
            .iter()
            .map(|e| e.account.clone())
            .collect::<Vec<_>>(),
    );

    let now_rfc3339 = Utc::now().to_rfc3339();
    let manifest = BundleManifest {
        format: BUNDLE_FORMAT_V1.to_string(),
        exported_at: now_rfc3339.clone(),
        source_os: std::env::consts::OS.to_string(),
        proxies: selected_proxies,
        accounts: account_entries,
        settings: portable_settings,
    };

    {
        let gz = GzEncoder::new(&mut tar_gz_buf, Compression::default());
        let mut tar = tar::Builder::new(gz);
        let manifest_bytes = serde_json::to_vec_pretty(&manifest)?;
        let mut hdr = tar::Header::new_gnu();
        hdr.set_size(manifest_bytes.len() as u64);
        hdr.set_mode(0o600);
        hdr.set_cksum();
        tar.append_data(&mut hdr, "manifest.json", Cursor::new(&manifest_bytes))?;

        for (slug, src_dir) in &profile_sources {
            let prefix = PathBuf::from("browser-profiles").join(slug);
            append_filtered_dir(&mut tar, src_dir, &prefix)?;
        }
        let gz = tar.into_inner()?;
        gz.finish()?;
    }

    let header = BundleHeader {
        format: BUNDLE_FORMAT_V1.to_string(),
        created_at: now_rfc3339,
        source_os: std::env::consts::OS.to_string(),
        source_arch: std::env::consts::ARCH.to_string(),
        account_count: manifest.accounts.len(),
        proxy_count: manifest.proxies.len(),
        browser_profile_count: profile_sources.len(),
        kdf: KDF_NAME.to_string(),
        iterations: opts.kdf_iterations,
        salt_b64: STANDARD.encode(salt),
        nonce_b64: STANDARD.encode(nonce_bytes),
    };
    let header_bytes = serde_json::to_vec(&header)?;
    let cipher = Aes256Gcm::new_from_slice(&key).map_err(|_| anyhow!("初始化 AES-256-GCM 失败"))?;
    let nonce = Nonce::from_slice(&nonce_bytes);
    let ciphertext = cipher
        .encrypt(
            nonce,
            Payload {
                msg: &tar_gz_buf,
                aad: &header_bytes,
            },
        )
        .map_err(|_| anyhow!("加密同步包失败"))?;

    if let Some(parent) = output_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }

    let tmp_path = output_path.with_extension("agybundle.tmp");
    {
        let mut f = std::fs::File::create(&tmp_path)
            .with_context(|| format!("创建导出文件失败: {}", tmp_path.display()))?;
        f.write_all(BUNDLE_MAGIC)?;
        f.write_all(&(header_bytes.len() as u32).to_be_bytes())?;
        f.write_all(&header_bytes)?;
        f.write_all(&ciphertext)?;
        f.sync_all()?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp_path, output_path)
        .with_context(|| format!("写入导出文件失败: {}", output_path.display()))?;
    let file_size_bytes = std::fs::metadata(output_path)?.len();

    Ok(BundleExportSummary {
        output_path: output_path.display().to_string(),
        file_size_bytes,
        proxy_count: manifest.proxies.len(),
        account_count: manifest.accounts.len(),
        browser_profile_count: profile_sources.len(),
    })
}

fn read_bundle_parts(input_path: &Path) -> Result<(BundleHeader, Vec<u8>, Vec<u8>)> {
    let raw = std::fs::read(input_path)
        .with_context(|| format!("读取同步包失败: {}", input_path.display()))?;
    if raw.len() < BUNDLE_MAGIC.len() + 4 {
        bail!("文件过短，不是有效的 .agybundle 同步包");
    }
    if &raw[..BUNDLE_MAGIC.len()] != BUNDLE_MAGIC {
        bail!("文件魔数不匹配，不是有效的 agy-route 加密同步包");
    }
    let len_start = BUNDLE_MAGIC.len();
    let mut len_buf = [0u8; 4];
    len_buf.copy_from_slice(&raw[len_start..len_start + 4]);
    let header_len = u32::from_be_bytes(len_buf) as usize;
    let hdr_start = len_start + 4;
    if header_len == 0 || header_len > 1024 * 1024 || raw.len() < hdr_start + header_len + 16 {
        bail!("同步包头部损坏或截断");
    }
    let header_bytes = raw[hdr_start..hdr_start + header_len].to_vec();
    let header: BundleHeader =
        serde_json::from_slice(&header_bytes).context("解析同步包头 JSON 失败")?;
    if header.format != BUNDLE_FORMAT_V1 {
        bail!("不支持的同步包格式版本: {}", header.format);
    }
    let ciphertext = raw[hdr_start + header_len..].to_vec();
    Ok((header, header_bytes, ciphertext))
}

/// 免密检视 `.agybundle` 同步包元信息（来源平台、账号/代理数、是否包含浏览器登录态）。
pub fn inspect_bundle(input_path: &Path) -> Result<BundleHeader> {
    let (header, _, _) = read_bundle_parts(input_path)?;
    Ok(header)
}

fn validate_safe_relative_path(path: &Path) -> Result<PathBuf> {
    let mut clean = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Normal(p) => clean.push(p),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                bail!("同步包内检测到非法路径穿越条目: {}", path.display());
            }
        }
    }
    if clean.as_os_str().is_empty() {
        bail!("同步包内存在空路径条目");
    }
    Ok(clean)
}

/// 解密并导入 `.agybundle` 同步包，所有敏感字段自动按当前平台原生加密（DPAPI / CommonCrypto / Linux AES）重新落盘。
pub fn import_bundle(
    store: &Store,
    input_path: &Path,
    passphrase: &str,
    opts: &BundleImportOptions,
) -> Result<BundleImportSummary> {
    let (header, header_bytes, ciphertext) = read_bundle_parts(input_path)?;
    let salt = STANDARD
        .decode(&header.salt_b64)
        .context("解码同步包 salt 失败")?;
    let nonce_vec = STANDARD
        .decode(&header.nonce_b64)
        .context("解码同步包 nonce 失败")?;
    if nonce_vec.len() != 12 {
        bail!("同步包 nonce 长度非法");
    }
    let key = derive_key(passphrase, &salt, header.iterations)?;
    let cipher = Aes256Gcm::new_from_slice(&key).map_err(|_| anyhow!("初始化 AES-256-GCM 失败"))?;
    let plain_tar_gz = cipher
        .decrypt(
            Nonce::from_slice(&nonce_vec),
            Payload {
                msg: &ciphertext,
                aad: &header_bytes,
            },
        )
        .map_err(|_| anyhow!("解密同步包失败：口令错误或文件已被篡改"))?;

    // 第一遍解压 manifest.json，并安全提取可选 browser-profiles/<slug>/...
    let mut manifest_opt: Option<BundleManifest> = None;
    let profiles_root = store.data_dir().join("browser-profiles");
    let mut restored_slugs: HashSet<String> = HashSet::new();

    {
        let gz = GzDecoder::new(Cursor::new(&plain_tar_gz));
        let mut archive = tar::Archive::new(gz);
        for entry_res in archive.entries()? {
            let mut entry = entry_res?;
            let etype = entry.header().entry_type();
            if etype.is_symlink() || etype.is_hard_link() {
                continue;
            }
            let raw_path = entry.path()?.into_owned();
            let safe_rel = validate_safe_relative_path(&raw_path)?;
            if safe_rel == Path::new("manifest.json") {
                let mut bytes = Vec::new();
                entry.read_to_end(&mut bytes)?;
                let m: BundleManifest =
                    serde_json::from_slice(&bytes).context("解析 manifest.json 失败")?;
                manifest_opt = Some(m);
            } else if let Ok(sub) = safe_rel.strip_prefix("browser-profiles") {
                let mut comps = sub.components();
                let Some(Component::Normal(slug_os)) = comps.next() else {
                    continue;
                };
                let slug = sanitize_profile_slug(&slug_os.to_string_lossy());
                let dest = profiles_root.join(sub);
                if etype.is_dir() {
                    std::fs::create_dir_all(&dest)?;
                } else if etype.is_file() {
                    if let Some(parent) = dest.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    let mut out = std::fs::File::create(&dest)?;
                    std::io::copy(&mut entry, &mut out)?;
                    restored_slugs.insert(slug);
                }
            }
        }
    }

    let manifest = manifest_opt.ok_or_else(|| anyhow!("同步包缺少 manifest.json"))?;
    let mode = opts.effective_mode();

    if mode == BundleImportMode::Replace {
        for acc in store.list_accounts()? {
            let _ = store.delete_account(&acc.id);
        }
        for px in store.list_proxies()? {
            let _ = store.delete_proxy(&px.id);
        }
    }

    // 1. 合并/导入代理节点并记录 old_proxy_id -> target_proxy_id 映射
    let existing_proxies = store.list_proxies()?;
    let mut by_id: HashMap<String, ProxyNode> = HashMap::new();
    let mut by_canonical: HashMap<String, ProxyNode> = HashMap::new();
    let mut by_name: HashMap<String, ProxyNode> = HashMap::new();
    let mut used_ports: HashSet<u16> = HashSet::new();

    for p in existing_proxies {
        used_ports.insert(p.local_port);
        if let Some(ck) = canonical_proxy_key(&p) {
            by_canonical.insert(ck, p.clone());
        }
        by_name.insert(p.name.to_ascii_lowercase(), p.clone());
        by_id.insert(p.id.clone(), p);
    }

    let mut proxy_id_map: HashMap<String, String> = HashMap::new();
    let mut proxies_added = 0usize;
    let mut proxies_updated = 0usize;
    let cur_target_hop = store
        .load_settings()
        .ok()
        .map(|s| s.default_local_hop.trim().to_string())
        .filter(|s| !s.is_empty());
    let remap_cross_os_hop = !opts.sync_local_hop && manifest.source_os != std::env::consts::OS;

    for mut incoming in manifest.proxies {
        let old_id = incoming.id.clone();
        let matched = by_id
            .get(&old_id)
            .cloned()
            .or_else(|| {
                canonical_proxy_key(&incoming).and_then(|ck| by_canonical.get(&ck).cloned())
            })
            .or_else(|| by_name.get(&incoming.name.to_ascii_lowercase()).cloned());

        if let Some(existing) = matched {
            incoming.id = existing.id.clone();
            incoming.local_port = existing.local_port;
            if remap_cross_os_hop {
                incoming.local_hop = existing.local_hop.clone();
            }
            store.upsert_proxy(&incoming)?;
            proxy_id_map.insert(old_id, existing.id);
            proxies_updated += 1;
        } else {
            if remap_cross_os_hop {
                incoming.local_hop = cur_target_hop.clone();
            }
            if used_ports.contains(&incoming.local_port) {
                incoming.local_port = store.allocate_free_port()?;
            }
            used_ports.insert(incoming.local_port);
            store.upsert_proxy(&incoming)?;
            proxy_id_map.insert(old_id, incoming.id.clone());
            by_id.insert(incoming.id.clone(), incoming);
            proxies_added += 1;
        }
    }

    // 2. 合并/导入账号并重建代理绑定与跨平台浏览器目录映射
    let existing_accounts = store.list_accounts()?;
    let mut acc_by_email: HashMap<String, AccountRecord> = existing_accounts
        .into_iter()
        .map(|a| (a.email.to_ascii_lowercase(), a))
        .collect();

    let mut accounts_added = 0usize;
    let mut accounts_updated = 0usize;

    for entry in manifest.accounts {
        let mut acc = entry.account;
        let mapped_proxy = acc
            .bound_proxy_id
            .as_deref()
            .and_then(|old_pid| proxy_id_map.get(old_pid).cloned());
        acc.bound_proxy_id = mapped_proxy;

        if let Some(ref slug) = entry.profile_slug
            && restored_slugs.contains(slug)
        {
            acc.browser_profile_dir = Some(profiles_root.join(slug).display().to_string());
        }

        let email_key = acc.email.to_ascii_lowercase();
        if let Some(existing) = acc_by_email.get(&email_key) {
            acc.id = existing.id.clone();
            if acc.browser_profile_dir.is_none() {
                acc.browser_profile_dir = existing.browser_profile_dir.clone();
            }
            store.upsert_account(&acc)?;
            acc_by_email.insert(email_key, acc);
            accounts_updated += 1;
        } else {
            store.upsert_account(&acc)?;
            acc_by_email.insert(email_key, acc);
            accounts_added += 1;
        }
    }

    // 3. 同步跨平台策略设置（按邮箱精准映射接力队列与 ACP/MCP 白名单）
    let mut settings_synced = false;
    if opts.sync_settings {
        let mut target_settings = store.load_settings()?;
        let email_to_id: HashMap<String, String> = store
            .list_accounts()?
            .into_iter()
            .map(|a| (a.email.to_ascii_lowercase(), a.id))
            .collect();
        let resolve_emails = |emails: &[String]| -> Vec<String> {
            emails
                .iter()
                .filter_map(|e| email_to_id.get(&e.to_ascii_lowercase()).cloned())
                .collect()
        };

        let ps = &manifest.settings;
        if opts.sync_local_hop
            || (manifest.source_os == std::env::consts::OS
                && target_settings.default_local_hop.trim().is_empty())
        {
            target_settings.default_local_hop = ps.default_local_hop.clone();
        }
        target_settings.auto_switch_enabled = ps.auto_switch_enabled;
        if !ps.auto_switch_quota_group.is_empty() {
            target_settings.auto_switch_quota_group = ps.auto_switch_quota_group.clone();
        }
        if ps.auto_switch_cooldown_secs > 0 {
            target_settings.auto_switch_cooldown_secs = ps.auto_switch_cooldown_secs;
        }
        target_settings.auto_switch_min_pct = ps.auto_switch_min_pct;
        target_settings.auto_switch_trigger_pct = ps.auto_switch_trigger_pct;
        if !ps.auto_switch_mode.is_empty() {
            target_settings.auto_switch_mode = ps.auto_switch_mode.clone();
        }
        let mapped_order = resolve_emails(&ps.auto_switch_order_emails);
        if !mapped_order.is_empty() || mode == BundleImportMode::Replace {
            target_settings.auto_switch_order = mapped_order;
        }
        target_settings.auto_switch_fallback_pool = ps.auto_switch_fallback_pool;

        target_settings.acp_enabled = ps.acp_enabled;
        if !ps.acp_expose_mode.is_empty() {
            target_settings.acp_expose_mode = ps.acp_expose_mode.clone();
        }
        target_settings.acp_allowed_accounts = resolve_emails(&ps.acp_allowed_emails);
        target_settings.acp_quota_floor_pct = ps.acp_quota_floor_pct;
        if !ps.acp_strategy.is_empty() {
            target_settings.acp_strategy = ps.acp_strategy.clone();
        }
        target_settings.acp_auto_failover = ps.acp_auto_failover;
        target_settings.acp_dangerously_skip_permissions = ps.acp_dangerously_skip_permissions;

        if !ps.mcp_expose_mode.is_empty() {
            target_settings.mcp_expose_mode = ps.mcp_expose_mode.clone();
        }
        target_settings.mcp_allowed_accounts = resolve_emails(&ps.mcp_allowed_emails);
        target_settings.mcp_quota_floor_pct = ps.mcp_quota_floor_pct;
        target_settings.mcp_allow_write_mode = ps.mcp_allow_write_mode;

        if !ps.ide_route_mode.is_empty() {
            target_settings.ide_route_mode = ps.ide_route_mode.clone();
        }
        if !ps.ide_split_fallback.is_empty() {
            target_settings.ide_split_fallback = ps.ide_split_fallback.clone();
        }
        target_settings.ide_split_extra_account_domains =
            ps.ide_split_extra_account_domains.clone();
        target_settings.ide_split_hop_domains = ps.ide_split_hop_domains.clone();
        target_settings.ide_split_direct_domains = ps.ide_split_direct_domains.clone();

        store.save_settings(&target_settings)?;
        settings_synced = true;
    }

    Ok(BundleImportSummary {
        source_os: manifest.source_os,
        mode: match mode {
            BundleImportMode::Merge => "merge".to_string(),
            BundleImportMode::Replace => "replace".to_string(),
        },
        proxies_added,
        proxies_updated,
        accounts_added,
        accounts_updated,
        browser_profiles_restored: restored_slugs.len(),
        settings_synced,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::models::{DeviceProfile, OAuthToken};

    fn make_temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "agy-bundle-test-{tag}-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn bundle_export_inspect_import_roundtrip_and_security() {
        let src_dir = make_temp_dir("src");
        let dst_dir = make_temp_dir("dst");
        let bundle_path = src_dir.join("sync.agybundle");

        let src_store = Store::open_in(&src_dir).unwrap();
        let p1 = ProxyNode {
            id: "p-bundle-1".into(),
            name: "us-home-1".into(),
            local_port: 10901,
            upstream_url: "socks5://u:p@1.2.3.4:1080".into(),
            local_hop: None,
            prefer_ipv6_local_dns: false,
            nature: "US".into(),
            enabled: true,
            bridge_mode: crate::core::models::BridgeMode::Managed,
            external_port: None,
            country_code: Some("US".into()),
            isp: None,
            external_relay: None,
            source: "manual".into(),
            last_egress_ip: None,
            last_latency_ms: None,
            hk_redirected: None,
            last_checked_at: None,
            last_error: None,
            notes: String::new(),
        };
        src_store.upsert_proxy(&p1).unwrap();

        let profile_dir = src_dir.join("browser-profiles").join("alice_demo");
        std::fs::create_dir_all(profile_dir.join("cache2")).unwrap();
        std::fs::write(profile_dir.join("cookies.sqlite"), b"fake-cookies-db").unwrap();
        std::fs::write(profile_dir.join("cache2").join("big.bin"), b"skip-me").unwrap();

        let acc = AccountRecord {
            id: "acc-bundle-1".into(),
            email: "alice@gmail.com".into(),
            name: Some("Alice".into()),
            token: OAuthToken {
                access_token: "ya29.test_access".into(),
                refresh_token: "1//0gTEST_BUNDLE_REFRESH".into(),
                expiry_timestamp: 1_900_000_000,
                project_id: Some("proj-demo".into()),
                oauth_client_key: Some("antigravity".into()),
                id_token: None,
            },
            bound_proxy_id: Some(p1.id.clone()),
            browser_profile_dir: Some(profile_dir.display().to_string()),
            device_profile: DeviceProfile::generate(),
            quota: None,
            disabled: false,
            disabled_reason: None,
            created_at: 1_700_000_000,
            last_used_at: None,
            notes: String::new(),
            cli_alias: "alice".into(),
            starred: true,
        };
        src_store.upsert_account(&acc).unwrap();

        let mut settings = src_store.load_settings().unwrap();
        settings.auto_switch_order = vec![acc.id.clone()];
        settings.acp_quota_floor_pct = 25;
        src_store.save_settings(&settings).unwrap();

        let exp = export_bundle(
            &src_store,
            &bundle_path,
            "my-strong-pass",
            &BundleExportOptions {
                with_browser_profiles: true,
                only_account_ids: None,
                kdf_iterations: 2_000,
            },
        )
        .unwrap();
        assert_eq!(exp.proxy_count, 1);
        assert_eq!(exp.account_count, 1);
        assert_eq!(exp.browser_profile_count, 1);

        // 免密 inspect
        let hdr = inspect_bundle(&bundle_path).unwrap();
        assert_eq!(hdr.account_count, 1);
        assert_eq!(hdr.proxy_count, 1);
        assert_eq!(hdr.browser_profile_count, 1);

        // 错误口令必须失败
        let dst_store = Store::open_in(&dst_dir).unwrap();
        let bad = import_bundle(
            &dst_store,
            &bundle_path,
            "wrong-pass",
            &BundleImportOptions::default(),
        );
        assert!(bad.is_err());

        // 正确口令导入并验证代理绑定、星标、接力队列和过滤后的浏览器 Profile 重映射
        let imp = import_bundle(
            &dst_store,
            &bundle_path,
            "my-strong-pass",
            &BundleImportOptions {
                mode: Some(BundleImportMode::Merge),
                sync_local_hop: false,
                sync_settings: true,
            },
        )
        .unwrap();
        assert_eq!(imp.proxies_added, 1);
        assert_eq!(imp.accounts_added, 1);
        assert_eq!(imp.browser_profiles_restored, 1);

        let dst_accounts = dst_store.list_accounts().unwrap();
        assert_eq!(dst_accounts.len(), 1);
        assert_eq!(dst_accounts[0].token.refresh_token, "1//0gTEST_BUNDLE_REFRESH");
        assert!(dst_accounts[0].starred);
        assert!(dst_accounts[0].bound_proxy_id.is_some());
        let restored_dir = PathBuf::from(dst_accounts[0].browser_profile_dir.as_ref().unwrap());
        assert!(restored_dir.starts_with(dst_dir.join("browser-profiles")));
        assert!(restored_dir.join("cookies.sqlite").is_file());
        assert!(!restored_dir.join("cache2").exists());

        let dst_settings = dst_store.load_settings().unwrap();
        assert_eq!(dst_settings.auto_switch_order, vec![dst_accounts[0].id.clone()]);
        assert_eq!(dst_settings.acp_quota_floor_pct, 25);

        let _ = std::fs::remove_dir_all(&src_dir);
        let _ = std::fs::remove_dir_all(&dst_dir);
    }
}
