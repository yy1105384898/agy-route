//! 内嵌受管 sing-box 内核探测、官方 Release 下载与 Clash/Mihomo 节点 → sing-box 1.12+/1.14+ JSON 配置转换器。
//!
//! 设计护栏（与 Mihomo 内核完全对齐）：
//! 1. 一份订阅双核共用：直接将数据库内既有 `MihomoSubscription` 节点转换为标准 sing-box JSON，无需重复导入；
//! 2. 零侵入物理隔离：绝不启用 TUN、绝不修改系统代理，复用 `:11899` 全局前置混合口、`:11900-11999` 账号出口段与 `:19920` clash_api；
//! 3. 容错与防环路：个别 sing-box 不支持的冷门节点自动跳过并计数，链式 `dialer-proxy` -> `detour` 自动做环路与悬空目标校验，绝不导致配置拒启。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Map, Value, json};

use crate::bridge::probe::{ProxyTarget, build_http_client_for_target};
use crate::core::mihomo::creates_dialer_cycle;
use crate::core::mihomo_uri::runtime_proxy_name;
use crate::core::models::{
    AppSettings, MIHOMO_DIALER_DIRECT_SENTINEL, MIHOMO_HOP_PORT, MihomoSubscription, ProxyNode,
};

const SINGBOX_RELEASES_API: &str = "https://api.github.com/repos/SagerNet/sing-box/releases/latest";

/// 解析数据目录下受管 sing-box 运行目录（`<data_dir>/singbox`）。
pub fn singbox_data_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("singbox")
}

/// 期望的受管 sing-box 可执行文件名。
pub fn singbox_binary_name() -> &'static str {
    #[cfg(windows)]
    {
        "sing-box.exe"
    }
    #[cfg(not(windows))]
    {
        "sing-box"
    }
}

/// 按优先级探测可用的 sing-box 内核可执行文件：
/// 1. 用户自定义 `settings.singbox_executable`；
/// 2. 当前程序同目录 `<exe_dir>/sing-box(.exe)`（随安装包开箱内置）；
/// 3. 数据目录托管版 `<data_dir>/singbox/sing-box(.exe)`（UI 一键下载落盘）。
pub fn detect_singbox_executable(data_dir: &Path, settings: &AppSettings) -> Option<PathBuf> {
    let custom = settings.singbox_executable.trim();
    if !custom.is_empty() {
        let p = PathBuf::from(custom);
        if p.is_file() {
            return Some(p);
        }
    }

    let bin = singbox_binary_name();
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

    let managed = singbox_data_dir(data_dir).join(bin);
    if managed.is_file() {
        return Some(managed);
    }

    None
}

/// 读取指定 sing-box 二进制的版本号首行（如 `sing-box version 1.14.9`）。
pub fn read_singbox_version(exe: &Path) -> Option<String> {
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("version")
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

/// 从 GitHub 官方 Release 一键下载当前平台对应的 sing-box 稳定版内核至 `<data_dir>/singbox/`。
pub async fn download_singbox_kernel(data_dir: &Path, target: &ProxyTarget) -> Result<PathBuf> {
    let client = build_http_client_for_target(target, 30)?;
    let resp = client
        .get(SINGBOX_RELEASES_API)
        .header(reqwest::header::USER_AGENT, "agy-route-singbox-downloader")
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .send()
        .await
        .context("请求 SagerNet/sing-box 最新版本信息失败")?;
    if !resp.status().is_success() {
        bail!("GitHub Release API 返回异常状态: {}", resp.status());
    }
    let release: Value = resp.json().await.context("解析 Release JSON 失败")?;
    let assets = release
        .get("assets")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("Release 中缺少 assets 列表"))?;

    let (asset_name, download_url) = pick_singbox_release_asset(assets)?;

    let sdir = singbox_data_dir(data_dir);
    std::fs::create_dir_all(&sdir)
        .with_context(|| format!("创建 sing-box 目录失败: {}", sdir.display()))?;
    let archive_path = sdir.join(format!("download-{asset_name}"));
    let extract_dir = sdir.join(format!("extract-{}", uuid::Uuid::new_v4()));
    let _ = std::fs::remove_dir_all(&extract_dir);
    std::fs::create_dir_all(&extract_dir)?;

    let dl_client = build_http_client_for_target(target, 240)?;
    let dl_resp = dl_client
        .get(&download_url)
        .header(reqwest::header::USER_AGENT, "agy-route-singbox-downloader")
        .send()
        .await
        .with_context(|| format!("下载 {asset_name} 失败"))?;
    if !dl_resp.status().is_success() {
        bail!("下载 {asset_name} 返回异常状态: {}", dl_resp.status());
    }
    let bytes = dl_resp.bytes().await.context("读取下载响应体失败")?;
    if bytes.len() < 1024 * 500 {
        bail!("下载文件体积异常偏小（{} 字节）", bytes.len());
    }
    std::fs::write(&archive_path, &bytes)
        .with_context(|| format!("写入临时压缩包失败: {}", archive_path.display()))?;

    let extracted_bin = extract_singbox_archive(&archive_path, &extract_dir, &asset_name)?;
    let final_path = sdir.join(singbox_binary_name());
    let tmp_target = sdir.join(format!("{}.new", singbox_binary_name()));
    std::fs::copy(&extracted_bin, &tmp_target)
        .with_context(|| format!("复制新 sing-box 内核失败: {}", tmp_target.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp_target, std::fs::Permissions::from_mode(0o755));
    }
    if final_path.exists() {
        let _ = std::fs::remove_file(&final_path);
    }
    std::fs::rename(&tmp_target, &final_path)
        .with_context(|| format!("落盘 sing-box 内核失败: {}", final_path.display()))?;

    let _ = std::fs::remove_file(&archive_path);
    let _ = std::fs::remove_dir_all(&extract_dir);
    Ok(final_path)
}

