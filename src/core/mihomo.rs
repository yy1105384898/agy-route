//! 内嵌受管 Mihomo (Clash Meta) 内核生命周期管理、订阅拉取、多 `listeners` 隔离配置生成与 REST API 客户端。
//!
//! 关键安全与零侵入护栏：
//! 1. 绝不开 TUN、绝不修改系统代理、绝不占用 7890/7897/9090；控制口默认 `127.0.0.1:19920`（随机 Token，冲突顺延），
//!    节点内部 SOCKS5 listener 映射在 `127.0.0.1:11900-11999`，与本机 Clash Verge / Mihomo Party 物理隔离。
//! 2. 懒启动原则：未启用任何 Mihomo 出口节点（或顶部代理出口总开关已关闭）且未主动测速时，不启动 Mihomo 子进程（零开销）。
//! 3. Windows 绑定 Job Object (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`)，即使主进程异常退出也会由内核同步清理子进程，零僵尸占用。
//! 4. 所有本地控制面 HTTP 调用显式 `.no_proxy()`，绝不被环境变量代理劫持。

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::TcpListener as StdTcpListener;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use rand::RngCore as _;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, Semaphore};

use crate::bridge::probe::{ProxyTarget, build_http_client_for_target};
use crate::core::mihomo_uri::{
    build_node_summaries, mask_subscription_url, parse_subscription_content,
    parse_subscription_userinfo, runtime_proxy_name,
};
use crate::core::models::{
    AppSettings, BridgeMode, MIHOMO_CONTROL_PORT, MIHOMO_DIALER_DIRECT_SENTINEL, MIHOMO_HOP_PORT,
    MihomoStatusSnapshot, MihomoSubscription, MihomoSubscriptionSummary, ProxyNode,
};
use crate::core::storage::Store;

const MAX_MIHOMO_LOGS: usize = 60;
const MIHOMO_RELEASES_API: &str = "https://api.github.com/repos/MetaCubeX/mihomo/releases/latest";
const DELAY_TEST_URL: &str = "https://www.gstatic.com/generate_204";

/// 解析数据目录下受管 Mihomo 运行目录（`<data_dir>/mihomo`）。
pub fn mihomo_data_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("mihomo")
}

/// 期望的受管 Mihomo 可执行文件名。
pub fn mihomo_binary_name() -> &'static str {
    #[cfg(windows)]
    {
        "mihomo.exe"
    }
    #[cfg(not(windows))]
    {
        "mihomo"
    }
}

/// 按优先级探测可用的 Mihomo 内核可执行文件：
/// 1. 用户自定义 `settings.mihomo_executable`；
/// 2. 当前程序同目录 `<exe_dir>/mihomo(.exe)`（随安装包开箱内置）；
/// 3. 数据目录托管版 `<data_dir>/mihomo/mihomo(.exe)`（UI 一键下载落盘）。
pub fn detect_mihomo_executable(data_dir: &Path, settings: &AppSettings) -> Option<PathBuf> {
    let custom = settings.mihomo_executable.trim();
    if !custom.is_empty() {
        let p = PathBuf::from(custom);
        if p.is_file() {
            return Some(p);
        }
    }

    let bin = mihomo_binary_name();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let beside = dir.join(bin);
            if beside.is_file() {
                return Some(beside);
            }
            #[cfg(target_os = "macos")]
            {
                let res_bin = dir.join("../Resources").join(bin);
                if res_bin.is_file() {
                    return Some(res_bin);
                }
            }
        }
    }

    let managed = mihomo_data_dir(data_dir).join(bin);
    if managed.is_file() {
        return Some(managed);
    }

    None
}

/// 读取指定 Mihomo 二进制的版本号首行（如 `Mihomo Meta v1.19.x ...`）。
pub fn read_mihomo_version(exe: &Path) -> Option<String> {
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("-v")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd.output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let first = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(str::to_string);
    first.or_else(|| {
        let err = String::from_utf8_lossy(&out.stderr);
        err.lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .map(str::to_string)
    })
}

/// 从 GitHub 官方 Release 一键下载当前平台对应的 Mihomo 稳定版内核至 `<data_dir>/mihomo/`（支持直连优先 + 失败/过慢自动切镜像）。
pub async fn download_mihomo_kernel(
    data_dir: &Path,
    target: &ProxyTarget,
    github_download_mirror: &str,
) -> Result<PathBuf> {
    let client = build_http_client_for_target(target, 30)?;
    let resp = client
        .get(MIHOMO_RELEASES_API)
        .header(reqwest::header::USER_AGENT, "agy-route-mihomo-downloader")
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .send()
        .await
        .context("请求 MetaCubeX/mihomo 最新版本信息失败")?;
    if !resp.status().is_success() {
        bail!("GitHub Release API 返回异常状态: {}", resp.status());
    }
    let release: Value = resp.json().await.context("解析 Release JSON 失败")?;
    let assets = release
        .get("assets")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("Release 中缺少 assets 列表"))?;

    let (asset_name, download_url) = pick_mihomo_release_asset(assets)?;

    let mdir = mihomo_data_dir(data_dir);
    std::fs::create_dir_all(&mdir)
        .with_context(|| format!("创建 Mihomo 目录失败: {}", mdir.display()))?;
    let archive_path = mdir.join(format!("download-{asset_name}"));
    let extract_dir = mdir.join(format!("extract-{}", uuid::Uuid::new_v4()));
    let _ = std::fs::remove_dir_all(&extract_dir);
    std::fs::create_dir_all(&extract_dir)?;

    let proxy_slice = if matches!(target, ProxyTarget::Direct) {
        Vec::new()
    } else {
        vec![target.clone()]
    };
    let (bytes, _channel) = crate::core::updater::download_bytes_with_mirror_fallback(
        &download_url,
        github_download_mirror,
        &proxy_slice,
        "agy-route-mihomo-downloader",
        1024 * 1024,
    )
    .await
    .with_context(|| format!("下载 {asset_name} 失败"))?;
    std::fs::write(&archive_path, &bytes)?;

    let bin_name = mihomo_binary_name();
    let final_path = mdir.join(bin_name);
    let extracted_bin = extract_mihomo_archive(&archive_path, &extract_dir, &asset_name)?;

    // 验证版本正常可执行再替换落盘
    let ver = read_mihomo_version(&extracted_bin);
    if ver.is_none() {
        let _ = std::fs::remove_file(&archive_path);
        let _ = std::fs::remove_dir_all(&extract_dir);
        bail!("解压后的 Mihomo 二进制无法执行 `-v`，已中止安装");
    }

    let tmp_target = mdir.join(format!("{bin_name}.new"));
    std::fs::copy(&extracted_bin, &tmp_target)
        .with_context(|| format!("复制新内核失败: {}", tmp_target.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp_target, std::fs::Permissions::from_mode(0o755));
    }
    if final_path.exists() {
        let _ = std::fs::remove_file(&final_path);
    }
    std::fs::rename(&tmp_target, &final_path)
        .with_context(|| format!("落盘 Mihomo 内核失败: {}", final_path.display()))?;

    let _ = std::fs::remove_file(&archive_path);
    let _ = std::fs::remove_dir_all(&extract_dir);
    Ok(final_path)
}

fn pick_mihomo_release_asset(assets: &[Value]) -> Result<(String, String)> {
    let candidates: Vec<(String, String)> = assets
        .iter()
        .filter_map(|a| {
            let name = a.get("name")?.as_str()?.to_string();
            let url = a.get("browser_download_url")?.as_str()?.to_string();
            Some((name, url))
        })
        .collect();

    let patterns: &[(&str, &str)] = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => &[
            ("mihomo-windows-amd64-compatible-v", ".zip"),
            ("mihomo-windows-amd64-v", ".zip"),
        ],
        ("windows", "aarch64") => &[("mihomo-windows-arm64-v", ".zip")],
        ("macos", "aarch64") => &[("mihomo-darwin-arm64-v", ".gz")],
        ("macos", "x86_64") => &[
            ("mihomo-darwin-amd64-compatible-v", ".gz"),
            ("mihomo-darwin-amd64-v", ".gz"),
        ],
        ("linux", "x86_64") => &[
            ("mihomo-linux-amd64-compatible-v", ".gz"),
            ("mihomo-linux-amd64-v", ".gz"),
        ],
        ("linux", "aarch64") => &[("mihomo-linux-arm64-v", ".gz")],
        (os, arch) => bail!("暂不支持自动下载 {os}/{arch} 平台的 Mihomo 内核，请手动指定可执行路径"),
    };

    for (prefix, suffix) in patterns {
        if let Some(found) = candidates.iter().find(|(name, _)| {
            name.starts_with(prefix) && name.ends_with(suffix) && !name.contains("go12")
        }) {
            return Ok(found.clone());
        }
        if let Some(found) = candidates
            .iter()
            .find(|(name, _)| name.starts_with(prefix) && name.ends_with(suffix))
        {
            return Ok(found.clone());
        }
    }
    bail!("未在 MetaCubeX/mihomo 最新 Release 中找到匹配当前平台的内核包")
}

fn extract_mihomo_archive(archive: &Path, extract_dir: &Path, asset_name: &str) -> Result<PathBuf> {
    if asset_name.ends_with(".zip") {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            // 优先用 Windows 自带 tar.exe（快且无 PowerShell 冷启动），失败再退回 Expand-Archive
            let ok_tar = std::process::Command::new("tar")
                .creation_flags(CREATE_NO_WINDOW)
                .arg("-xf")
                .arg(archive)
                .arg("-C")
                .arg(extract_dir)
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if !ok_tar {
                let ps_script = format!(
                    "Expand-Archive -LiteralPath '{}' -DestinationPath '{}' -Force",
                    archive.display().to_string().replace('\'', "''"),
                    extract_dir.display().to_string().replace('\'', "''"),
                );
                let status = std::process::Command::new("powershell")
                    .creation_flags(CREATE_NO_WINDOW)
                    .args(["-NoProfile", "-Command", &ps_script])
                    .status()
                    .context("调用 Expand-Archive 解压 Mihomo 压缩包失败")?;
                if !status.success() {
                    bail!("解压 Mihomo ZIP 失败 (exit={status})");
                }
            }
        }
        #[cfg(not(windows))]
        {
            let status = std::process::Command::new("unzip")
                .arg("-o")
                .arg(archive)
                .arg("-d")
                .arg(extract_dir)
                .status()
                .context("调用 unzip 解压 Mihomo 压缩包失败")?;
            if !status.success() {
                bail!("unzip 解压失败 (exit={status})");
            }
        }
        for entry in std::fs::read_dir(extract_dir)? {
            let p = entry?.path();
            if p.is_file() {
                let fname = p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                if fname.starts_with("mihomo") && (fname.ends_with(".exe") || !fname.contains('.')) {
                    return Ok(p);
                }
            }
        }
        bail!("压缩包内未找到 mihomo 可执行文件")
    } else if asset_name.ends_with(".gz") {
        let out_bin = extract_dir.join(mihomo_binary_name());
        let output = std::process::Command::new("gzip")
            .arg("-dc")
            .arg(archive)
            .output()
            .context("调用 gzip 解压 Mihomo 内核失败")?;
        if !output.status.success() || output.stdout.is_empty() {
            bail!("gzip 解压 Mihomo 失败");
        }
        std::fs::write(&out_bin, &output.stdout)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&out_bin, std::fs::Permissions::from_mode(0o755));
        }
        Ok(out_bin)
    } else {
        bail!("不支持的内核归档格式: {asset_name}")
    }
}

/// 拉取远程订阅链接（自动携带 `User-Agent: clash.meta` 并解析流量/到期信息）。
/// 若配置了前置跳板且经跳板失败，会自动回退本机直连重拉一次（兼容国内直连机场订阅）。
pub async fn fetch_subscription_remote(
    url: &str,
    default_local_hop: &str,
) -> Result<(Vec<Value>, crate::core::mihomo_uri::SubscriptionUserInfo, Option<String>)> {
    let trimmed = url.trim();
    if !trimmed.starts_with("http://") && !trimmed.starts_with("https://") {
        bail!("订阅链接必须以 http:// 或 https:// 开头");
    }

    let primary_target = ProxyTarget::from_hop_setting(default_local_hop);
    let resp = match fetch_sub_once(trimmed, &primary_target).await {
        Ok(r) => r,
        Err(first_err) if !matches!(primary_target, ProxyTarget::Direct) => {
            fetch_sub_once(trimmed, &ProxyTarget::Direct)
                .await
                .map_err(|direct_err| {
                    anyhow!("拉取订阅失败（前置: {first_err}；直连回退: {direct_err}）")
                })?
        }
        Err(e) => return Err(e),
    };

    let userinfo = resp
        .headers()
        .get("subscription-userinfo")
        .and_then(|v| v.to_str().ok())
        .map(parse_subscription_userinfo)
        .unwrap_or_default();
    let suggested_name = resp
        .headers()
        .get(reqwest::header::CONTENT_DISPOSITION)
        .and_then(|v| v.to_str().ok())
        .and_then(parse_filename_from_content_disposition);

    let body = resp.text().await.context("读取订阅响应正文失败")?;
    let proxies = parse_subscription_content(&body)?;
    Ok((proxies, userinfo, suggested_name))
}

async fn fetch_sub_once(url: &str, target: &ProxyTarget) -> Result<reqwest::Response> {
    let client = build_http_client_for_target(target, 25)?;
    let resp = client
        .get(url)
        .header(reqwest::header::USER_AGENT, "clash.meta/1.19 agy-route")
        .send()
        .await
        .with_context(|| format!("经 {} 拉取订阅失败", target.display_label()))?;
    if !resp.status().is_success() {
        bail!("订阅服务器返回 HTTP {}", resp.status());
    }
    Ok(resp)
}

fn parse_filename_from_content_disposition(hdr: &str) -> Option<String> {
    for part in hdr.split(';') {
        let seg = part.trim();
        if let Some(rest) = seg.strip_prefix("filename*=") {
            let val = rest
                .trim_matches('"')
                .split("''")
                .nth(1)
                .unwrap_or(rest.trim_matches('"'));
            let decoded = url::form_urlencoded::parse(format!("x={val}").as_bytes())
                .next()
                .map(|(_, v)| v.into_owned())
                .unwrap_or_else(|| val.to_string());
            let clean = decoded
                .trim_end_matches(".yaml")
                .trim_end_matches(".yml")
                .trim_end_matches(".txt")
                .trim();
            if !clean.is_empty() {
                return Some(clean.to_string());
            }
        } else if let Some(rest) = seg.strip_prefix("filename=") {
            let clean = rest
                .trim_matches('"')
                .trim_end_matches(".yaml")
                .trim_end_matches(".yml")
                .trim_end_matches(".txt")
                .trim();
            if !clean.is_empty() {
                return Some(clean.to_string());
            }
        }
    }
    None
}