pub(crate) fn pick_singbox_release_asset(assets: &[Value]) -> Result<(String, String)> {
    let candidates: Vec<(String, String)> = assets
        .iter()
        .filter_map(|a| {
            let name = a.get("name")?.as_str()?.to_string();
            let url = a.get("browser_download_url")?.as_str()?.to_string();
            Some((name, url))
        })
        .collect();

    let (mid, suffix): (&str, &str) = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => ("-windows-amd64", ".zip"),
        ("windows", "aarch64") => ("-windows-arm64", ".zip"),
        ("macos", "aarch64") => ("-darwin-arm64", ".tar.gz"),
        ("macos", "x86_64") => ("-darwin-amd64", ".tar.gz"),
        ("linux", "x86_64") => ("-linux-amd64", ".tar.gz"),
        ("linux", "aarch64") => ("-linux-arm64", ".tar.gz"),
        (os, arch) => bail!("暂不支持自动下载 {os}/{arch} 平台的 sing-box 内核，请手动指定可执行路径"),
    };

    if let Some(found) = candidates.iter().find(|(name, _)| {
        name.starts_with("sing-box-")
            && name.contains(mid)
            && name.ends_with(suffix)
            && !name.contains("legacy")
            && !name.contains("fips")
            && !name.contains("musl")
    }) {
        return Ok(found.clone());
    }
    if let Some(found) = candidates.iter().find(|(name, _)| {
        name.starts_with("sing-box-") && name.contains(mid) && name.ends_with(suffix)
    }) {
        return Ok(found.clone());
    }
    bail!("未在 SagerNet/sing-box 最新 Release 中找到匹配当前平台的内核包")
}

fn extract_singbox_archive(archive: &Path, extract_dir: &Path, asset_name: &str) -> Result<PathBuf> {
    if asset_name.ends_with(".zip") {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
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
                    .context("调用 Expand-Archive 解压 sing-box 压缩包失败")?;
                if !status.success() {
                    bail!("解压 sing-box ZIP 失败 (exit={status})");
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
                .context("调用 unzip 解压 sing-box 压缩包失败")?;
            if !status.success() {
                bail!("unzip 解压失败 (exit={status})");
            }
        }
    } else if asset_name.ends_with(".tar.gz") {
        let status = std::process::Command::new("tar")
            .arg("-xzf")
            .arg(archive)
            .arg("-C")
            .arg(extract_dir)
            .status()
            .context("调用 tar 解压 sing-box tar.gz 失败")?;
        if !status.success() {
            bail!("tar 解压失败 (exit={status})");
        }
    } else {
        bail!("未知的 sing-box 压缩包格式: {asset_name}");
    }

    find_singbox_binary_recursive(extract_dir)
        .ok_or_else(|| anyhow!("解压后的目录中未找到 {} 可执行文件", singbox_binary_name()))
}

fn find_singbox_binary_recursive(dir: &Path) -> Option<PathBuf> {
    let want = singbox_binary_name();
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file() {
            if let Some(fname) = p.file_name().and_then(|n| n.to_str()) {
                if fname.eq_ignore_ascii_case(want) {
                    return Some(p);
                }
            }
        } else if p.is_dir() {
            if let Some(found) = find_singbox_binary_recursive(&p) {
                return Some(found);
            }
        }
    }
    None
}

/// 生成 sing-box 运行配置的结果汇总。
pub struct SingboxRuntimeConfig {
    pub json_text: String,
    pub total_proxies: usize,
    pub skipped_proxies: usize,
    pub active_listeners: usize,
    pub hop_active: bool,
}