/// 生成供内嵌 Mihomo 进程执行的隔离 `runtime.yaml` 配置与统计摘要。
/// - `hop_target`: 若为 `Some((sub_id, node_name))`，则在 `127.0.0.1:11899` 挂载 `mixed`（HTTP+SOCKS5）内置前置监听口；
/// - `include_egress_nodes`: 是否为已启用账号出口生成 `:119XX` SOCKS5 listener（关闭代理出口总开关时为 `false`，但仍可保留 `:11899` 内置前置）。
/// 返回 `(yaml_text, total_proxies, active_listeners, hop_active)`。
pub fn build_runtime_yaml(
    control_port: u16,
    secret: &str,
    subscriptions: &[MihomoSubscription],
    db_proxies: &[ProxyNode],
    hop_target: Option<(&str, &str)>,
    include_egress_nodes: bool,
) -> Result<(String, usize, usize, bool)> {
    // 1. 收集所有订阅节点，构造 runtime_name 映射表
    struct StagedProxy {
        sub_id: String,
        raw_name: String,
        runtime_name: String,
        obj: Map<String, Value>,
        desired_dialer_runtime: Option<String>,
    }

    let mut staged: Vec<StagedProxy> = Vec::new();
    let mut sub_raw_to_runtime: HashMap<(String, String), String> = HashMap::new();
    let mut all_runtime_names: HashSet<String> = HashSet::new();

    for sub in subscriptions {
        let items: Vec<Value> = serde_json::from_str(&sub.raw_proxies_json).unwrap_or_default();
        for item in items {
            let Some(obj) = item.as_object() else {
                continue;
            };
            let Some(raw_name) = obj.get("name").and_then(Value::as_str) else {
                continue;
            };
            let rname = runtime_proxy_name(&sub.id, raw_name);
            if !all_runtime_names.insert(rname.clone()) {
                continue;
            }
            sub_raw_to_runtime.insert((sub.id.clone(), raw_name.to_string()), rname.clone());
            staged.push(StagedProxy {
                sub_id: sub.id.clone(),
                raw_name: raw_name.to_string(),
                runtime_name: rname,
                obj: obj.clone(),
                desired_dialer_runtime: None,
            });
        }
    }

    // 2. 解析并校验每个节点的 dialer-proxy（手动覆盖 > 订阅自带有效节点 > 剥离无效 group 引用）
    let sub_map: HashMap<&str, &MihomoSubscription> =
        subscriptions.iter().map(|s| (s.id.as_str(), s)).collect();
    let mut dialer_edges: HashMap<String, String> = HashMap::new();

    for item in &mut staged {
        let sub = sub_map.get(item.sub_id.as_str()).copied();
        let override_val = sub.and_then(|s| s.dialer_overrides.get(&item.raw_name));
        let source_val = item
            .obj
            .get("dialer-proxy")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let resolved: Option<String> = match override_val.map(String::as_str) {
            Some(v) if v == MIHOMO_DIALER_DIRECT_SENTINEL => None,
            Some(v) if !v.trim().is_empty() => {
                // 允许传原始同订阅名，也允许直接传跨订阅 runtime_name
                if all_runtime_names.contains(v) && v != item.runtime_name {
                    Some(v.to_string())
                } else {
                    sub_raw_to_runtime
                        .get(&(item.sub_id.clone(), v.to_string()))
                        .filter(|r| *r != &item.runtime_name)
                        .cloned()
                }
            }
            _ => source_val.and_then(|sv| {
                sub_raw_to_runtime
                    .get(&(item.sub_id.clone(), sv.to_string()))
                    .filter(|r| *r != &item.runtime_name)
                    .cloned()
            }),
        };

        if let Some(target_rname) = resolved {
            dialer_edges.insert(item.runtime_name.clone(), target_rname.clone());
            item.desired_dialer_runtime = Some(target_rname);
        }
    }

    // 3. 环路保护：若存在 A -> B -> A 链式闭环，自动剥离构成环路的 dialer-proxy，绝不导致 Mihomo 拒启
    for item in &mut staged {
        if let Some(ref next_node) = item.desired_dialer_runtime {
            if creates_dialer_cycle(&item.runtime_name, next_node, &dialer_edges) {
                dialer_edges.remove(&item.runtime_name);
                item.desired_dialer_runtime = None;
            }
        }
    }

    let mut proxies_yaml: Vec<Value> = Vec::with_capacity(staged.len());
    for mut item in staged {
        item.obj
            .insert("name".into(), Value::String(item.runtime_name));
        match item.desired_dialer_runtime {
            Some(dp) => {
                item.obj.insert("dialer-proxy".into(), Value::String(dp));
            }
            None => {
                item.obj.remove("dialer-proxy");
            }
        }
        proxies_yaml.push(Value::Object(item.obj));
    }

    // 4. 挂载「内置前置跳板」mixed listener (127.0.0.1:11899) 以及已启用 Mihomo 账号出口 SOCKS5 listeners (127.0.0.1:119XX)
    let mut listeners: Vec<Value> = Vec::new();
    let mut used_ports: HashSet<u16> = HashSet::new();
    let mut hop_active = false;

    if let Some((hop_sub_id, hop_node_name)) = hop_target {
        if let Some(rname) =
            sub_raw_to_runtime.get(&(hop_sub_id.to_string(), hop_node_name.to_string()))
        {
            used_ports.insert(MIHOMO_HOP_PORT);
            hop_active = true;
            listeners.push(json!({
                "name": format!("agy_hop_{MIHOMO_HOP_PORT}"),
                "type": "mixed",
                "listen": "127.0.0.1",
                "port": MIHOMO_HOP_PORT,
                "proxy": rname,
                "udp": true
            }));
        }
    }

    if include_egress_nodes {
        for p in db_proxies {
            if !p.enabled {
                continue;
            }
            let Some((sub_id, node_name)) = p.mihomo_ref() else {
                continue;
            };
            let Some(listen_port) = p.mihomo_listener_port() else {
                continue;
            };
            let Some(rname) = sub_raw_to_runtime.get(&(sub_id.to_string(), node_name.to_string()))
            else {
                continue;
            };
            if !used_ports.insert(listen_port) {
                continue;
            }
            listeners.push(json!({
                "name": format!("agy_in_{listen_port}"),
                "type": "socks",
                "listen": "127.0.0.1",
                "port": listen_port,
                "proxy": rname,
                "udp": true
            }));
        }
    }

    let total_proxies = proxies_yaml.len();
    let active_listeners = listeners.len();

    let cfg = json!({
        "mixed-port": 0,
        "port": 0,
        "socks-port": 0,
        "allow-lan": false,
        "bind-address": "127.0.0.1",
        "mode": "rule",
        "log-level": "warning",
        "ipv6": true,
        "unified-delay": true,
        "tcp-concurrent": true,
        "find-process-mode": "off",
        "geodata-mode": false,
        "external-controller": format!("127.0.0.1:{control_port}"),
        "secret": secret,
        "dns": {
            "enable": false
        },
        "proxies": proxies_yaml,
        "listeners": listeners,
        "rules": [
            "MATCH,DIRECT"
        ]
    });

    let yaml_text = serde_yaml_ng::to_string(&cfg).context("序列化 Mihomo 运行配置 YAML 失败")?;
    Ok((yaml_text, total_proxies, active_listeners, hop_active))
}

pub(crate) fn creates_dialer_cycle(
    start: &str,
    first_hop: &str,
    edges: &HashMap<String, String>,
) -> bool {
    let mut cur = first_hop;
    let mut visited = HashSet::new();
    visited.insert(start);
    for _ in 0..32 {
        if cur == start {
            return true;
        }
        if !visited.insert(cur) {
            return true;
        }
        match edges.get(cur) {
            Some(next) => cur = next.as_str(),
            None => return false,
        }
    }
    true
}

fn pick_free_control_port() -> u16 {
    // 1. 优先常规控制口段及避让段（Windows Hyper-V / WinNAT 可能动态将 19802-20601 等划入 excludedportrange）
    for base in [MIHOMO_CONTROL_PORT, 29920u16, 39920u16] {
        for offset in 0..40u16 {
            let port = base.saturating_add(offset);
            if StdTcpListener::bind(("127.0.0.1", port)).is_ok() {
                return port;
            }
        }
    }
    // 2. 终极兜底：直接向操作系统申请一个必然不在保留区间且未被占用的随机空闲端口
    if let Ok(listener) = StdTcpListener::bind(("127.0.0.1", 0)) {
        if let Ok(addr) = listener.local_addr() {
            if addr.port() > 0 {
                return addr.port();
            }
        }
    }
    0
}

fn random_hex_secret() -> String {
    let mut buf = [0u8; 24];
    rand::thread_rng().fill_bytes(&mut buf);
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

fn build_local_api_client(timeout_secs: u64) -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(timeout_secs))
        .build()
        .context("构造内嵌内核本地控制面 HTTP 客户端失败")
}

/// 清洗 Mihomo 日志中的潜在密码/UUID/secret，避免落入 UI 内存日志。
fn redact_mihomo_log_line(line: &str, secret: &str) -> String {
    let mut out = line.trim().to_string();
    if !secret.is_empty() && out.contains(secret) {
        out = out.replace(secret, "***");
    }
    if out.len() > 240 {
        let prefix: String = out.chars().take(236).collect();
        out = format!("{prefix}...");
    }
    out
}

#[cfg(windows)]
struct WinJobGuard {
    handle: isize,
}

#[cfg(windows)]
impl WinJobGuard {
    fn create_and_assign(pid: u32) -> Option<Self> {
        use std::ffi::c_void;
        use std::mem::{size_of, zeroed};

        const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: u32 = 9;
        const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;
        const PROCESS_SET_QUOTA: u32 = 0x0100;
        const PROCESS_TERMINATE: u32 = 0x0001;

        #[repr(C)]
        struct IoCounters {
            read_operation_count: u64,
            write_operation_count: u64,
            other_operation_count: u64,
            read_transfer_count: u64,
            write_transfer_count: u64,
            other_transfer_count: u64,
        }

        #[repr(C)]
        struct JobObjectBasicLimitInformation {
            per_process_user_time_limit: i64,
            per_job_user_time_limit: i64,
            limit_flags: u32,
            minimum_working_set_size: usize,
            maximum_working_set_size: usize,
            active_process_limit: u32,
            affinity: usize,
            priority_class: u32,
            scheduling_class: u32,
        }

        #[repr(C)]
        struct JobObjectExtendedLimitInformation {
            basic_limit_information: JobObjectBasicLimitInformation,
            io_info: IoCounters,
            process_memory_limit: usize,
            job_memory_limit: usize,
            peak_process_memory_used: usize,
            peak_job_memory_used: usize,
        }

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn CreateJobObjectW(lp_job_attributes: *const c_void, lp_name: *const u16) -> isize;
            fn SetInformationJobObject(
                h_job: isize,
                job_object_information_class: u32,
                lp_job_object_information: *const c_void,
                cb_job_object_information_length: u32,
            ) -> i32;
            fn OpenProcess(
                dw_desired_access: u32,
                b_inherit_handle: i32,
                dw_process_id: u32,
            ) -> isize;
            fn AssignProcessToJobObject(h_job: isize, h_process: isize) -> i32;
            fn CloseHandle(h_object: isize) -> i32;
        }

        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job == 0 {
                return None;
            }
            let mut info: JobObjectExtendedLimitInformation = zeroed();
            info.basic_limit_information.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let set_ok = SetInformationJobObject(
                job,
                JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
                (&info as *const JobObjectExtendedLimitInformation) as *const c_void,
                size_of::<JobObjectExtendedLimitInformation>() as u32,
            );
            if set_ok == 0 {
                CloseHandle(job);
                return None;
            }
            let proc_h = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid);
            if proc_h == 0 {
                CloseHandle(job);
                return None;
            }
            let assign_ok = AssignProcessToJobObject(job, proc_h);
            CloseHandle(proc_h);
            if assign_ok == 0 {
                CloseHandle(job);
                return None;
            }
            Some(Self { handle: job })
        }
    }
}

#[cfg(windows)]
impl Drop for WinJobGuard {
    fn drop(&mut self) {
        if self.handle != 0 {
            #[link(name = "kernel32")]
            unsafe extern "system" {
                fn CloseHandle(h_object: isize) -> i32;
            }
            unsafe {
                CloseHandle(self.handle);
            }
            self.handle = 0;
        }
    }
}

struct MihomoInner {
    child: Option<Child>,
    pid: Option<u32>,
    running_engine: String,
    control_port: Option<u16>,
    secret: String,
    last_yaml: String,
    total_proxies_loaded: usize,
    skipped_nodes_count: usize,
    active_listeners: usize,
    hop_active: bool,
    /// 全局前置测活故障转移覆盖（Some((sub_id, node_name)) 表示当前已暂切到该备用已加出口节点，不修改用户手动主配置）
    hop_failover_override: Option<(String, String)>,
    hop_alive: Option<bool>,
    hop_last_check_at: Option<i64>,
    hop_failover_reason: Option<String>,
    downloading: bool,
    last_error: Option<String>,
    delays: HashMap<String, u64>,
    delays_loaded_from_disk: bool,
    logs: Arc<Mutex<VecDeque<String>>>,
    cached_kernel_version: Option<(PathBuf, Option<String>)>,
    cached_singbox_version: Option<(PathBuf, Option<String>)>,
    #[cfg(windows)]
    job: Option<WinJobGuard>,
}

impl Default for MihomoInner {
    fn default() -> Self {
        Self {
            child: None,
            pid: None,
            running_engine: String::new(),
            control_port: None,
            secret: String::new(),
            last_yaml: String::new(),
            total_proxies_loaded: 0,
            skipped_nodes_count: 0,
            active_listeners: 0,
            hop_active: false,
            hop_failover_override: None,
            hop_alive: None,
            hop_last_check_at: None,
            hop_failover_reason: None,
            downloading: false,
            last_error: None,
            delays: HashMap::new(),
            delays_loaded_from_disk: false,
            logs: Arc::new(Mutex::new(VecDeque::with_capacity(MAX_MIHOMO_LOGS))),
            cached_kernel_version: None,
            cached_singbox_version: None,
            #[cfg(windows)]
            job: None,
        }
    }
}

fn delays_cache_path(data_dir: &Path) -> PathBuf {
    data_dir.join("mihomo-delays.json")
}

pub fn load_persisted_delays(data_dir: &Path) -> HashMap<String, u64> {
    let path = delays_cache_path(data_dir);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return HashMap::new();
    };
    serde_json::from_str::<HashMap<String, u64>>(&raw)
        .unwrap_or_default()
        .into_iter()
        .filter(|(_, ms)| *ms > 0)
        .collect()
}

pub fn save_persisted_delays(data_dir: &Path, delays: &HashMap<String, u64>) {
    let path = delays_cache_path(data_dir);
    if let Ok(bytes) = serde_json::to_vec_pretty(delays) {
        let _ = crate::core::keyring_win::atomic_write(&path, &bytes);
    }
}

/// 收集所有「已加为账号出口且启用」且在当前订阅中真实存在的节点 `(sub_id, node_name)`（去重、保持稳定顺序）。
pub fn collect_enabled_mihomo_egress_targets(
    subs: &[MihomoSubscription],
    db_proxies: &[ProxyNode],
) -> Vec<(String, String)> {
    let mut valid_set: HashSet<(String, String)> = HashSet::new();
    for sub in subs {
        let nodes: Vec<Value> = serde_json::from_str(&sub.raw_proxies_json).unwrap_or_default();
        for n in nodes
            .iter()
            .filter_map(|v| v.get("name").and_then(Value::as_str))
        {
            valid_set.insert((sub.id.clone(), n.to_string()));
        }
    }
    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut out = Vec::new();
    for p in db_proxies {
        if !p.enabled {
            continue;
        }
        let Some((sid, nname)) = p.mihomo_ref() else {
            continue;
        };
        let key = (sid.to_string(), nname.to_string());
        if valid_set.contains(&key) && seen.insert(key.clone()) {
            out.push(key);
        }
    }
    out
}

/// 从实测延迟结果中挑出延迟最低且存活的最佳备用节点（排除当前节点与主节点）。
pub fn pick_lowest_alive_backup(
    candidates: &[(String, String)],
    results: &HashMap<(String, String), Option<u64>>,
    exclude: &[&(String, String)],
) -> Option<((String, String), u64)> {
    candidates
        .iter()
        .filter(|c| !exclude.iter().any(|ex| *ex == *c))
        .filter_map(|c| {
            let ms = results.get(c).copied().flatten().filter(|&d| d > 0)?;
            Some((c.clone(), ms))
        })
        .min_by_key(|(_, ms)| *ms)
}

/// 线程安全、支持热重载与懒启动的受管 Mihomo 子进程管理器。
#[derive(Clone, Default)]
pub struct MihomoSupervisor {
    inner: Arc<Mutex<MihomoInner>>,
}

impl MihomoSupervisor {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn set_downloading(&self, downloading: bool) {
        let mut g = self.inner.lock().await;
        g.downloading = downloading;
    }

    pub async fn set_last_error(&self, err: Option<String>) {
        let mut g = self.inner.lock().await;
        g.last_error = err;
    }

    pub async fn clear_version_cache(&self) {
        let mut g = self.inner.lock().await;
        g.cached_kernel_version = None;
        g.cached_singbox_version = None;
    }

    pub async fn hop_failover_override(&self) -> Option<(String, String)> {
        let g = self.inner.lock().await;
        g.hop_failover_override.clone()
    }

    pub async fn set_hop_failover_override(
        &self,
        target: Option<(String, String)>,
        reason: Option<String>,
    ) {
        let mut g = self.inner.lock().await;
        g.hop_failover_override = target;
        g.hop_failover_reason = reason;
    }

    pub async fn clear_hop_failover(&self) {
        let mut g = self.inner.lock().await;
        g.hop_failover_override = None;
        g.hop_failover_reason = None;
        g.hop_alive = None;
    }

    pub async fn record_hop_health_check(&self, alive: bool, reason: Option<String>) {
        let mut g = self.inner.lock().await;
        g.hop_alive = Some(alive);
        g.hop_last_check_at = Some(chrono::Utc::now().timestamp());
        if reason.is_some() || (alive && g.hop_failover_override.is_none()) {
            g.hop_failover_reason = reason;
        }
    }

    pub async fn ensure_delays_loaded(&self, data_dir: &Path) {
        let need_load = {
            let g = self.inner.lock().await;
            !g.delays_loaded_from_disk
        };
        if !need_load {
            return;
        }
        let disk = load_persisted_delays(data_dir);
        let mut g = self.inner.lock().await;
        if !g.delays_loaded_from_disk {
            for (k, v) in disk {
                g.delays.entry(k).or_insert(v);
            }
            g.delays_loaded_from_disk = true;
        }
    }

    /// 停止运行中的受管 Mihomo 子进程并释放监听端口。
    pub async fn stop(&self) {
        let mut g = self.inner.lock().await;
        Self::kill_child_locked(&mut g).await;
    }