/// 将数据库中的全部订阅节点、链式跳板与已启用端口生成为标准 sing-box 1.12+/1.14+ JSON 配置。
pub fn build_singbox_runtime_json(
    control_port: u16,
    secret: &str,
    subs: &[MihomoSubscription],
    db_proxies: &[ProxyNode],
    hop_target: Option<(&str, &str)>,
    include_egress_nodes: bool,
) -> Result<SingboxRuntimeConfig> {
    struct StagedOutbound {
        sub_id: String,
        runtime_name: String,
        outbound: Map<String, Value>,
        raw_dialer: Option<String>,
        override_dialer: Option<String>,
        desired_detour: Option<String>,
    }

    let mut staged: Vec<StagedOutbound> = Vec::new();
    let mut sub_raw_to_runtime: HashMap<(String, String), String> = HashMap::new();
    let mut global_raw_to_runtime: HashMap<String, String> = HashMap::new();
    let mut skipped_proxies = 0usize;

    // 1. 解析每个订阅节点并转换为 sing-box outbound，建立映射表
    for sub in subs {
        let raw_list: Vec<Value> = serde_json::from_str(&sub.raw_proxies_json).unwrap_or_default();
        for item in raw_list {
            let Some(obj) = item.as_object() else {
                continue;
            };
            let Some(raw_name) = obj
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let rname = runtime_proxy_name(&sub.id, raw_name);
            let Some(sb_out) = convert_clash_proxy_to_singbox(obj, &rname) else {
                skipped_proxies += 1;
                continue;
            };

            let raw_dialer = obj
                .get("dialer-proxy")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let override_dialer = sub.dialer_overrides.get(raw_name).cloned();

            sub_raw_to_runtime.insert((sub.id.clone(), raw_name.to_string()), rname.clone());
            global_raw_to_runtime
                .entry(raw_name.to_string())
                .or_insert_with(|| rname.clone());

            staged.push(StagedOutbound {
                sub_id: sub.id.clone(),
                runtime_name: rname,
                outbound: sb_out,
                raw_dialer,
                override_dialer,
                desired_detour: None,
            });
        }
    }

    // 2. 映射链式跳板（dialer-proxy -> sing-box detour），仅允许指向已成功转换的合法节点
    let mut detour_edges: HashMap<String, String> = HashMap::new();
    for item in &mut staged {
        let effective_target: Option<&str> = match item.override_dialer.as_deref() {
            Some(MIHOMO_DIALER_DIRECT_SENTINEL) => None,
            Some(ov) if !ov.trim().is_empty() => Some(ov.trim()),
            _ => item.raw_dialer.as_deref(),
        };
        let Some(target) = effective_target else {
            continue;
        };
        let resolved = match target.split_once("::") {
            Some((target_sub, target_node)) => sub_raw_to_runtime
                .get(&(target_sub.to_string(), target_node.to_string()))
                .cloned(),
            None => sub_raw_to_runtime
                .get(&(item.sub_id.clone(), target.to_string()))
                .cloned()
                .or_else(|| global_raw_to_runtime.get(target).cloned()),
        };
        if let Some(target_rname) = resolved {
            if target_rname != item.runtime_name {
                detour_edges.insert(item.runtime_name.clone(), target_rname.clone());
                item.desired_detour = Some(target_rname);
            }
        }
    }

    // 3. 环路保护：剥离构成闭环的 detour，绝不导致 sing-box 启动失败
    for item in &mut staged {
        if let Some(ref next_node) = item.desired_detour {
            if creates_dialer_cycle(&item.runtime_name, next_node, &detour_edges) {
                detour_edges.remove(&item.runtime_name);
                item.desired_detour = None;
            }
        }
    }

    let mut outbounds: Vec<Value> = Vec::with_capacity(staged.len() + 2);
    outbounds.push(json!({
        "type": "direct",
        "tag": "direct"
    }));

    let mut all_proxy_tags: Vec<String> = Vec::with_capacity(staged.len());
    for mut item in staged {
        if let Some(dp) = item.desired_detour {
            item.outbound.insert("detour".into(), Value::String(dp));
        }
        all_proxy_tags.push(item.runtime_name);
        outbounds.push(Value::Object(item.outbound));
    }

    if !all_proxy_tags.is_empty() {
        outbounds.push(json!({
            "type": "selector",
            "tag": "agy_all",
            "outbounds": all_proxy_tags
        }));
    }

    // 4. 构造 inbounds 与精准 inbound -> outbound 路由规则（绝不开 TUN）
    let mut inbounds: Vec<Value> = Vec::new();
    let mut rules: Vec<Value> = Vec::new();
    let mut used_ports: HashSet<u16> = HashSet::new();
    let mut hop_active = false;

    if let Some((hop_sub_id, hop_node_name)) = hop_target {
        if let Some(rname) =
            sub_raw_to_runtime.get(&(hop_sub_id.to_string(), hop_node_name.to_string()))
        {
            used_ports.insert(MIHOMO_HOP_PORT);
            hop_active = true;
            let in_tag = format!("agy_hop_{MIHOMO_HOP_PORT}");
            inbounds.push(json!({
                "type": "mixed",
                "tag": in_tag,
                "listen": "127.0.0.1",
                "listen_port": MIHOMO_HOP_PORT
            }));
            rules.push(json!({
                "inbound": [in_tag],
                "outbound": rname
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
            let in_tag = format!("agy_in_{listen_port}");
            inbounds.push(json!({
                "type": "socks",
                "tag": in_tag,
                "listen": "127.0.0.1",
                "listen_port": listen_port
            }));
            rules.push(json!({
                "inbound": [in_tag],
                "outbound": rname
            }));
        }
    }

    let total_proxies = all_proxy_tags.len();
    let active_listeners = inbounds.len();

    let cfg = json!({
        "log": {
            "level": "warn",
            "timestamp": false
        },
        "dns": {
            "servers": [
                {
                    "type": "local",
                    "tag": "dns-local"
                }
            ]
        },
        "inbounds": inbounds,
        "outbounds": outbounds,
        "route": {
            "default_domain_resolver": "dns-local",
            "final": "direct",
            "rules": rules
        },
        "experimental": {
            "clash_api": {
                "external_controller": format!("127.0.0.1:{control_port}"),
                "secret": secret
            }
        }
    });

    let json_text =
        serde_json::to_string_pretty(&cfg).context("序列化 sing-box 运行配置 JSON 失败")?;
    Ok(SingboxRuntimeConfig {
        json_text,
        total_proxies,
        skipped_proxies,
        active_listeners,
        hop_active,
    })
}

/// 将单条 Clash/Mihomo 代理节点对象转换为 sing-box 1.12+/1.14+ outbound 对象。
/// 不支持或缺少必要字段的协议返回 `None`（由调用方安全跳过）。
pub fn convert_clash_proxy_to_singbox(
    obj: &Map<String, Value>,
    tag: &str,
) -> Option<Map<String, Value>> {
    let ptype = str_field(obj, "type")?.to_ascii_lowercase();
    let server_raw = scalar_string_field(obj, "server")?;
    let server = server_raw.trim_start_matches('[').trim_end_matches(']');
    if server.is_empty() {
        return None;
    }
    let port = port_field(obj, "port")?;

    let mut out = Map::new();
    out.insert("tag".into(), Value::String(tag.to_string()));
    out.insert("server".into(), Value::String(server.to_string()));
    out.insert("server_port".into(), Value::from(port));

    match ptype.as_str() {
        "vless" => {
            let uuid = scalar_string_field(obj, "uuid")?;
            out.insert("type".into(), Value::String("vless".into()));
            out.insert("uuid".into(), Value::String(uuid));
            if let Some(flow) = str_field(obj, "flow") {
                let flow_low = flow.to_ascii_lowercase();
                if flow_low == "xtls-rprx-vision" || flow_low == "xtls-rprx-vision-udp443" {
                    out.insert("flow".into(), Value::String("xtls-rprx-vision".into()));
                }
            }
            out.insert("packet_encoding".into(), Value::String("xudp".into()));
            if let Some(tls) = build_tls_object(obj, false, true) {
                out.insert("tls".into(), Value::Object(tls));
            }
            if let Some(tr) = build_transport_object(obj) {
                out.insert("transport".into(), Value::Object(tr));
            }
            Some(out)
        }
        "vmess" => {
            let uuid = scalar_string_field(obj, "uuid")?;
            out.insert("type".into(), Value::String("vmess".into()));
            out.insert("uuid".into(), Value::String(uuid));
            let security = str_field(obj, "cipher").unwrap_or("auto");
            out.insert("security".into(), Value::String(security.to_string()));
            if let Some(aid) = u64_field(obj, "alterId").or_else(|| u64_field(obj, "alter_id")) {
                out.insert("alter_id".into(), Value::from(aid));
            }
            if let Some(tls) = build_tls_object(obj, false, false) {
                out.insert("tls".into(), Value::Object(tls));
            }
            if let Some(tr) = build_transport_object(obj) {
                out.insert("transport".into(), Value::Object(tr));
            }
            Some(out)
        }
        "trojan" => {
            let password = scalar_string_field(obj, "password")?;
            out.insert("type".into(), Value::String("trojan".into()));
            out.insert("password".into(), Value::String(password));
            if let Some(tls) = build_tls_object(obj, true, true) {
                out.insert("tls".into(), Value::Object(tls));
            }
            if let Some(tr) = build_transport_object(obj) {
                out.insert("transport".into(), Value::Object(tr));
            }
            Some(out)
        }
        "ss" | "shadowsocks" => {
            let method = str_field(obj, "cipher").or_else(|| str_field(obj, "method"))?;
            if !is_supported_singbox_ss_method(method) {
                return None;
            }
            let password = scalar_string_field(obj, "password").unwrap_or_default();
            out.insert("type".into(), Value::String("shadowsocks".into()));
            out.insert("method".into(), Value::String(method.to_string()));
            out.insert("password".into(), Value::String(password));
            if let Some(plugin) = str_field(obj, "plugin") {
                if plugin.eq_ignore_ascii_case("obfs") || plugin.eq_ignore_ascii_case("obfs-local")
                {
                    out.insert("plugin".into(), Value::String("obfs-local".into()));
                    if let Some(popts) = obj.get("plugin-opts").and_then(Value::as_object) {
                        let mut kv = Vec::new();
                        if let Some(m) = str_field(popts, "mode") {
                            kv.push(format!("obfs={m}"));
                        }
                        if let Some(h) = str_field(popts, "host") {
                            kv.push(format!("obfs-host={h}"));
                        }
                        if !kv.is_empty() {
                            out.insert("plugin_opts".into(), Value::String(kv.join(";")));
                        }
                    }
                }
            }
            Some(out)
        }
        "hysteria2" | "hy2" => {
            let password = scalar_string_field(obj, "password").unwrap_or_default();
            out.insert("type".into(), Value::String("hysteria2".into()));
            if !password.is_empty() {
                out.insert("password".into(), Value::String(password));
            }
            if let Some(up) = parse_mbps_field(obj, "up") {
                out.insert("up_mbps".into(), Value::from(up));
            }
            if let Some(down) = parse_mbps_field(obj, "down") {
                out.insert("down_mbps".into(), Value::from(down));
            }
            if let Some(obfs_type) = str_field(obj, "obfs") {
                let mut obfs = Map::new();
                obfs.insert("type".into(), Value::String(obfs_type.to_string()));
                if let Some(opw) = scalar_string_field(obj, "obfs-password") {
                    obfs.insert("password".into(), Value::String(opw));
                }
                out.insert("obfs".into(), Value::Object(obfs));
            }
            if let Some(tls) = build_tls_object(obj, true, false) {
                out.insert("tls".into(), Value::Object(tls));
            }
            Some(out)
        }
        "tuic" => {
            let uuid = scalar_string_field(obj, "uuid")?;
            out.insert("type".into(), Value::String("tuic".into()));
            out.insert("uuid".into(), Value::String(uuid));
            if let Some(pw) = scalar_string_field(obj, "password") {
                out.insert("password".into(), Value::String(pw));
            }
            if let Some(cc) = str_field(obj, "congestion-controller")
                .or_else(|| str_field(obj, "congestion_control"))
            {
                out.insert("congestion_control".into(), Value::String(cc.to_string()));
            }
            if let Some(mode) =
                str_field(obj, "udp-relay-mode").or_else(|| str_field(obj, "udp_relay_mode"))
            {
                out.insert("udp_relay_mode".into(), Value::String(mode.to_string()));
            }
            if bool_field(obj, "reduce-rtt").unwrap_or(false) {
                out.insert("zero_rtt_handshake".into(), Value::Bool(true));
            }
            if let Some(tls) = build_tls_object(obj, true, false) {
                out.insert("tls".into(), Value::Object(tls));
            }
            Some(out)
        }
        "anytls" => {
            let password = scalar_string_field(obj, "password")?;
            out.insert("type".into(), Value::String("anytls".into()));
            out.insert("password".into(), Value::String(password));
            if let Some(v) = duration_str_field(obj, "idle-session-check-interval") {
                out.insert("idle_session_check_interval".into(), Value::String(v));
            }
            if let Some(v) = duration_str_field(obj, "idle-session-timeout") {
                out.insert("idle_session_timeout".into(), Value::String(v));
            }
            if let Some(v) = u64_field(obj, "min-idle-session") {
                out.insert("min_idle_session".into(), Value::from(v));
            }
            if let Some(tls) = build_tls_object(obj, true, false) {
                out.insert("tls".into(), Value::Object(tls));
            }
            Some(out)
        }
        "socks5" | "socks" => {
            out.insert("type".into(), Value::String("socks".into()));
            out.insert("version".into(), Value::String("5".into()));
            if let Some(u) = scalar_string_field(obj, "username") {
                out.insert("username".into(), Value::String(u));
            }
            if let Some(p) = scalar_string_field(obj, "password") {
                out.insert("password".into(), Value::String(p));
            }
            Some(out)
        }
        "http" => {
            out.insert("type".into(), Value::String("http".into()));
            if let Some(u) = scalar_string_field(obj, "username") {
                out.insert("username".into(), Value::String(u));
            }
            if let Some(p) = scalar_string_field(obj, "password") {
                out.insert("password".into(), Value::String(p));
            }
            if let Some(tls) = build_tls_object(obj, false, false) {
                out.insert("tls".into(), Value::Object(tls));
            }
            Some(out)
        }
        _ => None,
    }
}

fn build_tls_object(
    obj: &Map<String, Value>,
    force_enabled: bool,
    allow_reality: bool,
) -> Option<Map<String, Value>> {
    let reality_opts = if allow_reality {
        obj.get("reality-opts").and_then(Value::as_object)
    } else {
        None
    };
    let tls_enabled =
        force_enabled || bool_field(obj, "tls").unwrap_or(false) || reality_opts.is_some();
    if !tls_enabled {
        return None;
    }

    let mut tls = Map::new();
    tls.insert("enabled".into(), Value::Bool(true));

    if let Some(sni) = str_field(obj, "servername")
        .or_else(|| str_field(obj, "sni"))
        .or_else(|| str_field(obj, "server"))
    {
        tls.insert("server_name".into(), Value::String(sni.to_string()));
    }
    if bool_field(obj, "skip-cert-verify").unwrap_or(false) {
        tls.insert("insecure".into(), Value::Bool(true));
    }
    if let Some(alpn_arr) = obj.get("alpn").and_then(Value::as_array) {
        let items: Vec<Value> = alpn_arr
            .iter()
            .filter_map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()))
            .map(|s| Value::String(s.to_string()))
            .collect();
        if !items.is_empty() {
            tls.insert("alpn".into(), Value::Array(items));
        }
    }

    let fp = str_field(obj, "client-fingerprint")
        .or_else(|| str_field(obj, "fingerprint"))
        .filter(|f| is_valid_utls_fingerprint(f));
    if let Some(fp_val) = fp {
        tls.insert(
            "utls".into(),
            json!({
                "enabled": true,
                "fingerprint": fp_val
            }),
        );
    } else if reality_opts.is_some() {
        // sing-box Reality 强制要求 utls.enabled = true
        tls.insert(
            "utls".into(),
            json!({
                "enabled": true,
                "fingerprint": "chrome"
            }),
        );
    }

    if let Some(ro) = reality_opts {
        if let Some(pk) =
            scalar_string_field(ro, "public-key").or_else(|| scalar_string_field(ro, "public_key"))
        {
            let mut r = Map::new();
            r.insert("enabled".into(), Value::Bool(true));
            r.insert("public_key".into(), Value::String(pk));
            if let Some(sid) = scalar_string_field(ro, "short-id")
                .or_else(|| scalar_string_field(ro, "short_id"))
            {
                r.insert("short_id".into(), Value::String(sid));
            }
            tls.insert("reality".into(), Value::Object(r));
        }
    }

    Some(tls)
}

fn build_transport_object(obj: &Map<String, Value>) -> Option<Map<String, Value>> {
    let network = str_field(obj, "network")?.to_ascii_lowercase();
    match network.as_str() {
        "ws" => {
            let mut tr = Map::new();
            tr.insert("type".into(), Value::String("ws".into()));
            if let Some(opts) = obj.get("ws-opts").and_then(Value::as_object) {
                if let Some(path) = str_field(opts, "path") {
                    tr.insert("path".into(), Value::String(path.to_string()));
                }
                if let Some(hdrs) = opts.get("headers").and_then(Value::as_object) {
                    let clean = clean_string_map(hdrs);
                    if !clean.is_empty() {
                        tr.insert("headers".into(), Value::Object(clean));
                    }
                }
                if let Some(med) = u64_field(opts, "max-early-data") {
                    tr.insert("max_early_data".into(), Value::from(med));
                }
                if let Some(eh) = str_field(opts, "early-data-header-name") {
                    tr.insert(
                        "early_data_header_name".into(),
                        Value::String(eh.to_string()),
                    );
                }
            }
            Some(tr)
        }
        "grpc" => {
            let mut tr = Map::new();
            tr.insert("type".into(), Value::String("grpc".into()));
            if let Some(opts) = obj.get("grpc-opts").and_then(Value::as_object) {
                if let Some(sn) = str_field(opts, "grpc-service-name") {
                    tr.insert("service_name".into(), Value::String(sn.to_string()));
                }
            }
            Some(tr)
        }
        "httpupgrade" => {
            let mut tr = Map::new();
            tr.insert("type".into(), Value::String("httpupgrade".into()));
            if let Some(opts) = obj
                .get("ws-opts")
                .or_else(|| obj.get("httpupgrade-opts"))
                .and_then(Value::as_object)
            {
                if let Some(path) = str_field(opts, "path") {
                    tr.insert("path".into(), Value::String(path.to_string()));
                }
                if let Some(hdrs) = opts.get("headers").and_then(Value::as_object) {
                    if let Some(host) = str_field(hdrs, "Host").or_else(|| str_field(hdrs, "host"))
                    {
                        tr.insert("host".into(), Value::String(host.to_string()));
                    }
                    let mut clean = clean_string_map(hdrs);
                    clean.remove("Host");
                    clean.remove("host");
                    if !clean.is_empty() {
                        tr.insert("headers".into(), Value::Object(clean));
                    }
                }
            }
            Some(tr)
        }
        "h2" | "http" => {
            let mut tr = Map::new();
            tr.insert("type".into(), Value::String("http".into()));
            if let Some(opts) = obj
                .get("h2-opts")
                .or_else(|| obj.get("http-opts"))
                .and_then(Value::as_object)
            {
                if let Some(path) = str_field(opts, "path") {
                    tr.insert("path".into(), Value::String(path.to_string()));
                } else if let Some(first_path) = opts
                    .get("path")
                    .and_then(Value::as_array)
                    .and_then(|a| a.first())
                    .and_then(Value::as_str)
                {
                    tr.insert("path".into(), Value::String(first_path.to_string()));
                }
                if let Some(hosts) = opts.get("host").and_then(Value::as_array) {
                    let hlist: Vec<Value> = hosts
                        .iter()
                        .filter_map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()))
                        .map(|s| Value::String(s.to_string()))
                        .collect();
                    if !hlist.is_empty() {
                        tr.insert("host".into(), Value::Array(hlist));
                    }
                }
            }
            Some(tr)
        }
        _ => None,
    }
}