    async fn kill_child_locked(g: &mut MihomoInner) {
        if let Some(mut child) = g.child.take() {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
        #[cfg(windows)]
        {
            g.job = None;
        }
        g.pid = None;
        g.running_engine.clear();
        g.control_port = None;
        g.last_yaml.clear();
        g.active_listeners = 0;
        g.total_proxies_loaded = 0;
        g.skipped_nodes_count = 0;
        g.hop_active = false;
    }

    fn is_child_alive_locked(g: &mut MihomoInner) -> bool {
        if let Some(ref mut child) = g.child {
            match child.try_wait() {
                Ok(None) => true,
                _ => {
                    g.child = None;
                    g.pid = None;
                    g.control_port = None;
                    #[cfg(windows)]
                    {
                        g.job = None;
                    }
                    false
                }
            }
        } else {
            false
        }
    }

    /// 根据数据库中的订阅、内置前置设置与已启用 Mihomo 节点同步内核状态：
    /// - 当未启用「内置前置」且（代理出口关闭 或 无已启用的 Mihomo 账号出口）且 `force_run == false` 时自动停机（零开销）；
    /// - 当开启「内置前置」时，即使关闭了账号代理出口，仍保持内核仅开放 `:11899` 前置分流口（不暴露 `:119XX` 账号口），彻底替代本机 Clash；
    /// - 否则自动生成 `runtime.yaml` 并热重载（或首次启动并等待控制面就绪）。
    pub async fn sync_with_store(
        &self,
        store: &Store,
        settings: &AppSettings,
        force_run: bool,
    ) -> Result<()> {
        let subs = store.list_mihomo_subscriptions().unwrap_or_default();
        let proxies = store.list_proxies().unwrap_or_default();
        let has_enabled_mihomo_proxy =
            settings.proxy_egress_enabled && proxies.iter().any(|p| p.enabled && p.is_mihomo());
        let want_hop = settings.is_using_mihomo_hop() && settings.has_mihomo_hop();
        let primary_hop_pair: Option<(String, String)> = if want_hop {
            Some((
                settings.mihomo_hop_sub_id.trim().to_string(),
                settings.mihomo_hop_node_name.trim().to_string(),
            ))
        } else {
            None
        };
        let effective_hop_pair: Option<(String, String)> = if let Some(primary) = primary_hop_pair {
            let ov = {
                let g = self.inner.lock().await;
                g.hop_failover_override.clone()
            };
            if let Some((ov_sid, ov_name)) = ov {
                let ov_exists = subs.iter().any(|sub| {
                    sub.id == ov_sid
                        && serde_json::from_str::<Vec<Value>>(&sub.raw_proxies_json)
                            .unwrap_or_default()
                            .iter()
                            .any(|v| v.get("name").and_then(Value::as_str) == Some(ov_name.as_str()))
                });
                if ov_exists && (ov_sid != primary.0 || ov_name != primary.1) {
                    Some((ov_sid, ov_name))
                } else {
                    let mut g = self.inner.lock().await;
                    g.hop_failover_override = None;
                    if !ov_exists {
                        g.hop_failover_reason = None;
                    }
                    Some(primary)
                }
            } else {
                Some(primary)
            }
        } else {
            let mut g = self.inner.lock().await;
            g.hop_failover_override = None;
            g.hop_failover_reason = None;
            g.hop_alive = None;
            None
        };
        let hop_target: Option<(&str, &str)> = effective_hop_pair
            .as_ref()
            .map(|(sid, name)| (sid.as_str(), name.as_str()));

        let use_singbox = settings.is_singbox_engine();
        let target_engine = if use_singbox { "singbox" } else { "mihomo" };

        if !force_run && !has_enabled_mihomo_proxy && !want_hop {
            self.stop().await;
            return Ok(());
        }

        // 若目标内核与当前运行中内核不一致，先干净停掉旧内核进程
        {
            let mut g = self.inner.lock().await;
            let alive_now = Self::is_child_alive_locked(&mut g);
            if alive_now && g.running_engine != target_engine {
                Self::kill_child_locked(&mut g).await;
            }
        }

        let kernel_exe = if use_singbox {
            match crate::core::singbox::detect_singbox_executable(store.data_dir(), settings) {
                Some(p) => p,
                None => {
                    let msg = "未找到内嵌 sing-box 内核，请先在「网络 → 订阅内核」一键下载或指定 sing-box.exe 路径".to_string();
                    let mut g = self.inner.lock().await;
                    g.last_error = Some(msg.clone());
                    bail!("{msg}");
                }
            }
        } else {
            match detect_mihomo_executable(store.data_dir(), settings) {
                Some(p) => p,
                None => {
                    let msg = "未找到内嵌 Mihomo 内核，请先在「网络 → 订阅内核」一键下载或指定内核路径".to_string();
                    let mut g = self.inner.lock().await;
                    g.last_error = Some(msg.clone());
                    bail!("{msg}");
                }
            }
        };

        let work_dir = if use_singbox {
            crate::core::singbox::singbox_data_dir(store.data_dir())
        } else {
            mihomo_data_dir(store.data_dir())
        };
        std::fs::create_dir_all(&work_dir)
            .with_context(|| format!("创建内核运行目录失败: {}", work_dir.display()))?;
        let runtime_cfg_path = if use_singbox {
            work_dir.join("runtime.json")
        } else {
            work_dir.join("runtime.yaml")
        };

        // 判断是否已在运行且可以跳过或热重载
        let (alive, cur_port, cur_secret, prev_cfg) = {
            let mut g = self.inner.lock().await;
            let alive = Self::is_child_alive_locked(&mut g) && g.running_engine == target_engine;
            (alive, g.control_port, g.secret.clone(), g.last_yaml.clone())
        };

        let kernel_name = settings.active_kernel_display_name();
        let (ctrl_port, secret) = if alive && cur_port.is_some() && !cur_secret.is_empty() {
            (cur_port.unwrap(), cur_secret)
        } else {
            let port = pick_free_control_port();
            if port == 0 {
                bail!("无法为内嵌 {kernel_name} 分配空闲本地控制端口（常规区间与系统随机端口均不可用）");
            }
            (port, random_hex_secret())
        };

        let (cfg_text, total_proxies, skipped_proxies, active_listeners, hop_active) =
            if use_singbox {
                let built = crate::core::singbox::build_singbox_runtime_json(
                    ctrl_port,
                    &secret,
                    &subs,
                    &proxies,
                    hop_target,
                    settings.proxy_egress_enabled,
                )?;
                (
                    built.json_text,
                    built.total_proxies,
                    built.skipped_proxies,
                    built.active_listeners,
                    built.hop_active,
                )
            } else {
                let (yaml, total, active_l, hop_a) = build_runtime_yaml(
                    ctrl_port,
                    &secret,
                    &subs,
                    &proxies,
                    hop_target,
                    settings.proxy_egress_enabled,
                )?;
                (yaml, total, 0usize, active_l, hop_a)
            };

        if alive && cfg_text == prev_cfg {
            return Ok(());
        }

        crate::core::keyring_win::atomic_write(&runtime_cfg_path, cfg_text.as_bytes())
            .with_context(|| format!("写入内核运行配置失败: {}", runtime_cfg_path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(
                &runtime_cfg_path,
                std::fs::Permissions::from_mode(0o600),
            );
        }

        // Mihomo 支持 REST API 热重载；sing-box 变更配置时干净重启（~100ms，零状态残留）
        if alive && !use_singbox {
            if let Ok(()) = reload_mihomo_via_api(ctrl_port, &secret, &runtime_cfg_path).await {
                if hop_active {
                    let _ = wait_local_port_ready(MIHOMO_HOP_PORT, 1500).await;
                }
                let mut g = self.inner.lock().await;
                g.last_yaml = cfg_text;
                g.total_proxies_loaded = total_proxies;
                g.skipped_nodes_count = skipped_proxies;
                g.active_listeners = active_listeners;
                g.hop_active = hop_active;
                g.last_error = None;
                return Ok(());
            }
            self.stop().await;
        } else if alive {
            self.stop().await;
        }

        // 冷启动受管子进程（Mihomo 或 sing-box）
        let logs_arc = {
            let g = self.inner.lock().await;
            g.logs.clone()
        };
        let mut cmd = Command::new(&kernel_exe);
        if use_singbox {
            cmd.arg("run").arg("-c").arg(&runtime_cfg_path);
        } else {
            cmd.arg("-d").arg(&work_dir).arg("-f").arg(&runtime_cfg_path);
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd.spawn().with_context(|| {
            format!(
                "启动内嵌 {} 内核失败: {}",
                settings.active_kernel_display_name(),
                kernel_exe.display()
            )
        })?;
        let pid = child.id();

        if let Some(stdout) = child.stdout.take() {
            let logs = logs_arc.clone();
            let sec = secret.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(stdout).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    let clean = redact_mihomo_log_line(&line, &sec);
                    if !clean.is_empty() {
                        let mut q = logs.lock().await;
                        q.push_back(clean);
                        while q.len() > MAX_MIHOMO_LOGS {
                            q.pop_front();
                        }
                    }
                }
            });
        }
        if let Some(stderr) = child.stderr.take() {
            let logs = logs_arc.clone();
            let sec = secret.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    let clean = redact_mihomo_log_line(&line, &sec);
                    if !clean.is_empty() {
                        let mut q = logs.lock().await;
                        q.push_back(clean);
                        while q.len() > MAX_MIHOMO_LOGS {
                            q.pop_front();
                        }
                    }
                }
            });
        }

        #[cfg(windows)]
        let job = pid.and_then(WinJobGuard::create_and_assign);

        {
            let mut g = self.inner.lock().await;
            g.child = Some(child);
            g.pid = pid;
            g.running_engine = target_engine.to_string();
            g.control_port = Some(ctrl_port);
            g.secret = secret.clone();
            g.last_yaml = cfg_text;
            g.total_proxies_loaded = total_proxies;
            g.skipped_nodes_count = skipped_proxies;
            g.active_listeners = active_listeners;
            g.hop_active = hop_active;
            g.last_error = None;
            #[cfg(windows)]
            {
                g.job = job;
            }
        }

        // 轮询等待内嵌内核控制面 `/version` 与内置前置口（若启用）就绪
        if let Err(e) = wait_mihomo_ready(ctrl_port, &secret, kernel_name).await {
            let recent_err = {
                let logs = logs_arc.lock().await;
                logs.back().cloned()
            };
            self.stop().await;
            let detail = match recent_err {
                Some(line) => format!("{e}（内核输出: {line}）"),
                None => e.to_string(),
            };
            self.set_last_error(Some(detail.clone())).await;
            bail!("{detail}");
        }
        if hop_active {
            let _ = wait_local_port_ready(MIHOMO_HOP_PORT, 1500).await;
        }

        Ok(())
    }

    /// 对指定订阅的所有节点经 Mihomo REST API 并发测速，结果缓存于内存快照。
    pub async fn test_subscription_delays(
        &self,
        store: &Store,
        settings: &AppSettings,
        sub_id: &str,
    ) -> Result<(usize, usize)> {
        let Some(sub) = store.get_mihomo_subscription(sub_id)? else {
            bail!("未找到指定订阅");
        };
        let nodes: Vec<Value> = serde_json::from_str(&sub.raw_proxies_json).unwrap_or_default();
        let targets: Vec<(String, String)> = nodes
            .iter()
            .filter_map(|v| v.get("name").and_then(Value::as_str))
            .map(|n| (sub.id.clone(), n.to_string()))
            .collect();
        self.test_nodes_delays(store, settings, targets).await
    }

    /// 对指定 `(sub_id, node_name)` 列表经内嵌双核 REST API 并发测活/测速，返回每节点结果并同步更新内存与持久化延迟缓存。
    pub async fn probe_nodes_delays_raw(
        &self,
        store: &Store,
        settings: &AppSettings,
        targets: Vec<(String, String)>,
        ensure_running: bool,
    ) -> Result<HashMap<(String, String), Option<u64>>> {
        self.ensure_delays_loaded(store.data_dir()).await;
        if ensure_running {
            self.sync_with_store(store, settings, true).await?;
        }

        let (ctrl_port, secret) = {
            let mut g = self.inner.lock().await;
            if !Self::is_child_alive_locked(&mut g) {
                bail!("内嵌 {} 内核未运行", settings.active_kernel_display_name());
            }
            let Some(p) = g.control_port else {
                bail!("内嵌 {} 内核未就绪", settings.active_kernel_display_name());
            };
            (p, g.secret.clone())
        };

        let pairs: Vec<((String, String), String)> = if targets.is_empty() {
            let subs = store.list_mihomo_subscriptions().unwrap_or_default();
            let mut out = Vec::new();
            for sub in subs {
                let nodes: Vec<Value> =
                    serde_json::from_str(&sub.raw_proxies_json).unwrap_or_default();
                for n in nodes
                    .iter()
                    .filter_map(|v| v.get("name").and_then(Value::as_str))
                {
                    let rname = runtime_proxy_name(&sub.id, n);
                    out.push(((sub.id.clone(), n.to_string()), rname));
                }
            }
            out
        } else {
            let mut seen = HashSet::new();
            let mut out = Vec::with_capacity(targets.len());
            for (sid, name) in targets {
                let rname = runtime_proxy_name(&sid, &name);
                if seen.insert(rname.clone()) {
                    out.push(((sid, name), rname));
                }
            }
            out
        };

        if pairs.is_empty() {
            return Ok(HashMap::new());
        }

        let client = build_local_api_client(8)?;
        let sem = Arc::new(Semaphore::new(12));
        let mut handles = Vec::with_capacity(pairs.len());

        for (key, rname) in pairs {
            let sem_c = sem.clone();
            let cli_c = client.clone();
            let sec_c = secret.clone();
            handles.push(tokio::spawn(async move {
                let _permit = sem_c.acquire().await.ok()?;
                let encoded = encode_path_segment(&rname);
                let url = format!(
                    "http://127.0.0.1:{ctrl_port}/proxies/{encoded}/delay?timeout=5000&url={}",
                    encode_path_segment(DELAY_TEST_URL)
                );
                let resp = cli_c
                    .get(&url)
                    .header(reqwest::header::AUTHORIZATION, format!("Bearer {sec_c}"))
                    .send()
                    .await
                    .ok()?;
                if !resp.status().is_success() {
                    return Some((key, rname, None));
                }
                let body: Value = resp.json().await.ok()?;
                let delay = body.get("delay").and_then(Value::as_u64).filter(|&d| d > 0);
                Some((key, rname, delay))
            }));
        }

        let mut results: HashMap<(String, String), Option<u64>> = HashMap::new();
        let mut updates: Vec<(String, Option<u64>)> = Vec::new();
        for h in handles {
            if let Ok(Some((key, rname, delay_opt))) = h.await {
                results.insert(key, delay_opt);
                updates.push((rname, delay_opt));
            }
        }

        let snapshot_delays = {
            let mut g = self.inner.lock().await;
            for (rname, delay_opt) in updates {
                match delay_opt {
                    Some(ms) => {
                        g.delays.insert(rname, ms);
                    }
                    None => {
                        g.delays.remove(&rname);
                    }
                }
            }
            g.delays.clone()
        };
        save_persisted_delays(store.data_dir(), &snapshot_delays);

        Ok(results)
    }

    /// 对指定 `(sub_id, node_name)` 列表并发测速（12 并发限流）；列表为空时自动测试全部订阅节点。
    pub async fn test_nodes_delays(
        &self,
        store: &Store,
        settings: &AppSettings,
        targets: Vec<(String, String)>,
    ) -> Result<(usize, usize)> {
        let results = self
            .probe_nodes_delays_raw(store, settings, targets, true)
            .await?;
        let total = results.len();
        let ok_cnt = results.values().filter(|v| v.is_some()).count();
        Ok((ok_cnt, total))
    }

    /// 采集脱敏后的双内核（Mihomo / sing-box）运行态与订阅/节点汇总快照（供 UI 与 CLI 展示）。
    pub async fn snapshot(&self, store: &Store, settings: &AppSettings) -> MihomoStatusSnapshot {
        let use_singbox = settings.is_singbox_engine();
        let active_engine = if use_singbox { "singbox" } else { "mihomo" }.to_string();
        let mihomo_path_buf = detect_mihomo_executable(store.data_dir(), settings);
        let singbox_path_buf =
            crate::core::singbox::detect_singbox_executable(store.data_dir(), settings);

        let (cached_m_ver, cached_s_ver) = {
            let g = self.inner.lock().await;
            let mv = match (&mihomo_path_buf, &g.cached_kernel_version) {
                (Some(p), Some((cp, ver))) if cp == p => Some(ver.clone()),
                _ => None,
            };
            let sv = match (&singbox_path_buf, &g.cached_singbox_version) {
                (Some(p), Some((cp, ver))) if cp == p => Some(ver.clone()),
                _ => None,
            };
            (mv, sv)
        };
        let mihomo_version = match (mihomo_path_buf.as_ref(), cached_m_ver) {
            (Some(_), Some(ver)) => ver,
            (Some(p), None) => {
                let p_clone = p.clone();
                let ver = tokio::task::spawn_blocking(move || read_mihomo_version(&p_clone))
                    .await
                    .ok()
                    .flatten();
                let mut g = self.inner.lock().await;
                g.cached_kernel_version = Some((p.clone(), ver.clone()));
                ver
            }
            (None, _) => None,
        };
        let singbox_version = match (singbox_path_buf.as_ref(), cached_s_ver) {
            (Some(_), Some(ver)) => ver,
            (Some(p), None) => {
                let p_clone = p.clone();
                let ver = tokio::task::spawn_blocking(move || {
                    crate::core::singbox::read_singbox_version(&p_clone)
                })
                .await
                .ok()
                .flatten();
                let mut g = self.inner.lock().await;
                g.cached_singbox_version = Some((p.clone(), ver.clone()));
                ver
            }
            (None, _) => None,
        };

        self.ensure_delays_loaded(store.data_dir()).await;

        let subs = store.list_mihomo_subscriptions().unwrap_or_default();
        let db_proxies = store.list_proxies().unwrap_or_default();

        let (
            running,
            pid,
            control_port,
            active_listeners,
            total_proxies_loaded,
            skipped_nodes_count,
            hop_active,
            hop_override,
            hop_alive,
            hop_last_check_at,
            hop_failover_reason,
            downloading,
            last_error,
            delays,
            logs,
        ) = {
            let mut g = self.inner.lock().await;
            let alive = Self::is_child_alive_locked(&mut g);
            let logs_vec = g.logs.lock().await.iter().cloned().collect::<Vec<_>>();
            (
                alive,
                g.pid,
                g.control_port,
                g.active_listeners,
                g.total_proxies_loaded,
                g.skipped_nodes_count,
                alive && g.hop_active,
                g.hop_failover_override.clone(),
                g.hop_alive,
                g.hop_last_check_at,
                g.hop_failover_reason.clone(),
                g.downloading,
                g.last_error.clone(),
                g.delays.clone(),
                logs_vec,
            )
        };

        let hop_primary_sub_id = if settings.has_mihomo_hop() {
            Some(settings.mihomo_hop_sub_id.trim().to_string())
        } else {
            None
        };
        let hop_primary_node_name = if settings.has_mihomo_hop() {
            Some(settings.mihomo_hop_node_name.trim().to_string())
        } else {
            None
        };

        let hop_failover_active = settings.is_using_mihomo_hop()
            && hop_primary_sub_id.is_some()
            && hop_override.as_ref().is_some_and(|(os, on)| {
                hop_primary_sub_id.as_deref() != Some(os.as_str())
                    || hop_primary_node_name.as_deref() != Some(on.as_str())
            });

        let (hop_sub_id_opt, hop_node_name_opt) = if hop_failover_active {
            match hop_override {
                Some((os, on)) => (Some(os), Some(on)),
                None => (hop_primary_sub_id.clone(), hop_primary_node_name.clone()),
            }
        } else {
            (hop_primary_sub_id.clone(), hop_primary_node_name.clone())
        };

        let hop_delay_ms = match (&hop_sub_id_opt, &hop_node_name_opt) {
            (Some(sid), Some(nn)) => delays.get(&runtime_proxy_name(sid, nn)).copied(),
            _ => None,
        };
        let hop_primary_delay_ms = match (&hop_primary_sub_id, &hop_primary_node_name) {
            (Some(sid), Some(nn)) => delays.get(&runtime_proxy_name(sid, nn)).copied(),
            _ => None,
        };

        let sub_summaries: Vec<MihomoSubscriptionSummary> = subs
            .iter()
            .map(|sub| {
                let hop_name_for_sub = hop_sub_id_opt
                    .as_deref()
                    .filter(|sid| *sid == sub.id)
                    .and(hop_node_name_opt.as_deref());
                let primary_name_for_sub = hop_primary_sub_id
                    .as_deref()
                    .filter(|sid| *sid == sub.id)
                    .and(hop_primary_node_name.as_deref());
                let nodes = build_node_summaries(
                    sub,
                    &db_proxies,
                    &delays,
                    hop_name_for_sub,
                    primary_name_for_sub,
                );
                let enabled_node_count = nodes.iter().filter(|n| n.enabled_proxy_id.is_some()).count();
                MihomoSubscriptionSummary {
                    id: sub.id.clone(),
                    name: sub.name.clone(),
                    masked_url: mask_subscription_url(&sub.url),
                    has_url: !sub.url.trim().is_empty(),
                    node_count: nodes.len(),
                    enabled_node_count,
                    upload_bytes: sub.upload_bytes,
                    download_bytes: sub.download_bytes,
                    total_bytes: sub.total_bytes,
                    expire_unix: sub.expire_unix,
                    updated_at: sub.updated_at,
                    last_error: sub.last_error.clone(),
                    nodes,
                }
            })
            .collect();

        let (active_available, active_path, active_version) = if use_singbox {
            (
                singbox_path_buf.is_some(),
                singbox_path_buf.as_ref().map(|p| p.display().to_string()),
                singbox_version.clone(),
            )
        } else {
            (
                mihomo_path_buf.is_some(),
                mihomo_path_buf.as_ref().map(|p| p.display().to_string()),
                mihomo_version,
            )
        };

        MihomoStatusSnapshot {
            active_engine,
            kernel_available: active_available,
            kernel_path: active_path,
            kernel_version: active_version,
            singbox_available: singbox_path_buf.is_some(),
            singbox_path: singbox_path_buf.map(|p| p.display().to_string()),
            singbox_version,
            skipped_nodes_count,
            running,
            pid,
            control_port,
            active_listeners,
            total_proxies_loaded,
            hop_active,
            hop_port: if hop_active { Some(MIHOMO_HOP_PORT) } else { None },
            hop_sub_id: hop_sub_id_opt,
            hop_node_name: hop_node_name_opt,
            hop_primary_sub_id,
            hop_primary_node_name,
            hop_failover_active,
            hop_delay_ms,
            hop_primary_delay_ms,
            hop_alive,
            hop_last_check_at,
            hop_failover_reason,
            downloading,
            last_error,
            recent_logs: logs,
            subscriptions: sub_summaries,
        }
    }
}