fn is_valid_utls_fingerprint(fp: &str) -> bool {
    matches!(
        fp.trim().to_ascii_lowercase().as_str(),
        "chrome"
            | "firefox"
            | "edge"
            | "safari"
            | "360"
            | "qq"
            | "ios"
            | "android"
            | "random"
            | "randomized"
    )
}

fn is_supported_singbox_ss_method(method: &str) -> bool {
    matches!(
        method.trim().to_ascii_lowercase().as_str(),
        "2022-blake3-aes-128-gcm"
            | "2022-blake3-aes-256-gcm"
            | "2022-blake3-chacha20-poly1305"
            | "none"
            | "aes-128-gcm"
            | "aes-192-gcm"
            | "aes-256-gcm"
            | "chacha20-ietf-poly1305"
            | "xchacha20-ietf-poly1305"
            | "aes-128-ctr"
            | "aes-192-ctr"
            | "aes-256-ctr"
            | "aes-128-cfb"
            | "aes-192-cfb"
            | "aes-256-cfb"
            | "rc4-md5"
            | "chacha20-ietf"
            | "xchacha20"
    )
}

fn scalar_string_field(obj: &Map<String, Value>, key: &str) -> Option<String> {
    match obj.get(key)? {
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                None
            } else {
                Some(t.to_string())
            }
        }
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn clean_string_map(src: &Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    for (k, v) in src {
        if let Some(s) = v.as_str() {
            out.insert(k.clone(), Value::String(s.to_string()));
        } else if let Some(n) = v.as_i64() {
            out.insert(k.clone(), Value::String(n.to_string()));
        }
    }
    out
}

fn str_field<'a>(obj: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    obj.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn bool_field(obj: &Map<String, Value>, key: &str) -> Option<bool> {
    obj.get(key).and_then(|v| match v {
        Value::Bool(b) => Some(*b),
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" => Some(true),
            "false" | "0" | "no" => Some(false),
            _ => None,
        },
        _ => None,
    })
}

fn u64_field(obj: &Map<String, Value>, key: &str) -> Option<u64> {
    obj.get(key).and_then(|v| match v {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.trim().parse::<u64>().ok(),
        _ => None,
    })
}

fn port_field(obj: &Map<String, Value>, key: &str) -> Option<u16> {
    u64_field(obj, key).and_then(|p| u16::try_from(p).ok()).filter(|&p| p > 0)
}

fn parse_mbps_field(obj: &Map<String, Value>, key: &str) -> Option<u64> {
    match obj.get(key)? {
        Value::Number(n) => n.as_u64().filter(|&v| v > 0),
        Value::String(s) => {
            let digits: String = s
                .trim()
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            digits.parse::<u64>().ok().filter(|&v| v > 0)
        }
        _ => None,
    }
}

fn duration_str_field(obj: &Map<String, Value>, key: &str) -> Option<String> {
    match obj.get(key)? {
        Value::Number(n) => n.as_u64().filter(|&v| v > 0).map(|v| format!("{v}s")),
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                None
            } else if t.chars().all(|c| c.is_ascii_digit()) {
                Some(format!("{t}s"))
            } else {
                Some(t.to_string())
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_vless_reality_hy2_anytls_and_prevents_detour_cycles() {
        let raw_nodes = json!([
            {
                "name": "JP-Relay",
                "type": "vless",
                "server": "relay.example.com",
                "port": 443,
                "uuid": "11111111-2222-3333-4444-555555555555",
                "flow": "xtls-rprx-vision",
                "tls": true,
                "servername": "www.microsoft.com",
                "client-fingerprint": "chrome",
                "reality-opts": {
                    "public-key": "TEST_PUBKEY",
                    "short-id": "abcd"
                }
            },
            {
                "name": "US-HY2",
                "type": "hysteria2",
                "server": "hy2.example.com",
                "port": 8443,
                "password": "secret",
                "up": "50 Mbps",
                "down": "200 Mbps",
                "sni": "hy2.example.com",
                "skip-cert-verify": true,
                "dialer-proxy": "JP-Relay"
            },
            {
                "name": "DE-AnyTLS",
                "type": "anytls",
                "server": "anytls.example.com",
                "port": 443,
                "password": "pw",
                "sni": "anytls.example.com",
                "idle-session-check-interval": 30
            }
        ]);

        let mut sub = MihomoSubscription {
            id: "sub-1".into(),
            name: "测试订阅".into(),
            url: String::new(),
            raw_proxies_json: raw_nodes.to_string(),
            node_count: 3,
            dialer_overrides: HashMap::new(),
            upload_bytes: None,
            download_bytes: None,
            total_bytes: None,
            expire_unix: None,
            updated_at: 0,
            last_error: None,
        };
        // 故意制造 JP-Relay -> US-HY2 -> JP-Relay 闭环验证环路剥离
        sub.dialer_overrides
            .insert("JP-Relay".into(), "US-HY2".into());

        let built = build_singbox_runtime_json(
            19920,
            "test-secret",
            &[sub],
            &[],
            Some(("sub-1", "DE-AnyTLS")),
            false,
        )
        .expect("build sing-box config");

        assert_eq!(built.total_proxies, 3);
        assert_eq!(built.skipped_proxies, 0);
        assert!(built.hop_active);
        assert_eq!(built.active_listeners, 1);

        let val: Value = serde_json::from_str(&built.json_text).expect("valid json");
        assert_eq!(
            val["route"]["default_domain_resolver"].as_str(),
            Some("dns-local")
        );
        assert_eq!(
            val["experimental"]["clash_api"]["external_controller"].as_str(),
            Some("127.0.0.1:19920")
        );

        let outs = val["outbounds"].as_array().unwrap();
        let anytls_out = outs
            .iter()
            .find(|o| o["type"] == "anytls")
            .expect("anytls outbound");
        assert_eq!(anytls_out["idle_session_check_interval"], "30s");
        assert_eq!(anytls_out["tls"]["enabled"], true);

        let vless_out = outs
            .iter()
            .find(|o| o["type"] == "vless")
            .expect("vless outbound");
        assert_eq!(vless_out["tls"]["reality"]["public_key"], "TEST_PUBKEY");
        // 环路必须已被打断（至少其中一个不含 detour）
        let hy2_out = outs
            .iter()
            .find(|o| o["type"] == "hysteria2")
            .expect("hy2 outbound");
        assert!(vless_out.get("detour").is_none() || hy2_out.get("detour").is_none());
    }

    #[test]
    fn picks_non_legacy_windows_singbox_asset() {
        let assets = vec![
            json!({"name": "sing-box-1.14.9-windows-amd64-legacy-windows-7.zip", "browser_download_url": "https://x/legacy.zip"}),
            json!({"name": "sing-box-1.14.9-windows-amd64.zip", "browser_download_url": "https://x/std.zip"}),
            json!({"name": "sing-box-1.14.9-darwin-arm64.tar.gz", "browser_download_url": "https://x/mac.tar.gz"}),
            json!({"name": "sing-box-1.14.9-linux-amd64.tar.gz", "browser_download_url": "https://x/linux.tar.gz"}),
        ];
        let (name, _url) = pick_singbox_release_asset(&assets).expect("pick asset");
        assert!(!name.contains("legacy"));
    }

    #[test]
    fn real_singbox_binary_validates_generated_config_if_present() {
        let exe = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("release")
            .join(singbox_binary_name());
        if !exe.is_file() {
            return;
        }
        let raw_nodes = json!([
            {
                "name": "JP-VLESS-Reality",
                "type": "vless",
                "server": "1.2.3.4",
                "port": 443,
                "uuid": "11111111-2222-3333-4444-555555555555",
                "flow": "xtls-rprx-vision",
                "tls": true,
                "servername": "www.microsoft.com",
                "client-fingerprint": "chrome",
                "reality-opts": { "public-key": "abcdefghijklmnopqrstuvwxyz0123456789ABCDEFG", "short-id": "abcd" }
            },
            {
                "name": "US-HY2",
                "type": "hysteria2",
                "server": "5.6.7.8",
                "port": 8443,
                "password": "secret",
                "up": "50 Mbps",
                "down": "200 Mbps",
                "sni": "example.com",
                "skip-cert-verify": true,
                "dialer-proxy": "JP-VLESS-Reality"
            },
            {
                "name": "DE-AnyTLS",
                "type": "anytls",
                "server": "9.10.11.12",
                "port": 443,
                "password": "pw",
                "sni": "anytls.example.com"
            }
        ]);
        let sub = MihomoSubscription {
            id: "sub-real".into(),
            name: "实测".into(),
            url: String::new(),
            raw_proxies_json: raw_nodes.to_string(),
            node_count: 3,
            dialer_overrides: HashMap::new(),
            upload_bytes: None,
            download_bytes: None,
            total_bytes: None,
            expire_unix: None,
            updated_at: 0,
            last_error: None,
        };
        let built = build_singbox_runtime_json(
            19920,
            "sec",
            &[sub],
            &[],
            Some(("sub-real", "US-HY2")),
            false,
        )
        .expect("build json");
        let tmp_cfg = std::env::temp_dir().join("agy-route-singbox-check-test.json");
        std::fs::write(&tmp_cfg, &built.json_text).expect("write temp config");
        let out = std::process::Command::new(&exe)
            .arg("check")
            .arg("-c")
            .arg(&tmp_cfg)
            .output()
            .expect("run sing-box check");
        let _ = std::fs::remove_file(&tmp_cfg);
        assert!(
            out.status.success(),
            "sing-box check failed!\nstdout: {}\nstderr: {}\njson:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
            built.json_text
        );
    }
}