pub(crate) async fn wait_local_port_ready(port: u16, timeout_ms: u64) -> bool {
    let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
    while tokio::time::Instant::now() < deadline {
        if tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_ok()
        {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    false
}

async fn reload_mihomo_via_api(port: u16, secret: &str, yaml_path: &Path) -> Result<()> {
    let client = build_local_api_client(6)?;
    let url = format!("http://127.0.0.1:{port}/configs?force=true");
    let resp = client
        .put(&url)
        .header(reqwest::header::AUTHORIZATION, format!("Bearer {secret}"))
        .json(&json!({ "path": yaml_path.display().to_string() }))
        .send()
        .await
        .context("调用 Mihomo 热重载 API 失败")?;
    if !resp.status().is_success() {
        let code = resp.status();
        let body = resp.text().await.unwrap_or_default();
        bail!("Mihomo 热重载返回 HTTP {code}: {body}");
    }
    Ok(())
}

async fn wait_mihomo_ready(port: u16, secret: &str, kernel_name: &str) -> Result<()> {
    let client = build_local_api_client(2)?;
    let url = format!("http://127.0.0.1:{port}/version");
    for _ in 0..25 {
        if let Ok(resp) = client
            .get(&url)
            .header(reqwest::header::AUTHORIZATION, format!("Bearer {secret}"))
            .send()
            .await
        {
            if resp.status().is_success() {
                return Ok(());
            }
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    bail!("内嵌 {kernel_name} 内核启动超时（控制端口 127.0.0.1:{port} 未响应）")
}

fn encode_path_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() * 2);
    for b in raw.as_bytes() {
        let keep = b.is_ascii_alphanumeric() || matches!(*b, b'-' | b'_' | b'.' | b'~');
        if keep {
            out.push(*b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

/// 将指定订阅中的某个节点一键启用为标准 `ProxyNode`（分配 `:109XX` + `:119XX`），幂等保留历史 ID 与账号绑定。
pub fn enable_subscription_node_as_proxy(
    store: &Store,
    sub_id: &str,
    node_name: &str,
) -> Result<ProxyNode> {
    let Some(sub) = store.get_mihomo_subscription(sub_id)? else {
        bail!("未找到指定订阅");
    };
    let raw_list: Vec<Value> = serde_json::from_str(&sub.raw_proxies_json).unwrap_or_default();
    let exists = raw_list
        .iter()
        .any(|v| v.get("name").and_then(Value::as_str) == Some(node_name));
    if !exists {
        bail!("订阅「{}」中不存在节点「{node_name}」", sub.name);
    }

    let source = ProxyNode::make_mihomo_source(sub_id, node_name);
    let existing = store.list_proxies()?;
    if let Some(mut old) = existing.into_iter().find(|p| p.source == source) {
        old.enabled = true;
        if old.mihomo_listener_port().is_none() {
            let lp = store.allocate_free_mihomo_listener_port()?;
            old.upstream_url = format!("socks5://127.0.0.1:{lp}");
        }
        old.local_hop = None;
        old.bridge_mode = BridgeMode::Managed;
        store.upsert_proxy(&old)?;
        return Ok(old);
    }

    let local_port = store.allocate_free_port()?;
    let listener_port = store.allocate_free_mihomo_listener_port()?;

    let existing_names: HashSet<String> = store
        .list_proxies()?
        .into_iter()
        .map(|p| p.name)
        .collect();
    let display_name = if existing_names.contains(node_name) {
        format!("{node_name} [{}]", sub.name)
    } else {
        node_name.to_string()
    };

    let node = ProxyNode {
        id: uuid::Uuid::new_v4().to_string(),
        name: display_name,
        local_port,
        upstream_url: format!("socks5://127.0.0.1:{listener_port}"),
        local_hop: None,
        prefer_ipv6_local_dns: false,
        nature: format!("订阅 · {}", sub.name),
        enabled: true,
        bridge_mode: BridgeMode::Managed,
        external_port: None,
        country_code: None,
        isp: None,
        external_relay: None,
        source,
        last_egress_ip: None,
        last_latency_ms: None,
        hk_redirected: None,
        last_checked_at: None,
        last_error: None,
        notes: format!("来自内嵌订阅「{}」", sub.name),
    };
    store.upsert_proxy(&node)?;
    Ok(node)
}

/// 停用并移出由订阅节点生成的 `ProxyNode`（返回被移出的 `ProxyNode.id`，便于调用方立即停桥接）。
pub fn disable_subscription_node_proxy(
    store: &Store,
    sub_id: &str,
    node_name: &str,
) -> Result<Option<String>> {
    let source = ProxyNode::make_mihomo_source(sub_id, node_name);
    let existing = store.list_proxies()?;
    if let Some(found) = existing.into_iter().find(|p| p.source == source) {
        store.delete_proxy(&found.id)?;
        return Ok(Some(found.id));
    }
    Ok(None)
}

/// 设置或清除某个订阅节点的链式前置中转（`dialer-proxy`）：
/// - `dialer == None`：恢复订阅原始 `dialer-proxy`；
/// - `dialer == Some(MIHOMO_DIALER_DIRECT_SENTINEL)`：强制清除自带链式改直连；
/// - `dialer == Some(name)`：指定订阅内另一个节点作为前置中转。
pub fn set_node_dialer_override(
    store: &Store,
    sub_id: &str,
    node_name: &str,
    dialer: Option<String>,
) -> Result<()> {
    let Some(mut sub) = store.get_mihomo_subscription(sub_id)? else {
        bail!("未找到指定订阅");
    };
    match dialer.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
        None => {
            sub.dialer_overrides.remove(node_name);
        }
        Some(v) if v == node_name => {
            bail!("节点不能将自己设为前置中转");
        }
        Some(v) => {
            sub.dialer_overrides.insert(node_name.to_string(), v);
        }
    }
    store.upsert_mihomo_subscription(&sub)?;
    Ok(())
}

/// 删除订阅并同步移除该订阅已启用的所有受管 `ProxyNode`（返回被移除的 `proxy_id` 列表）。
pub fn delete_subscription_and_cleanup(store: &Store, sub_id: &str) -> Result<Vec<String>> {
    let prefix = format!("mihomo:{sub_id}:");
    let proxies = store.list_proxies()?;
    let mut removed_ids = Vec::new();
    for p in proxies {
        if p.source.starts_with(&prefix) {
            store.delete_proxy(&p.id)?;
            removed_ids.push(p.id);
        }
    }
    store.delete_mihomo_subscription(sub_id)?;
    Ok(removed_ids)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_sub(id: &str, proxies_json: &str) -> MihomoSubscription {
        MihomoSubscription {
            id: id.into(),
            name: "测试订阅".into(),
            url: "https://sub.example.com/test?token=abc".into(),
            raw_proxies_json: proxies_json.into(),
            node_count: 2,
            updated_at: 1700000000,
            ..Default::default()
        }
    }

    fn sample_mihomo_proxy(sub_id: &str, node_name: &str, listener_port: u16) -> ProxyNode {
        ProxyNode {
            id: format!("pid-{listener_port}"),
            name: node_name.into(),
            local_port: 10900 + (listener_port - 11900),
            upstream_url: format!("socks5://127.0.0.1:{listener_port}"),
            local_hop: None,
            prefer_ipv6_local_dns: false,
            nature: "Mihomo".into(),
            enabled: true,
            bridge_mode: BridgeMode::Managed,
            external_port: None,
            country_code: None,
            isp: None,
            external_relay: None,
            source: ProxyNode::make_mihomo_source(sub_id, node_name),
            last_egress_ip: None,
            last_latency_ms: None,
            hk_redirected: None,
            last_checked_at: None,
            last_error: None,
            notes: String::new(),
        }
    }

    #[test]
    fn runtime_yaml_maps_listeners_strips_invalid_group_dialer_and_breaks_cycles() {
        let mut sub = sample_sub(
            "12345678-aaaa-bbbb",
            r#"[
                {"name":"JP-Relay","type":"hysteria2","server":"jp.example.com","port":6578,"password":"p"},
                {"name":"JP-Home","type":"vless","server":"home.example.com","port":443,"uuid":"u1","dialer-proxy":"不存在的分组名"},
                {"name":"US-A","type":"vless","server":"usa.example.com","port":443,"uuid":"u2","dialer-proxy":"US-B"},
                {"name":"US-B","type":"vless","server":"usb.example.com","port":443,"uuid":"u3","dialer-proxy":"US-A"}
            ]"#,
        );
        // 手动指定 JP-Home 走 JP-Relay 链式前置
        sub.dialer_overrides
            .insert("JP-Home".into(), "JP-Relay".into());

        let db_proxies = vec![sample_mihomo_proxy("12345678-aaaa-bbbb", "JP-Home", 11900)];
        let (yaml_str, total_p, active_l, hop_active) = build_runtime_yaml(
            19920,
            "testsecret",
            &[sub.clone()],
            &db_proxies,
            Some(("12345678-aaaa-bbbb", "JP-Relay")),
            true,
        )
        .expect("build yaml");

        assert_eq!(total_p, 4);
        assert_eq!(active_l, 2);
        assert!(hop_active);

        let parsed: serde_yaml_ng::Value = serde_yaml_ng::from_str(&yaml_str).expect("valid yaml");
        assert_eq!(parsed["mixed-port"].as_u64(), Some(0));
        assert_eq!(parsed["allow-lan"].as_bool(), Some(false));
        assert_eq!(parsed["dns"]["enable"].as_bool(), Some(false));

        let listeners = parsed["listeners"].as_sequence().unwrap();
        assert_eq!(listeners.len(), 2);
        assert_eq!(listeners[0]["port"].as_u64(), Some(MIHOMO_HOP_PORT as u64));
        assert_eq!(listeners[0]["type"].as_str(), Some("mixed"));
        assert_eq!(listeners[0]["proxy"].as_str(), Some("12345678::JP-Relay"));
        assert_eq!(listeners[1]["port"].as_u64(), Some(11900));
        assert_eq!(listeners[1]["proxy"].as_str(), Some("12345678::JP-Home"));

        // 关闭账号出口总开关时，仅保留内置前置 listener (:11899)，不暴露账号出口 (:11900)
        let (hop_only_yaml, _, hop_only_l, hop_only_active) = build_runtime_yaml(
            19920,
            "testsecret",
            &[sub],
            &db_proxies,
            Some(("12345678-aaaa-bbbb", "JP-Relay")),
            false,
        )
        .expect("build hop-only yaml");
        assert_eq!(hop_only_l, 1);
        assert!(hop_only_active);
        let hop_parsed: serde_yaml_ng::Value =
            serde_yaml_ng::from_str(&hop_only_yaml).expect("valid hop-only yaml");
        let hop_listeners = hop_parsed["listeners"].as_sequence().unwrap();
        assert_eq!(hop_listeners.len(), 1);
        assert_eq!(
            hop_listeners[0]["port"].as_u64(),
            Some(MIHOMO_HOP_PORT as u64)
        );

        let proxies = parsed["proxies"].as_sequence().unwrap();
        let jp_home = proxies
            .iter()
            .find(|p| p["name"].as_str() == Some("12345678::JP-Home"))
            .unwrap();
        assert_eq!(jp_home["dialer-proxy"].as_str(), Some("12345678::JP-Relay"));

        // 环路 US-A <-> US-B 必须被至少断开一条边
        let usa = proxies
            .iter()
            .find(|p| p["name"].as_str() == Some("12345678::US-A"))
            .unwrap();
        let usb = proxies
            .iter()
            .find(|p| p["name"].as_str() == Some("12345678::US-B"))
            .unwrap();
        assert!(
            usa.get("dialer-proxy").is_none() || usb.get("dialer-proxy").is_none(),
            "dialer-proxy cycle must be broken"
        );
    }

    #[test]
    fn enable_and_cleanup_subscription_node_allocates_unique_ports_and_is_idempotent() {
        let tmp = std::env::temp_dir().join(format!("ag_mihomo_test_{}", uuid::Uuid::new_v4()));
        let store = Store::open_in(&tmp).expect("open store");
        let sub = sample_sub(
            "sub-0001",
            r#"[{"name":"SG-01","type":"trojan","server":"sg.example.com","port":443,"password":"pw"}]"#,
        );
        store.upsert_mihomo_subscription(&sub).unwrap();

        let p1 = enable_subscription_node_as_proxy(&store, "sub-0001", "SG-01").unwrap();
        assert!(p1.is_mihomo());
        assert_eq!(p1.mihomo_listener_port(), Some(11900));
        assert_eq!(p1.upstream_url, "socks5://127.0.0.1:11900");

        // 重复启用幂等：保留同一个 ID 与端口
        let p2 = enable_subscription_node_as_proxy(&store, "sub-0001", "SG-01").unwrap();
        assert_eq!(p1.id, p2.id);
        assert_eq!(p1.local_port, p2.local_port);

        let removed = delete_subscription_and_cleanup(&store, "sub-0001").unwrap();
        assert_eq!(removed, vec![p1.id]);
        assert!(store.list_proxies().unwrap().is_empty());
        assert!(store.list_mihomo_subscriptions().unwrap().is_empty());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn pick_free_control_port_returns_bindable_port() {
        let port = pick_free_control_port();
        assert!(port > 0, "pick_free_control_port 必须返回非零可用端口");
        assert!(
            StdTcpListener::bind(("127.0.0.1", port)).is_ok(),
            "返回的本地控制端口 {port} 应当可绑定"
        );
    }

    #[test]
    fn persisted_delays_roundtrip_and_backup_selection_work() {
        let tmp = std::env::temp_dir().join(format!("ag_delays_test_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let mut map = HashMap::new();
        map.insert("sub-1::JP-A".to_string(), 65);
        map.insert("sub-1::JP-B".to_string(), 140);
        save_persisted_delays(&tmp, &map);

        let loaded = load_persisted_delays(&tmp);
        assert_eq!(loaded.get("sub-1::JP-A"), Some(&65));
        assert_eq!(loaded.get("sub-1::JP-B"), Some(&140));
        let _ = std::fs::remove_dir_all(&tmp);

        let cands = vec![
            ("sub-1".to_string(), "JP-Primary".to_string()),
            ("sub-1".to_string(), "JP-Slow".to_string()),
            ("sub-1".to_string(), "JP-Fast".to_string()),
            ("sub-1".to_string(), "JP-Dead".to_string()),
        ];
        let mut results = HashMap::new();
        results.insert(("sub-1".to_string(), "JP-Primary".to_string()), None);
        results.insert(("sub-1".to_string(), "JP-Slow".to_string()), Some(240));
        results.insert(("sub-1".to_string(), "JP-Fast".to_string()), Some(72));
        results.insert(("sub-1".to_string(), "JP-Dead".to_string()), None);

        let primary = ("sub-1".to_string(), "JP-Primary".to_string());
        let picked = pick_lowest_alive_backup(&cands, &results, &[&primary]);
        assert_eq!(
            picked,
            Some((("sub-1".to_string(), "JP-Fast".to_string()), 72))
        );
    }
}
