//! Gemini Bridge 本机服务、Cloudflare 隧道、Native Messaging `v1` 控制面与 Firefox/Camoufox 隔离扩展一体化托管模块。
//!
//! 设计要点：
//! 1. **零额外端口暴露**：直接复用 Gemini Bridge 官方本机状态目录与 `Native Messaging v1` 4 字节长度前缀帧协议，
//!    服务在线时支持零停机（不断 Quick Tunnel 临时域名）热增删工作区目录与查询配对/待审批状态，离线时无缝回退 CLI。
//! 2. **macOS `.app` GUI 环境自愈**：自动补齐 `~/.local/bin`、`/opt/homebrew/bin`、`/usr/local/bin` 到子进程 `PATH`，
//!    确保从访达/程序坞双击启动 `agy-route.app` 时依然能定位 `cloudflared` 与 `gemini-bridge`。
//! 3. **敏感令牌零泄漏**：Named Tunnel Token 仅通过进程环境变量 `TUNNEL_TOKEN` 传递，日志缓冲自动脱敏。

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::Mutex;

use crate::core::models::{
    AppSettings, DEFAULT_GEMINI_BRIDGE_PORT, DEFAULT_GEMINI_BRIDGE_SSH_PORT,
    DEFAULT_GEMINI_BRIDGE_SSH_REMOTE_PORT, GeminiBridgeTunnelMode,
};

const MAX_LOG_LINES: usize = 80;
const GEMINI_BRIDGE_GIT_URL: &str = "https://github.com/Sword-New-New/Gemini-Bridge.git";
const EXPECTED_FIREFOX_ADDON_ID: &str = "gemini-bridge@geminibridge.local";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GeminiBridgeWorkspaceItem {
    pub id: String,
    pub path: String,
    pub is_default: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct GeminiBridgeSnapshot {
    pub cli_available: bool,
    pub cli_path: Option<String>,
    pub native_manifest_installed: bool,
    pub native_manifest_path: String,
    pub addon_available: bool,
    pub addon_dir: Option<String>,
    pub cloudflared_available: bool,
    pub cloudflared_path: Option<String>,
    #[serde(default)]
    pub ssh_available: bool,
    #[serde(default)]
    pub ssh_path: Option<String>,
    #[serde(default)]
    pub ssh_tunnel_running: bool,
    #[serde(default)]
    pub active_mode: GeminiBridgeTunnelMode,
    pub state_dir: String,
    pub service_running: bool,
    pub managed_by_agy_route: bool,
    pub active_port: Option<u16>,
    pub public_origin: Option<String>,
    pub mcp_endpoint: Option<String>,
    pub paired_connections: usize,
    pub pending_approvals: usize,
    pub workspaces: Vec<GeminiBridgeWorkspaceItem>,
    pub recent_logs: Vec<String>,
    pub last_error: Option<String>,
}

/// 公网 `/mcp` 端到端连通性自检报告（区分本机监听、TLS 证书与远端反代转发）。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct GeminiBridgeProbeReport {
    pub local_port: u16,
    pub local_port_ok: bool,
    pub local_detail: String,
    pub checked_url: String,
    pub public_ok: bool,
    pub public_status: Option<u16>,
    pub public_latency_ms: Option<u64>,
    pub public_detail: String,
    pub summary: String,
}

/// 纯本地生成的 VPS 反代只读参考模板（绝不自动修改用户远程服务器）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReverseProxyTemplates {
    pub host: String,
    pub caddy: String,
    pub nginx: String,
    pub ssh_cmd: String,
    pub frpc: String,
}

/// 解析 Gemini Bridge 官方本机状态目录（与 `gemini_bridge/settings.py:state_dir()` 严格一致）。
pub fn resolve_gemini_bridge_state_dir() -> PathBuf {
    if let Ok(val) = std::env::var("GEMINI_BRIDGE_STATE_DIR") {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    #[cfg(windows)]
    {
        if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
            return PathBuf::from(local_app).join("GeminiBridge");
        }
        dirs::data_local_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("GeminiBridge")
    }
    #[cfg(target_os = "macos")]
    {
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("/tmp"))
            .join("Library/Application Support/Gemini Bridge")
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        if let Ok(xdg) = std::env::var("XDG_STATE_HOME") {
            let trimmed = xdg.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed).join("gemini-bridge");
            }
        }
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("/tmp"))
            .join(".local/state/gemini-bridge")
    }
}

/// 解析 Firefox / Camoufox 读取的 `com.geminibridge.host.json` Native Messaging 清单路径。
pub fn expected_native_manifest_path() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("/tmp"))
            .join("Library/Application Support/Mozilla/NativeMessagingHosts/com.geminibridge.host.json")
    }
    #[cfg(windows)]
    {
        resolve_gemini_bridge_state_dir().join("firefox-host.json")
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("/tmp"))
            .join(".mozilla/native-messaging-hosts/com.geminibridge.host.json")
    }
}

/// 探测本机已构建的 Gemini Bridge Firefox 未打包扩展目录（含 `manifest.json`）。
pub fn detect_firefox_addon_dir(agy_data_dir: &Path) -> Option<PathBuf> {
    let mut candidates = vec![
        agy_data_dir
            .join("gemini-bridge-repo")
            .join("dist")
            .join("firefox"),
    ];
    if let Some(home) = dirs::home_dir() {
        candidates.push(
            home.join("Tools")
                .join("Gemini-Bridge")
                .join("dist")
                .join("firefox"),
        );
        candidates.push(
            home.join("Code")
                .join("Gemini-Bridge")
                .join("dist")
                .join("firefox"),
        );
    }

    for dir in candidates {
        let mf = dir.join("manifest.json");
        if mf.is_file()
            && let Ok(raw) = std::fs::read_to_string(&mf)
            && raw.contains(EXPECTED_FIREFOX_ADDON_ID)
        {
            return Some(dir);
        }
    }
    None
}

/// 探测本机 `gemini-bridge` CLI 可执行文件。
pub fn detect_gemini_bridge_cli() -> Option<PathBuf> {
    let state = resolve_gemini_bridge_state_dir();
    let mut candidates: Vec<PathBuf> = Vec::new();
    #[cfg(windows)]
    {
        candidates.push(
            state
                .join("install")
                .join("venv")
                .join("Scripts")
                .join("gemini-bridge.exe"),
        );
    }
    #[cfg(not(windows))]
    {
        if let Some(home) = dirs::home_dir() {
            candidates.push(home.join(".local").join("bin").join("gemini-bridge"));
        }
        candidates.push(
            state
                .join("install")
                .join("venv")
                .join("bin")
                .join("gemini-bridge"),
        );
    }
    if let Ok(path_env) = std::env::var("PATH") {
        let bin_name = if cfg!(windows) {
            "gemini-bridge.exe"
        } else {
            "gemini-bridge"
        };
        for dir in std::env::split_paths(&path_env) {
            candidates.push(dir.join(bin_name));
        }
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// 探测本机 Native Host 启动器可执行文件。
pub fn detect_native_host_launcher() -> Option<PathBuf> {
    let state = resolve_gemini_bridge_state_dir();
    let mut candidates: Vec<PathBuf> = Vec::new();
    #[cfg(windows)]
    {
        candidates.push(state.join("native-host.cmd"));
        candidates.push(
            state
                .join("install")
                .join("venv")
                .join("Scripts")
                .join("gemini-bridge-native-host.exe"),
        );
    }
    #[cfg(not(windows))]
    {
        candidates.push(state.join("native-host"));
        candidates.push(
            state
                .join("install")
                .join("venv")
                .join("bin")
                .join("gemini-bridge-native-host"),
        );
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// 探测本机 `cloudflared` 可执行文件。
pub fn detect_cloudflared(agy_data_dir: &Path) -> Option<PathBuf> {
    let bin_name = if cfg!(windows) {
        "cloudflared.exe"
    } else {
        "cloudflared"
    };
    let mut candidates: Vec<PathBuf> = vec![agy_data_dir.join("bin").join(bin_name)];
    if let Some(home) = dirs::home_dir() {
        candidates.push(home.join(".local").join("bin").join(bin_name));
    }
    #[cfg(not(windows))]
    {
        candidates.push(PathBuf::from("/opt/homebrew/bin/cloudflared"));
        candidates.push(PathBuf::from("/usr/local/bin/cloudflared"));
    }
    #[cfg(windows)]
    {
        candidates.push(
            resolve_gemini_bridge_state_dir()
                .join("install")
                .join("bin")
                .join("cloudflared.exe"),
        );
    }
    if let Ok(path_env) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_env) {
            candidates.push(dir.join(bin_name));
        }
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// 探测本机 OpenSSH 客户端可执行文件（用于自定义反代模式下可选的 `ssh -N -R` 反向转发）。
pub fn detect_ssh_binary() -> Option<PathBuf> {
    let bin_name = if cfg!(windows) { "ssh.exe" } else { "ssh" };
    let mut candidates: Vec<PathBuf> = Vec::new();
    #[cfg(windows)]
    {
        if let Ok(sys_root) = std::env::var("SystemRoot") {
            candidates.push(
                PathBuf::from(sys_root)
                    .join("System32")
                    .join("OpenSSH")
                    .join("ssh.exe"),
            );
        }
        candidates.push(PathBuf::from(r"C:\Windows\System32\OpenSSH\ssh.exe"));
        candidates.push(PathBuf::from(r"C:\Program Files\Git\usr\bin\ssh.exe"));
    }
    #[cfg(not(windows))]
    {
        candidates.push(PathBuf::from("/usr/bin/ssh"));
        candidates.push(PathBuf::from("/usr/local/bin/ssh"));
        candidates.push(PathBuf::from("/opt/homebrew/bin/ssh"));
    }
    if let Ok(path_env) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_env) {
            candidates.push(dir.join(bin_name));
        }
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// 规范化并校验公网 HTTPS Origin（自动去除尾部 `/mcp` 与斜杠，拒绝非 HTTPS、空白或本机回环地址）。
pub fn normalize_public_origin(raw: &str) -> Result<String> {
    let mut trimmed = raw.trim().trim_end_matches('/').to_string();
    if trimmed.is_empty() {
        bail!("请先填写公网固定 HTTPS 域名（例如 https://mcp.example.com）");
    }
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        bail!("公网域名格式无效：不应包含空格或换行");
    }
    if let Some(stripped) = trimmed.strip_suffix("/mcp") {
        trimmed = stripped.trim_end_matches('/').to_string();
    }
    if !trimmed.starts_with("https://") {
        bail!("公网域名必须以 https:// 开头（Google 云端只接受有效 HTTPS 域名）");
    }
    let after_scheme = &trimmed["https://".len()..];
    if after_scheme.is_empty()
        || after_scheme.contains('/')
        || after_scheme.contains('?')
        || after_scheme.contains('#')
    {
        bail!("请只填写协议与域名（如 https://mcp.example.com），不要附带多余路径或参数");
    }
    let host_part = after_scheme
        .split(':')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if host_part.is_empty()
        || !host_part.contains('.')
        || host_part == "localhost"
        || host_part == "127.0.0.1"
        || host_part == "0.0.0.0"
    {
        bail!("请填写有效的公网域名（不能是 localhost 或本机回环地址）");
    }
    if host_part.parse::<std::net::Ipv4Addr>().is_ok() {
        bail!("Google 云端不支持裸 IP，请填写已绑定有效 HTTPS 证书的域名（如 https://mcp.example.com）");
    }
    Ok(trimmed)
}

/// 校验 SSH 反向隧道目标主机名（拒绝 `-` 前缀以防 OpenSSH 参数注入）。
pub fn validate_ssh_target(raw: &str) -> Result<String> {
    let target = raw.trim();
    if target.is_empty() {
        bail!("请填写 SSH 目标（例如 ~/.ssh/config 别名或 user@your-vps）");
    }
    if target.starts_with('-') {
        bail!("SSH 目标不能以 '-' 开头");
    }
    if target.chars().any(|c| c.is_whitespace() || c.is_control()) {
        bail!("SSH 目标不应包含空格或控制字符");
    }
    Ok(target.to_string())
}

/// 根据当前设置生成只读 VPS 反代参考配置（Caddy / Nginx / 手动 SSH 命令 / frpc）。
pub fn build_reverse_proxy_templates(settings: &AppSettings) -> ReverseProxyTemplates {
    let local_port = if (1024..=65535).contains(&settings.gemini_bridge_port) {
        settings.gemini_bridge_port
    } else {
        DEFAULT_GEMINI_BRIDGE_PORT
    };
    let remote_port = if (1024..=65535).contains(&settings.gemini_bridge_ssh_remote_port) {
        settings.gemini_bridge_ssh_remote_port
    } else {
        DEFAULT_GEMINI_BRIDGE_SSH_REMOTE_PORT
    };
    let ssh_port = if settings.gemini_bridge_ssh_port == 0 {
        DEFAULT_GEMINI_BRIDGE_SSH_PORT
    } else {
        settings.gemini_bridge_ssh_port
    };
    let host = normalize_public_origin(&settings.gemini_bridge_custom_origin)
        .ok()
        .and_then(|o| o.strip_prefix("https://").map(str::to_string))
        .unwrap_or_else(|| "mcp.example.com".to_string());
    let ssh_target = settings.gemini_bridge_ssh_target.trim();
    let ssh_target_display = if ssh_target.is_empty() {
        "user@your-vps".to_string()
    } else {
        ssh_target.to_string()
    };
    let port_flag = if ssh_port == 22 {
        String::new()
    } else {
        format!("-p {ssh_port} ")
    };
    let key_flag = {
        let k = settings.gemini_bridge_ssh_identity_file.trim();
        if k.is_empty() {
            String::new()
        } else {
            format!("-i \"{k}\" ")
        }
    };

    let caddy = format!(
        "# VPS 上写入 /etc/caddy/Caddyfile（Caddy 自动签发 Let's Encrypt HTTPS 证书）\n\
         {host} {{\n\
         \treverse_proxy 127.0.0.1:{remote_port} {{\n\
         \t\tflush_interval -1\n\
         \t}}\n\
         }}"
    );

    let nginx = format!(
        "# VPS 上 Nginx 反代片段（需先用 certbot/acme.sh 为 {host} 签发有效 TLS 证书）\n\
         server {{\n\
         \tlisten 443 ssl http2;\n\
         \tserver_name {host};\n\
         \tssl_certificate     /etc/letsencrypt/live/{host}/fullchain.pem;\n\
         \tssl_certificate_key /etc/letsencrypt/live/{host}/privkey.pem;\n\n\
         \tlocation / {{\n\
         \t\tproxy_pass http://127.0.0.1:{remote_port};\n\
         \t\tproxy_http_version 1.1;\n\
         \t\tproxy_buffering off;\n\
         \t\tproxy_set_header Host $host;\n\
         \t\tproxy_set_header X-Forwarded-Proto https;\n\
         \t\tproxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;\n\
         \t}}\n\
         }}"
    );

    let ssh_cmd = format!(
        "# 本机终端手动建立反向转发（仅绑定 VPS 127.0.0.1:{remote_port}，不暴露公网端口）\n\
         ssh -N -T -o ExitOnForwardFailure=yes -o ServerAliveInterval=30 {port_flag}{key_flag}-R 127.0.0.1:{remote_port}:127.0.0.1:{local_port} {ssh_target_display}"
    );

    let frpc = format!(
        "# 如已使用 frp，在 frpc.toml 新增一条 TCP 转发至 VPS 127.0.0.1:{remote_port}\n\
         [[proxies]]\n\
         name = \"gemini-bridge\"\n\
         type = \"tcp\"\n\
         localIP = \"127.0.0.1\"\n\
         localPort = {local_port}\n\
         remotePort = {remote_port}"
    );

    ReverseProxyTemplates {
        host,
        caddy,
        nginx,
        ssh_cmd,
        frpc,
    }
}

/// 端到端探测本机监听端口与公网 `/mcp`（TLS 证书 + 反代回源连通性）。
pub async fn probe_bridge_endpoint(
    settings: &AppSettings,
    live_origin: Option<&str>,
    proxy_url_opt: Option<&str>,
) -> GeminiBridgeProbeReport {
    let local_port = if (1024..=65535).contains(&settings.gemini_bridge_port) {
        settings.gemini_bridge_port
    } else {
        DEFAULT_GEMINI_BRIDGE_PORT
    };

    let local_port_ok = tokio::time::timeout(
        Duration::from_millis(800),
        tokio::net::TcpStream::connect(("127.0.0.1", local_port)),
    )
    .await
    .is_ok_and(|r| r.is_ok());
    let local_detail = if local_port_ok {
        format!("本机 127.0.0.1:{local_port} 已监听")
    } else {
        format!("本机 127.0.0.1:{local_port} 未监听（请先点击「启动服务」）")
    };

    let configured_origin = match settings.gemini_bridge_tunnel_mode {
        GeminiBridgeTunnelMode::CustomReverseProxy => {
            normalize_public_origin(&settings.gemini_bridge_custom_origin).ok()
        }
        GeminiBridgeTunnelMode::CloudflareNamed => {
            normalize_public_origin(&settings.gemini_bridge_named_origin).ok()
        }
        GeminiBridgeTunnelMode::CloudflareQuick => None,
    };
    let origin_opt = live_origin
        .and_then(|s| normalize_public_origin(s).ok())
        .or(configured_origin);

    let Some(origin) = origin_opt else {
        let summary = if local_port_ok {
            "本机端口在线，但尚未获取到公网 HTTPS 域名".to_string()
        } else {
            "服务尚未启动且未配置固定公网域名".to_string()
        };
        return GeminiBridgeProbeReport {
            local_port,
            local_port_ok,
            local_detail,
            checked_url: String::new(),
            public_ok: false,
            public_status: None,
            public_latency_ms: None,
            public_detail: "请先启动隧道或填写公网固定 HTTPS 域名后再检测".to_string(),
            summary,
        };
    };

    let well_known_url = format!("{origin}/.well-known/oauth-protected-resource");
    let mcp_url = format!("{origin}/mcp");

    let mut builder = reqwest::Client::builder()
        .user_agent("agy-route-probe/1.2")
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(12));
    if settings.gemini_bridge_use_proxy_for_tunnel
        && let Some(raw_p) = proxy_url_opt.map(str::trim).filter(|s| !s.is_empty())
    {
        let url = if raw_p.contains("://") {
            raw_p.to_string()
        } else {
            format!("http://{raw_p}")
        };
        if let Ok(px) = reqwest::Proxy::all(&url) {
            builder = builder.proxy(px);
        }
    }

    let client = match builder.build() {
        Ok(c) => c,
        Err(e) => {
            return GeminiBridgeProbeReport {
                local_port,
                local_port_ok,
                local_detail,
                checked_url: mcp_url,
                public_ok: false,
                public_status: None,
                public_latency_ms: None,
                public_detail: format!("创建 HTTPS 探测客户端失败: {e}"),
                summary: "探测客户端初始化失败".to_string(),
            };
        }
    };

    let started = std::time::Instant::now();
    match client.get(&well_known_url).send().await {
        Ok(resp) => {
            let latency_ms = started.elapsed().as_millis() as u64;
            let status = resp.status().as_u16();
            let body = resp.text().await.unwrap_or_default();
            if status == 200
                && (body.contains("resource") || body.contains("authorization_servers"))
            {
                return GeminiBridgeProbeReport {
                    local_port,
                    local_port_ok,
                    local_detail,
                    checked_url: mcp_url,
                    public_ok: true,
                    public_status: Some(status),
                    public_latency_ms: Some(latency_ms),
                    public_detail: format!(
                        "HTTPS 证书有效，已收到 Gemini Bridge OAuth 元数据 ({latency_ms}ms)"
                    ),
                    summary: format!("端到端连通正常 ({latency_ms}ms)"),
                };
            }
            if matches!(status, 502 | 503 | 504) {
                return GeminiBridgeProbeReport {
                    local_port,
                    local_port_ok,
                    local_detail,
                    checked_url: mcp_url,
                    public_ok: false,
                    public_status: Some(status),
                    public_latency_ms: Some(latency_ms),
                    public_detail: format!(
                        "域名 HTTPS 可达，但反代回源失败 (HTTP {status})：请检查 SSH 反向隧道 / frp 是否在线，且 VPS 反代端口与转发端口一致"
                    ),
                    summary: format!("反代回源失败 (HTTP {status})"),
                };
            }
            let started2 = std::time::Instant::now();
            match client.get(&mcp_url).send().await {
                Ok(r2) => {
                    let ms2 = started2.elapsed().as_millis() as u64;
                    let s2 = r2.status().as_u16();
                    let has_auth_hdr = r2.headers().contains_key("www-authenticate");
                    let ok2 = matches!(s2, 200 | 401 | 405) && (has_auth_hdr || local_port_ok);
                    let detail2 = if ok2 {
                        format!("公网 /mcp 端点已响应 (HTTP {s2}, {ms2}ms)")
                    } else if matches!(s2, 502 | 503 | 504) {
                        format!("域名 HTTPS 可达，但反代无法连回本机 (HTTP {s2})")
                    } else {
                        format!(
                            "公网返回 HTTP {s2}（未检测到 Gemini Bridge 特征，请核对反代路径与域名）"
                        )
                    };
                    GeminiBridgeProbeReport {
                        local_port,
                        local_port_ok,
                        local_detail,
                        checked_url: mcp_url,
                        public_ok: ok2,
                        public_status: Some(s2),
                        public_latency_ms: Some(ms2),
                        public_detail: detail2,
                        summary: if ok2 {
                            format!("端到端连通正常 ({ms2}ms)")
                        } else {
                            format!("公网响应异常 (HTTP {s2})")
                        },
                    }
                }
                Err(e2) => GeminiBridgeProbeReport {
                    local_port,
                    local_port_ok,
                    local_detail,
                    checked_url: mcp_url,
                    public_ok: false,
                    public_status: Some(status),
                    public_latency_ms: Some(latency_ms),
                    public_detail: format!("探测 /mcp 失败: {e2}"),
                    summary: "公网探测失败".to_string(),
                },
            }
        }
        Err(e) => {
            let err_str = e.to_string();
            let err_lower = err_str.to_ascii_lowercase();
            let detail = if err_lower.contains("certificate")
                || err_lower.contains("tls")
                || err_lower.contains("ssl")
                || err_lower.contains("handshake")
            {
                format!(
                    "HTTPS 证书校验失败（Google 仅认正规 CA 证书，请检查 Caddy/Nginx 证书）: {err_str}"
                )
            } else if e.is_timeout() {
                format!(
                    "连接 {origin} 超时：请检查域名 DNS 解析、VPS 防火墙 443 端口或本机代理设置"
                )
            } else {
                format!("无法连接 {origin}: {err_str}")
            };
            GeminiBridgeProbeReport {
                local_port,
                local_port_ok,
                local_detail,
                checked_url: mcp_url,
                public_ok: false,
                public_status: None,
                public_latency_ms: None,
                public_detail: detail,
                summary: "公网域名不可达或证书异常".to_string(),
            }
        }
    }
}

/// 为子进程构造包含 `~/.local/bin`、`<agy_data_dir>/bin`、`/opt/homebrew/bin` 的完整 `PATH`。
pub fn build_enriched_path(agy_data_dir: &Path) -> String {
    let mut dirs_vec: Vec<PathBuf> = vec![agy_data_dir.join("bin")];
    if let Some(home) = dirs::home_dir() {
        dirs_vec.push(home.join(".local").join("bin"));
        #[cfg(windows)]
        {
            for rel in [
                r".volta\bin",
                r"scoop\shims",
                r"AppData\Local\Programs\nodejs",
                r"AppData\Local\Programs\Git\cmd",
                r"AppData\Roaming\npm",
            ] {
                let p = home.join(rel);
                if p.is_dir() && !dirs_vec.contains(&p) {
                    dirs_vec.push(p);
                }
            }
        }
    }
    #[cfg(windows)]
    {
        for abs in [
            r"C:\Program Files\nodejs",
            r"C:\Program Files (x86)\nodejs",
            r"C:\nvm4w\nodejs",
            r"C:\Program Files\Git\cmd",
            r"C:\Program Files (x86)\Git\cmd",
        ] {
            let p = PathBuf::from(abs);
            if p.is_dir() && !dirs_vec.contains(&p) {
                dirs_vec.push(p);
            }
        }
        if let Some(local_data) = dirs::data_local_dir() {
            let py_root = local_data.join("Programs").join("Python");
            if let Ok(entries) = std::fs::read_dir(&py_root) {
                for entry in entries.flatten() {
                    let p = entry.path();
                    if p.is_dir() {
                        if !dirs_vec.contains(&p) {
                            dirs_vec.push(p.clone());
                        }
                        let scripts = p.join("Scripts");
                        if scripts.is_dir() && !dirs_vec.contains(&scripts) {
                            dirs_vec.push(scripts);
                        }
                    }
                }
            }
        }
    }
    #[cfg(not(windows))]
    {
        dirs_vec.push(PathBuf::from("/opt/homebrew/bin"));
        dirs_vec.push(PathBuf::from("/usr/local/bin"));
    }
    if let Some(cf) = detect_cloudflared(agy_data_dir)
        && let Some(parent) = cf.parent()
    {
        let p = parent.to_path_buf();
        if !dirs_vec.contains(&p) {
            dirs_vec.push(p);
        }
    }
    if let Ok(existing) = std::env::var("PATH") {
        for p in std::env::split_paths(&existing) {
            if !dirs_vec.contains(&p) {
                dirs_vec.push(p);
            }
        }
    }
    std::env::join_paths(dirs_vec)
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default()
}

fn find_executable_in_enriched_path(agy_data_dir: &Path, bin_name: &str) -> Option<PathBuf> {
    let path_str = build_enriched_path(agy_data_dir);
    for dir in std::env::split_paths(&path_str) {
        let cand = dir.join(bin_name);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

fn build_download_client(proxy_url_opt: Option<&str>, timeout_secs: u64) -> Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .user_agent("agy-route/1.3")
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(timeout_secs));
    if let Some(raw_p) = proxy_url_opt.map(str::trim).filter(|s| !s.is_empty()) {
        let url = if raw_p.contains("://") {
            raw_p.to_string()
        } else {
            format!("http://{raw_p}")
        };
        if let Ok(px) = reqwest::Proxy::all(&url) {
            builder = builder.proxy(px);
        }
    }
    Ok(builder.build()?)
}

#[cfg(windows)]
fn extract_zip_win_blocking(zip_path: &Path, dest_dir: &Path) -> Result<()> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    std::fs::create_dir_all(dest_dir)?;
    if let Ok(out) = std::process::Command::new("tar.exe")
        .creation_flags(CREATE_NO_WINDOW)
        .arg("-xf")
        .arg(zip_path)
        .arg("-C")
        .arg(dest_dir)
        .output()
        && out.status.success()
    {
        return Ok(());
    }
    let ps = "Add-Type -AssemblyName System.IO.Compression.FileSystem; [System.IO.Compression.ZipFile]::ExtractToDirectory($env:AGY_ZIP, $env:AGY_DEST)";
    let _ = std::fs::remove_dir_all(dest_dir);
    let _ = std::fs::create_dir_all(dest_dir);
    let out = std::process::Command::new("powershell.exe")
        .creation_flags(CREATE_NO_WINDOW)
        .args(["-NoProfile", "-NonInteractive", "-Command", ps])
        .env("AGY_ZIP", zip_path)
        .env("AGY_DEST", dest_dir)
        .output()
        .context("调用系统解压命令失败")?;
    if !out.status.success() {
        bail!(
            "解压 ZIP 失败: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// 探测可用 `node` 可执行文件；Windows 若未安装则自动免安装拉取便携版 `node.exe` 至 `<data_dir>/bin/`（支持直连优先 + 失败/过慢自动切国内 npmmirror）。
async fn ensure_node_executable(
    agy_data_dir: &Path,
    proxy_url_opt: Option<&str>,
    github_download_mirror: &str,
) -> Result<PathBuf> {
    let bin_name = if cfg!(windows) { "node.exe" } else { "node" };
    if let Some(found) = find_executable_in_enriched_path(agy_data_dir, bin_name) {
        return Ok(found);
    }
    #[cfg(windows)]
    {
        let bin_dir = agy_data_dir.join("bin");
        std::fs::create_dir_all(&bin_dir)?;
        let target_node = bin_dir.join("node.exe");
        if target_node.is_file() {
            return Ok(target_node);
        }
        let mirror_mode = crate::core::updater::normalize_github_mirror_setting(github_download_mirror);
        let direct_only = mirror_mode == crate::core::models::GITHUB_MIRROR_MODE_DIRECT;
        let prefer_mirror = !mirror_mode.is_empty() && !direct_only;

        let index_bases: Vec<&str> = if direct_only {
            vec!["https://nodejs.org/dist"]
        } else if prefer_mirror {
            vec!["https://npmmirror.com/mirrors/node", "https://nodejs.org/dist"]
        } else {
            vec!["https://nodejs.org/dist", "https://npmmirror.com/mirrors/node"]
        };

        let mut last_err = None;
        let mut ver_opt: Option<String> = None;
        'outer: for base in &index_bases {
            let index_url = format!("{base}/index.json");
            for cand_proxy in [None, proxy_url_opt] {
                if cand_proxy.is_some() && base.contains("npmmirror") {
                    continue;
                }
                if let Ok(client) = build_download_client(cand_proxy, 15) {
                    match client.get(&index_url).send().await {
                        Ok(resp) if resp.status().is_success() => {
                            if let Ok(list) = resp.json::<Vec<Value>>().await {
                                let picked = list
                                    .iter()
                                    .find(|item| {
                                        let is_lts = item
                                            .get("lts")
                                            .is_some_and(|v| v.is_string() || v.as_bool() == Some(true));
                                        let has_win_zip = item
                                            .get("files")
                                            .and_then(Value::as_array)
                                            .is_some_and(|arr| {
                                                arr.iter().any(|f| f.as_str() == Some("win-x64-zip"))
                                            });
                                        is_lts && has_win_zip
                                    })
                                    .and_then(|item| item.get("version").and_then(Value::as_str))
                                    .map(str::to_string);
                                if let Some(v) = picked {
                                    ver_opt = Some(v);
                                    break 'outer;
                                }
                            }
                        }
                        Ok(resp) => last_err = Some(anyhow!("{base} 返回 HTTP {}", resp.status())),
                        Err(e) => last_err = Some(e.into()),
                    }
                }
            }
        }
        let ver = ver_opt.ok_or_else(|| {
            last_err.unwrap_or_else(|| {
                anyhow!("未检测到 Node.js 且自动查询版本列表失败，请安装 Node.js 或检查网络")
            })
        })?;

        let official_url = format!("https://nodejs.org/dist/{ver}/node-{ver}-win-x64.zip");
        let mirror_url = format!("https://npmmirror.com/mirrors/node/{ver}/node-{ver}-win-x64.zip");
        let proxy_target = proxy_url_opt
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(crate::bridge::probe::ProxyTarget::from_hop_setting)
            .filter(|t| !matches!(t, crate::bridge::probe::ProxyTarget::Direct));

        let mut cands: Vec<crate::core::updater::DownloadCandidate> = Vec::new();
        if direct_only {
            cands.push(crate::core::updater::DownloadCandidate {
                url: official_url.clone(),
                target: crate::bridge::probe::ProxyTarget::Direct,
                label: "nodejs.org 原站直连".into(),
                enable_slow_fallback: false,
            });
            if let Some(pt) = proxy_target {
                let lbl = format!("nodejs.org 经 {}", pt.display_label());
                cands.push(crate::core::updater::DownloadCandidate {
                    url: official_url,
                    target: pt,
                    label: lbl,
                    enable_slow_fallback: false,
                });
            }
        } else if prefer_mirror {
            cands.push(crate::core::updater::DownloadCandidate {
                url: mirror_url,
                target: crate::bridge::probe::ProxyTarget::Direct,
                label: "npmmirror 国内镜像".into(),
                enable_slow_fallback: true,
            });
            cands.push(crate::core::updater::DownloadCandidate {
                url: official_url.clone(),
                target: crate::bridge::probe::ProxyTarget::Direct,
                label: "nodejs.org 原站直连".into(),
                enable_slow_fallback: true,
            });
            if let Some(pt) = proxy_target {
                let lbl = format!("nodejs.org 经 {}", pt.display_label());
                cands.push(crate::core::updater::DownloadCandidate {
                    url: official_url,
                    target: pt,
                    label: lbl,
                    enable_slow_fallback: false,
                });
            }
        } else {
            // 默认自动：原站直连优先，失败/过慢自动切阿里国内镜像
            cands.push(crate::core::updater::DownloadCandidate {
                url: official_url.clone(),
                target: crate::bridge::probe::ProxyTarget::Direct,
                label: "nodejs.org 原站直连".into(),
                enable_slow_fallback: true,
            });
            cands.push(crate::core::updater::DownloadCandidate {
                url: mirror_url,
                target: crate::bridge::probe::ProxyTarget::Direct,
                label: "npmmirror 国内镜像".into(),
                enable_slow_fallback: true,
            });
            if let Some(pt) = proxy_target {
                let lbl = format!("nodejs.org 经 {}", pt.display_label());
                cands.push(crate::core::updater::DownloadCandidate {
                    url: official_url,
                    target: pt,
                    label: lbl,
                    enable_slow_fallback: false,
                });
            }
        }
        if let Some(last) = cands.last_mut() {
            last.enable_slow_fallback = false;
        }

        let tmp_zip = bin_dir.join("node-portable.zip");
        let tmp_dir = bin_dir.join("node-portable-staging");
        let _ = std::fs::remove_dir_all(&tmp_dir);
        crate::core::updater::download_file_with_mirror_fallback(
            &tmp_zip,
            &cands,
            "agy-route/1.3",
            5 * 1024 * 1024,
            None,
            |_| {},
        )
        .await
        .with_context(|| format!("自动下载便携版 Node.js ({ver}) 失败"))?;
        let zip_c = tmp_zip.clone();
        let dir_c = tmp_dir.clone();
        let ex_res = tokio::task::spawn_blocking(move || extract_zip_win_blocking(&zip_c, &dir_c))
            .await
            .map_err(|e| anyhow!("解压 Node.js 线程异常: {e}"))
            .and_then(|r| r);
        let _ = std::fs::remove_file(&tmp_zip);
        if let Err(e) = ex_res {
            let _ = std::fs::remove_dir_all(&tmp_dir);
            return Err(e);
        }
        let extracted_node = tmp_dir.join(format!("node-{ver}-win-x64")).join("node.exe");
        if !extracted_node.is_file() {
            let _ = std::fs::remove_dir_all(&tmp_dir);
            bail!("解压便携版 Node.js 后未找到 node.exe");
        }
        std::fs::copy(&extracted_node, &target_node)
            .with_context(|| format!("安装便携版 node.exe 到 {} 失败", target_node.display()))?;
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return Ok(target_node);
    }
    #[cfg(not(windows))]
    {
        let _ = (proxy_url_opt, github_download_mirror);
        bail!("未检测到 Node.js（请先安装 Node.js 18+ 后重试）")
    }
}

/// 优先用本机 `git clone`，若新电脑未装 Git 则自动回退下载 GitHub 仓库 ZIP 解压（支持直连优先 + 失败/过慢自动切镜像）。
async fn clone_or_download_gemini_bridge_repo(
    repo_dir: &Path,
    agy_data_dir: &Path,
    proxy_url_opt: Option<&str>,
    github_download_mirror: &str,
) -> Result<()> {
    if repo_dir.exists() {
        let _ = std::fs::remove_dir_all(repo_dir);
    }
    let git_bin = find_executable_in_enriched_path(
        agy_data_dir,
        if cfg!(windows) { "git.exe" } else { "git" },
    );
    if let Some(git_exe) = git_bin {
        let mut git_cmd = Command::new(&git_exe);
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            git_cmd.creation_flags(CREATE_NO_WINDOW);
        }
        git_cmd
            .env("PATH", build_enriched_path(agy_data_dir))
            .args(["clone", "--depth", "1", GEMINI_BRIDGE_GIT_URL])
            .arg(repo_dir)
            .stdin(Stdio::null());
        if let Some(p) = proxy_url_opt.map(str::trim).filter(|s| !s.is_empty()) {
            let full_p = if p.contains("://") {
                p.to_string()
            } else {
                format!("http://{p}")
            };
            git_cmd.env("HTTPS_PROXY", &full_p).env("HTTP_PROXY", &full_p);
        }
        if let Ok(out) = git_cmd.output().await
            && out.status.success()
            && repo_dir.join("extension").join("build.mjs").is_file()
        {
            return Ok(());
        }
        let _ = std::fs::remove_dir_all(repo_dir);
    }

    // 回退：零 Git 依赖，拉取 GitHub main.zip（支持镜像加速与慢速自动切换）
    let zip_url = "https://github.com/Sword-New-New/Gemini-Bridge/archive/refs/heads/main.zip";
    let proxy_list: Vec<crate::bridge::probe::ProxyTarget> = proxy_url_opt
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(crate::bridge::probe::ProxyTarget::from_hop_setting)
        .filter(|t| !matches!(t, crate::bridge::probe::ProxyTarget::Direct))
        .into_iter()
        .collect();
    let (bytes, _ch) = crate::core::updater::download_bytes_with_mirror_fallback(
        zip_url,
        github_download_mirror,
        &proxy_list,
        "agy-route/1.3",
        1024,
    )
    .await
    .context("下载 Gemini-Bridge 源码压缩包失败（未装 Git 且网络拉取失败，请检查代理或镜像设置）")?;
    let tmp_zip = agy_data_dir.join("gemini-bridge-main.zip");
    let tmp_stage = agy_data_dir.join("gemini-bridge-staging");
    let _ = std::fs::remove_dir_all(&tmp_stage);
    std::fs::write(&tmp_zip, &bytes)?;

    #[cfg(windows)]
    {
        let zc = tmp_zip.clone();
        let sc = tmp_stage.clone();
        let res = tokio::task::spawn_blocking(move || extract_zip_win_blocking(&zc, &sc))
            .await
            .map_err(|e| anyhow!("解压 Gemini-Bridge 线程异常: {e}"))
            .and_then(|r| r);
        let _ = std::fs::remove_file(&tmp_zip);
        res?;
    }
    #[cfg(not(windows))]
    {
        std::fs::create_dir_all(&tmp_stage)?;
        let out = Command::new("unzip")
            .args(["-q", "-o"])
            .arg(&tmp_zip)
            .arg("-d")
            .arg(&tmp_stage)
            .output()
            .await
            .context("调用 unzip 解压 Gemini-Bridge 失败")?;
        let _ = std::fs::remove_file(&tmp_zip);
        if !out.status.success() {
            let _ = std::fs::remove_dir_all(&tmp_stage);
            bail!("解压 Gemini-Bridge ZIP 失败");
        }
    }

    let extracted = std::fs::read_dir(&tmp_stage)?
        .flatten()
        .map(|e| e.path())
        .find(|p| p.is_dir() && p.join("extension").join("build.mjs").is_file())
        .ok_or_else(|| anyhow!("解压 Gemini-Bridge 源码包后未找到 extension/build.mjs"))?;
    std::fs::rename(&extracted, repo_dir)
        .with_context(|| format!("移动 Gemini-Bridge 目录至 {} 失败", repo_dir.display()))?;
    let _ = std::fs::remove_dir_all(&tmp_stage);
    Ok(())
}

/// 从任意日志文本中提取第一个 `https://<subdomain>.trycloudflare.com` Quick Tunnel Origin。
pub fn extract_quick_tunnel_origin(text: &str) -> Option<String> {
    let marker = "https://";
    let suffix = ".trycloudflare.com";
    let mut rest = text;
    while let Some(start) = rest.find(marker) {
        let after_scheme = &rest[start + marker.len()..];
        if let Some(end_host) = after_scheme.find(suffix) {
            let sub = &after_scheme[..end_host];
            if !sub.is_empty()
                && sub.len() <= 80
                && sub
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-')
            {
                return Some(format!("https://{sub}{suffix}"));
            }
        }
        rest = &rest[start + marker.len()..];
    }
    None
}

/// 组装公网 `/mcp` 完整接入地址。
pub fn format_mcp_endpoint(origin: &str) -> Option<String> {
    let trimmed = origin.trim().trim_end_matches('/');
    if trimmed.starts_with("https://") {
        Some(format!("{trimmed}/mcp"))
    } else {
        None
    }
}

/// 脱敏单行日志：遮蔽可能出现的长令牌（如 `--tunnel-token` 参数或 `TUNNEL_TOKEN`）。
pub fn redact_sensitive_log(line: &str, secret_token: &str) -> String {
    let mut out = line.trim_end().to_string();
    let tok = secret_token.trim();
    if !tok.is_empty() && tok.len() >= 8 && out.contains(tok) {
        out = out.replace(tok, "[REDACTED_TUNNEL_TOKEN]");
    }
    out
}

/// 编码 Native Messaging `v1` 4 字节本机字节序长度前缀帧。
pub fn encode_native_frame(payload: &Value) -> Result<Vec<u8>> {
    let bytes = serde_json::to_vec(payload)?;
    if bytes.is_empty() || bytes.len() > 8192 {
        bail!("Native Messaging 请求体积超出允许范围 (1..=8192): {}", bytes.len());
    }
    let len = (bytes.len() as u32).to_ne_bytes();
    let mut frame = Vec::with_capacity(4 + bytes.len());
    frame.extend_from_slice(&len);
    frame.extend_from_slice(&bytes);
    Ok(frame)
}

/// 解码 Native Messaging `v1` 响应帧。
pub fn decode_native_frame(frame: &[u8]) -> Result<Value> {
    if frame.len() < 4 {
        bail!("Native Messaging 响应头不足 4 字节");
    }
    let mut hdr = [0u8; 4];
    hdr.copy_from_slice(&frame[..4]);
    let expected = u32::from_ne_bytes(hdr) as usize;
    if frame.len() < 4 + expected {
        bail!(
            "Native Messaging 响应截断: 期望 {} 字节，实际 {} 字节",
            expected,
            frame.len() - 4
        );
    }
    let val: Value = serde_json::from_slice(&frame[4..4 + expected])
        .context("解析 Native Messaging JSON 响应失败")?;
    Ok(val)
}

/// 通过本机 `native-host` 一次性发送 `v=1` 请求并读取响应（3 秒超时保护）。
pub async fn call_native_host_v1(request: Value) -> Result<Value> {
    let launcher = detect_native_host_launcher()
        .ok_or_else(|| anyhow!("未检测到 Gemini Bridge Native Host 启动器"))?;
    let frame = encode_native_frame(&request)?;

    let fut = async {
        let mut cmd = Command::new(&launcher);
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        let mut child = cmd
            .spawn()
            .with_context(|| format!("启动 Native Host 失败: {}", launcher.display()))?;

        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(&frame).await?;
            stdin.flush().await?;
            drop(stdin);
        }

        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow!("无法获取 Native Host stdout"))?;
        let mut hdr = [0u8; 4];
        stdout
            .read_exact(&mut hdr)
            .await
            .context("读取 Native Host 4 字节长度头失败")?;
        let len = u32::from_ne_bytes(hdr) as usize;
        if len == 0 || len > 1024 * 1024 {
            bail!("Native Host 返回非法帧长度: {len}");
        }
        let mut body = vec![0u8; len];
        stdout
            .read_exact(&mut body)
            .await
            .context("读取 Native Host 帧负载失败")?;
        let _ = child.wait().await;

        let val: Value = serde_json::from_slice(&body)?;
        Ok::<Value, anyhow::Error>(val)
    };

    tokio::time::timeout(Duration::from_secs(3), fut)
        .await
        .context("请求 Gemini Bridge Native Host 超时 (3s)")?
}

/// 离线直接读取 `state_dir()/projects.json` 中的已登记工作区清单。
pub fn read_workspaces_from_disk(state_dir: &Path) -> Vec<GeminiBridgeWorkspaceItem> {
    let path = state_dir.join("projects.json");
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    parse_projects_json_str(&raw)
}

pub fn parse_projects_json_str(raw: &str) -> Vec<GeminiBridgeWorkspaceItem> {
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    let default_id = val.get("default").and_then(Value::as_str).unwrap_or("");
    let mut items = Vec::new();
    if let Some(projects) = val.get("projects").and_then(Value::as_object) {
        for (id, entry) in projects {
            if let Some(root) = entry.get("root").and_then(Value::as_str) {
                items.push(GeminiBridgeWorkspaceItem {
                    id: id.clone(),
                    path: root.to_string(),
                    is_default: id == default_id,
                });
            }
        }
    }
    items.sort_by(|a, b| b.is_default.cmp(&a.is_default).then_with(|| a.id.cmp(&b.id)));
    items
}

/// 批准浏览器端弹出的 Gemini 配对码（等价于 `gemini-bridge approve <code>`）。
pub async fn approve_pairing_code(agy_data_dir: &Path, raw_code: &str) -> Result<String> {
    let code = raw_code.trim();
    if code.is_empty() {
        bail!("请先粘贴 Gemini 网页弹出的配对码");
    }
    if code.chars().any(|c| c.is_control() || c.is_whitespace()) {
        bail!("配对码格式无效（不应包含空格或控制字符）");
    }
    let cli = detect_gemini_bridge_cli()
        .ok_or_else(|| anyhow!("未安装 gemini-bridge 本机服务，请先点击一键安装/修复"))?;

    let mut cmd = Command::new(&cli);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.env("PATH", build_enriched_path(agy_data_dir))
        .arg("approve")
        .arg(code)
        .stdin(Stdio::null());

    let out = tokio::time::timeout(Duration::from_secs(10), cmd.output())
        .await
        .context("执行配对批准命令超时")?
        .with_context(|| format!("调用 {} approve 失败", cli.display()))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        bail!("批准配对码失败: {detail}");
    }
    Ok("已成功批准本机 Gemini Bridge 配对！请回到隔离浏览器继续完成绑定并刷新页面".to_string())
}

/// 在线（零停机 Native Messaging）或离线（CLI）自适应登记本地受控项目目录。
pub async fn add_bridge_workspace(
    agy_data_dir: &Path,
    folder_path: &Path,
    custom_name: Option<&str>,
    make_default: bool,
) -> Result<String> {
    let trimmed_str = folder_path.to_string_lossy().trim().to_string();
    if trimmed_str.is_empty() {
        bail!("项目目录路径不能为空");
    }
    let expanded = if let Some(rest) = trimmed_str.strip_prefix("~/") {
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(rest)
    } else {
        PathBuf::from(&trimmed_str)
    };
    if !expanded.is_dir() {
        bail!("指定的本地项目目录不存在: {}", expanded.display());
    }
    let abs_dir = std::fs::canonicalize(&expanded).unwrap_or(expanded);
    let abs_str = abs_dir
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .to_string();

    // 1) 若服务在线，优先走 Native Host v1 热添加（不中断当前 Quick Tunnel 会话）
    let mut req = json!({
        "v": 1,
        "op": "projects.add",
        "path": abs_str,
        "makeDefault": make_default,
    });
    if let Some(name) = custom_name.map(str::trim).filter(|s| !s.is_empty()) {
        req["name"] = json!(name);
    }
    if let Ok(reply) = call_native_host_v1(req).await {
        if reply.get("ok").and_then(Value::as_bool) == Some(true) {
            return Ok(format!("已在线登记受控项目目录: {abs_str}"));
        }
        let err_code = reply
            .pointer("/error/code")
            .and_then(Value::as_str)
            .unwrap_or("");
        if err_code != "unavailable" {
            let err_msg = reply
                .pointer("/error/message")
                .and_then(Value::as_str)
                .unwrap_or("Native Host 拒绝添加该目录");
            bail!("登记项目目录失败: {err_msg}");
        }
    }

    // 2) 服务离线：调用 CLI 写入 projects.json
    let cli = detect_gemini_bridge_cli()
        .ok_or_else(|| anyhow!("未安装 gemini-bridge 本机服务，请先点击一键安装/修复"))?;
    let mut cmd = Command::new(&cli);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.env("PATH", build_enriched_path(agy_data_dir))
        .arg("add")
        .arg("--replace");
    if make_default {
        cmd.arg("--default");
    }
    if let Some(name) = custom_name.map(str::trim).filter(|s| !s.is_empty()) {
        cmd.arg("--name").arg(name);
    }
    cmd.arg(&abs_str).stdin(Stdio::null());

    let out = cmd.output().await.context("调用 gemini-bridge add 失败")?;
    if !out.status.success() {
        let detail = String::from_utf8_lossy(&out.stderr).trim().to_string();
        bail!("登记项目目录失败: {detail}");
    }
    let id = String::from_utf8_lossy(&out.stdout).trim().to_string();
    Ok(format!("已登记受控项目 [{id}] -> {abs_str}"))
}

/// 在线或离线自适应移除已登记的本地项目目录。
pub async fn remove_bridge_workspace(agy_data_dir: &Path, project_id: &str) -> Result<String> {
    let pid = project_id.trim();
    if pid.is_empty() {
        bail!("项目 ID 不能为空");
    }

    let req = json!({
        "v": 1,
        "op": "projects.remove",
        "projectId": pid,
    });
    if let Ok(reply) = call_native_host_v1(req).await {
        if reply.get("ok").and_then(Value::as_bool) == Some(true) {
            return Ok(format!("已在线移除项目授权: {pid}"));
        }
        let err_code = reply
            .pointer("/error/code")
            .and_then(Value::as_str)
            .unwrap_or("");
        if err_code != "unavailable" {
            let err_msg = reply
                .pointer("/error/message")
                .and_then(Value::as_str)
                .unwrap_or("移除失败");
            bail!("移除项目失败: {err_msg}");
        }
    }

    let cli = detect_gemini_bridge_cli()
        .ok_or_else(|| anyhow!("未安装 gemini-bridge 本机服务"))?;
    let mut cmd = Command::new(&cli);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.env("PATH", build_enriched_path(agy_data_dir))
        .arg("remove")
        .arg(pid)
        .stdin(Stdio::null());

    let out = cmd.output().await.context("调用 gemini-bridge remove 失败")?;
    if !out.status.success() {
        let detail = String::from_utf8_lossy(&out.stderr).trim().to_string();
        bail!("移除项目失败: {detail}");
    }
    Ok(format!("已移除受控项目: {pid}"))
}

/// 一键自动安装或修复缺失的 `Gemini-Bridge` 仓库/扩展构建/Native Host 注册（按需补齐 `cloudflared`）。
pub async fn install_or_repair_components(
    agy_data_dir: &Path,
    proxy_url_opt: Option<&str>,
    need_cloudflared: bool,
    github_download_mirror: &str,
) -> Result<String> {
    std::fs::create_dir_all(agy_data_dir)?;
    let bin_dir = dirs::home_dir()
        .map(|h| h.join(".local").join("bin"))
        .unwrap_or_else(|| agy_data_dir.join("bin"));
    std::fs::create_dir_all(&bin_dir)?;

    // 1. 仅在 Cloudflare 模式下按需安装 cloudflared（自定义反代模式零依赖）
    if need_cloudflared && detect_cloudflared(agy_data_dir).is_none() {
        install_cloudflared_binary(&bin_dir, proxy_url_opt, github_download_mirror).await?;
    }

    // 2. 克隆或免 Git 下载 ~/.agy-route/gemini-bridge-repo
    let repo_dir = agy_data_dir.join("gemini-bridge-repo");
    if !repo_dir.join("extension").join("build.mjs").is_file() {
        clone_or_download_gemini_bridge_repo(
            &repo_dir,
            agy_data_dir,
            proxy_url_opt,
            github_download_mirror,
        )
        .await?;
    }

    // 3. 自动探测或 Windows 免安装补齐 Node.js，构建 Firefox 未打包扩展并修补 strict_min_version -> "128.0"
    let node_exe = ensure_node_executable(agy_data_dir, proxy_url_opt, github_download_mirror).await?;
    let mut node_cmd = Command::new(&node_exe);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        node_cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let node_out = node_cmd
        .current_dir(&repo_dir)
        .env("PATH", build_enriched_path(agy_data_dir))
        .args(["extension/build.mjs", "--target=firefox"])
        .stdin(Stdio::null())
        .output()
        .await
        .with_context(|| format!("调用 {} 构建 Gemini-Bridge Firefox 扩展失败", node_exe.display()))?;
    if !node_out.status.success() {
        let stderr = String::from_utf8_lossy(&node_out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&node_out.stdout).trim().to_string();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        bail!("构建 Firefox 扩展失败: {detail}");
    }

    let mf_path = repo_dir.join("dist").join("firefox").join("manifest.json");
    if mf_path.is_file()
        && let Ok(raw) = std::fs::read_to_string(&mf_path)
        && let Ok(mut parsed) = serde_json::from_str::<Value>(&raw)
    {
        if let Some(gecko) = parsed
            .pointer_mut("/browser_specific_settings/gecko")
            .and_then(Value::as_object_mut)
        {
            gecko.insert("strict_min_version".into(), json!("128.0"));
            let _ = std::fs::write(&mf_path, serde_json::to_string_pretty(&parsed)? + "\n");
        }
    }

    // 4. 运行安装脚本注册本机 Python 服务与 Native Messaging Host
    #[cfg(not(windows))]
    {
        let mut sh_cmd = Command::new("bash");
        sh_cmd
            .current_dir(&repo_dir)
            .env("PATH", build_enriched_path(agy_data_dir))
            .arg("scripts/install.sh")
            .stdin(Stdio::null());
        if let Some(p) = proxy_url_opt.map(str::trim).filter(|s| !s.is_empty()) {
            let full_p = if p.contains("://") {
                p.to_string()
            } else {
                format!("http://{p}")
            };
            sh_cmd.env("HTTPS_PROXY", &full_p).env("HTTP_PROXY", &full_p);
        }
        let out = sh_cmd
            .output()
            .await
            .context("执行 scripts/install.sh 失败")?;
        if !out.status.success() {
            bail!(
                "安装 Gemini-Bridge 本机服务失败: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
    }
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut ps_cmd = Command::new("powershell.exe");
        ps_cmd
            .creation_flags(CREATE_NO_WINDOW)
            .current_dir(&repo_dir)
            .env("PATH", build_enriched_path(agy_data_dir))
            .env("NODE_USE_ENV_PROXY", "1")
            .args([
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
                r".\scripts\install.ps1",
            ])
            .stdin(Stdio::null());
        if let Some(p) = proxy_url_opt.map(str::trim).filter(|s| !s.is_empty()) {
            let full_p = if p.contains("://") {
                p.to_string()
            } else {
                format!("http://{p}")
            };
            ps_cmd
                .env("HTTPS_PROXY", &full_p)
                .env("HTTP_PROXY", &full_p)
                .env("ALL_PROXY", &full_p)
                .env("https_proxy", &full_p)
                .env("http_proxy", &full_p)
                .env("all_proxy", &full_p);
        }
        let out = ps_cmd
            .output()
            .await
            .context("执行 scripts/install.ps1 失败")?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let detail = if !stderr.is_empty() { stderr } else { stdout };
            bail!("安装 Gemini-Bridge Windows 服务失败: {detail}");
        }
    }

    // 5. 若当前尚未登记任何项目，自动初始化一个隔离沙盒测试目录
    let state_dir = resolve_gemini_bridge_state_dir();
    if read_workspaces_from_disk(&state_dir).is_empty()
        && let Some(home) = dirs::home_dir()
    {
        let sandbox = home.join("Code").join("gemini-bridge-sandbox");
        let _ = std::fs::create_dir_all(&sandbox);
        let readme = sandbox.join("README.md");
        if !readme.exists() {
            let _ = std::fs::write(
                &readme,
                "# Gemini Bridge 隔离测试沙盒\n\n由 `agy-route` 自动初始化的默认安全验证工作区。\n",
            );
        }
        let _ = add_bridge_workspace(agy_data_dir, &sandbox, Some("gemini-bridge-sandbox"), true).await;
    }

    Ok(if need_cloudflared {
        "Gemini Bridge 服务、Firefox 隔离扩展、Native Host 与 cloudflared 已全部就绪！".to_string()
    } else {
        "Gemini Bridge 服务、Firefox 隔离扩展与 Native Host 已就绪（自定义反代模式无需 cloudflared）！"
            .to_string()
    })
}

#[allow(unused_variables)]
async fn install_cloudflared_binary(
    dest_dir: &Path,
    proxy_url_opt: Option<&str>,
    github_download_mirror: &str,
) -> Result<PathBuf> {
    let proxy_list: Vec<crate::bridge::probe::ProxyTarget> = proxy_url_opt
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(crate::bridge::probe::ProxyTarget::from_hop_setting)
        .filter(|t| !matches!(t, crate::bridge::probe::ProxyTarget::Direct))
        .into_iter()
        .collect();

    #[cfg(target_os = "macos")]
    {
        let asset = if std::env::consts::ARCH == "aarch64" {
            "cloudflared-darwin-arm64.tgz"
        } else {
            "cloudflared-darwin-amd64.tgz"
        };
        let url = format!(
            "https://github.com/cloudflare/cloudflared/releases/latest/download/{asset}"
        );
        let (bytes, _ch) = crate::core::updater::download_bytes_with_mirror_fallback(
            &url,
            github_download_mirror,
            &proxy_list,
            "agy-route/1.3",
            1024 * 1024,
        )
        .await
        .context("下载 cloudflared 官方压缩包失败")?;
        let tmp_tgz = dest_dir.join("cloudflared-dl.tgz");
        std::fs::write(&tmp_tgz, &bytes)?;
        let status = Command::new("/usr/bin/tar")
            .arg("-xzf")
            .arg(&tmp_tgz)
            .arg("-C")
            .arg(dest_dir)
            .arg("cloudflared")
            .status()
            .await
            .context("解压 cloudflared.tgz 失败")?;
        let _ = std::fs::remove_file(&tmp_tgz);
        if !status.success() {
            bail!("tar 解压 cloudflared 返回非零退出码");
        }
        let target = dest_dir.join("cloudflared");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755));
        }
        let _ = Command::new("/usr/bin/xattr")
            .arg("-cr")
            .arg(&target)
            .output()
            .await;
        return Ok(target);
    }

    #[cfg(windows)]
    {
        let url = "https://github.com/cloudflare/cloudflared/releases/latest/download/cloudflared-windows-amd64.exe";
        let (bytes, _ch) = crate::core::updater::download_bytes_with_mirror_fallback(
            url,
            github_download_mirror,
            &proxy_list,
            "agy-route/1.3",
            1024 * 1024,
        )
        .await
        .context("下载 cloudflared.exe 失败")?;
        let target = dest_dir.join("cloudflared.exe");
        std::fs::write(&target, &bytes)?;
        return Ok(target);
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = proxy_list;
        bail!("请先安装 cloudflared 到 PATH")
    }
}

struct SupervisorInner {
    child: Option<Child>,
    ssh_child: Option<Child>,
    active_mode: GeminiBridgeTunnelMode,
    active_port: Option<u16>,
    public_origin: Option<String>,
    logs: VecDeque<String>,
    last_error: Option<String>,
}

/// 由 `agy-route` 守护线程持有的 `gemini-bridge`（Cloudflare 隧道 / 自定义反代本地服务 + 可选本机 SSH 反向转发）托管器。
#[derive(Clone)]
pub struct GeminiBridgeSupervisor {
    inner: Arc<Mutex<SupervisorInner>>,
}

impl Default for GeminiBridgeSupervisor {
    fn default() -> Self {
        Self::new()
    }
}

impl GeminiBridgeSupervisor {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(SupervisorInner {
                child: None,
                ssh_child: None,
                active_mode: GeminiBridgeTunnelMode::CloudflareQuick,
                active_port: None,
                public_origin: None,
                logs: VecDeque::with_capacity(MAX_LOG_LINES),
                last_error: None,
            })),
        }
    }

    fn push_log(inner: &mut SupervisorInner, line: String) {
        if line.is_empty() {
            return;
        }
        if inner.logs.len() >= MAX_LOG_LINES {
            inner.logs.pop_front();
        }
        inner.logs.push_back(line);
    }

    /// 启动（或重启）受管 Gemini Bridge 服务：
    /// - `CloudflareQuick`：`gemini-bridge tunnel`（随机 `*.trycloudflare.com`）
    /// - `CloudflareNamed`：`gemini-bridge tunnel --origin ... --tunnel-token ...`
    /// - `CustomReverseProxy`：`gemini-bridge serve --origin ...`（零 `cloudflared` 依赖）+ 可选纯客户端 `ssh -N -R` 转发
    pub async fn start(
        &self,
        agy_data_dir: &Path,
        settings: &AppSettings,
        tunnel_proxy_addr: Option<&str>,
    ) -> Result<String> {
        self.stop().await;

        let cli = detect_gemini_bridge_cli().ok_or_else(|| {
            anyhow!("未检测到 gemini-bridge 本机服务，请先点击「一键安装 / 修复组件」")
        })?;

        let mode = settings.gemini_bridge_tunnel_mode;
        let port = if (1024..=65535).contains(&settings.gemini_bridge_port) {
            settings.gemini_bridge_port
        } else {
            DEFAULT_GEMINI_BRIDGE_PORT
        };
        let wait_secs = settings.gemini_bridge_approval_wait_secs.min(45);

        let mut fixed_origin: Option<String> = None;
        let mut named_token = String::new();
        let mut ssh_cfg: Option<(PathBuf, String, u16, u16, Option<PathBuf>)> = None;

        match mode {
            GeminiBridgeTunnelMode::CloudflareQuick => {
                if detect_cloudflared(agy_data_dir).is_none() {
                    bail!("未检测到 cloudflared 隧道客户端，请先点击「一键安装 / 修复组件」");
                }
            }
            GeminiBridgeTunnelMode::CloudflareNamed => {
                if detect_cloudflared(agy_data_dir).is_none() {
                    bail!("未检测到 cloudflared 隧道客户端，请先点击「一键安装 / 修复组件」");
                }
                let origin = normalize_public_origin(&settings.gemini_bridge_named_origin)?;
                let tok = settings.gemini_bridge_tunnel_token.trim().to_string();
                if tok.is_empty() {
                    bail!("CF 固定域名模式需要填写 Cloudflare Tunnel Token");
                }
                fixed_origin = Some(origin);
                named_token = tok;
            }
            GeminiBridgeTunnelMode::CustomReverseProxy => {
                let origin = normalize_public_origin(&settings.gemini_bridge_custom_origin)?;
                fixed_origin = Some(origin);
                if settings.gemini_bridge_ssh_tunnel_enabled {
                    let ssh_bin = detect_ssh_binary().ok_or_else(|| {
                        anyhow!("未检测到本机 OpenSSH 客户端 (ssh)，请安装 OpenSSH 或关闭本机 SSH 隧道托管改用外部转发")
                    })?;
                    let target = validate_ssh_target(&settings.gemini_bridge_ssh_target)?;
                    let ssh_port = if settings.gemini_bridge_ssh_port == 0 {
                        DEFAULT_GEMINI_BRIDGE_SSH_PORT
                    } else {
                        settings.gemini_bridge_ssh_port
                    };
                    let remote_port = if (1024..=65535).contains(&settings.gemini_bridge_ssh_remote_port) {
                        settings.gemini_bridge_ssh_remote_port
                    } else {
                        bail!("VPS 远端回环端口需在 1024~65535 范围内");
                    };
                    let key_opt = {
                        let raw_k = settings.gemini_bridge_ssh_identity_file.trim();
                        if raw_k.is_empty() {
                            None
                        } else {
                            let p = if let Some(rest) = raw_k.strip_prefix("~/") {
                                dirs::home_dir()
                                    .unwrap_or_else(|| PathBuf::from("."))
                                    .join(rest)
                            } else {
                                PathBuf::from(raw_k)
                            };
                            if !p.is_file() {
                                bail!("指定的 SSH 私钥文件不存在: {}", p.display());
                            }
                            Some(p)
                        }
                    };
                    ssh_cfg = Some((ssh_bin, target, ssh_port, remote_port, key_opt));
                }
            }
        }

        let mut cmd = Command::new(&cli);
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        cmd.env("PATH", build_enriched_path(agy_data_dir))
            .env("PYTHONUNBUFFERED", "1");

        match mode {
            GeminiBridgeTunnelMode::CloudflareQuick => {
                cmd.arg("tunnel")
                    .arg("--port")
                    .arg(port.to_string())
                    .arg("--approval-wait")
                    .arg(wait_secs.to_string());
            }
            GeminiBridgeTunnelMode::CloudflareNamed => {
                cmd.arg("tunnel")
                    .arg("--port")
                    .arg(port.to_string())
                    .arg("--approval-wait")
                    .arg(wait_secs.to_string())
                    .arg("--origin")
                    .arg(fixed_origin.as_deref().unwrap_or_default())
                    .arg("--tunnel-token")
                    .arg(&named_token);
            }
            GeminiBridgeTunnelMode::CustomReverseProxy => {
                cmd.arg("serve")
                    .arg("--port")
                    .arg(port.to_string())
                    .arg("--approval-wait")
                    .arg(wait_secs.to_string())
                    .arg("--origin")
                    .arg(fixed_origin.as_deref().unwrap_or_default());
            }
        }

        if mode.requires_cloudflared()
            && settings.gemini_bridge_use_proxy_for_tunnel
            && let Some(raw_p) = tunnel_proxy_addr.map(str::trim).filter(|s| !s.is_empty())
        {
            let proxy_http = if raw_p.contains("://") {
                raw_p.to_string()
            } else {
                format!("http://{raw_p}")
            };
            cmd.env("HTTPS_PROXY", &proxy_http)
                .env("HTTP_PROXY", &proxy_http)
                .env("NO_PROXY", "127.0.0.1,localhost,::1")
                .env("no_proxy", "127.0.0.1,localhost,::1");
        } else {
            for k in ["HTTPS_PROXY", "HTTP_PROXY", "ALL_PROXY", "https_proxy", "http_proxy", "all_proxy"] {
                cmd.env_remove(k);
            }
        }

        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = cmd.spawn().with_context(|| {
            format!(
                "启动 {} {} 失败",
                cli.display(),
                if mode.requires_cloudflared() { "tunnel" } else { "serve" }
            )
        })?;

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        {
            let mut guard = self.inner.lock().await;
            guard.logs.clear();
            guard.last_error = None;
            guard.active_mode = mode;
            guard.active_port = Some(port);
            guard.public_origin = fixed_origin.clone();
            let start_banner = match mode {
                GeminiBridgeTunnelMode::CloudflareQuick => format!(
                    "[agy-route] 正在启动 Cloudflare 临时隧道 (127.0.0.1:{port}, 审批等待 {wait_secs}s)..."
                ),
                GeminiBridgeTunnelMode::CloudflareNamed => format!(
                    "[agy-route] 正在启动 Cloudflare 固定域名隧道 ({} -> 127.0.0.1:{port}, 审批等待 {wait_secs}s)...",
                    fixed_origin.as_deref().unwrap_or("-")
                ),
                GeminiBridgeTunnelMode::CustomReverseProxy => format!(
                    "[agy-route] 正在启动自定义反代本地服务 (127.0.0.1:{port}, Origin={}, 审批等待 {wait_secs}s)...",
                    fixed_origin.as_deref().unwrap_or("-")
                ),
            };
            Self::push_log(&mut guard, start_banner);
            guard.child = Some(child);
        }

        if let Some(out) = stdout {
            let inner_clone = self.inner.clone();
            let tok_clone = named_token.clone();
            let parse_quick = mode == GeminiBridgeTunnelMode::CloudflareQuick;
            tokio::spawn(async move {
                let mut lines = BufReader::new(out).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let clean = redact_sensitive_log(&line, &tok_clone);
                    let found_origin = if parse_quick {
                        extract_quick_tunnel_origin(&clean)
                    } else {
                        None
                    };
                    let mut g = inner_clone.lock().await;
                    if let Some(orig) = found_origin {
                        g.public_origin = Some(orig);
                    }
                    Self::push_log(&mut g, clean);
                }
            });
        }

        if let Some(err) = stderr {
            let inner_clone = self.inner.clone();
            let tok_clone = named_token;
            let parse_quick = mode == GeminiBridgeTunnelMode::CloudflareQuick;
            tokio::spawn(async move {
                let mut lines = BufReader::new(err).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let clean = redact_sensitive_log(&line, &tok_clone);
                    let found_origin = if parse_quick {
                        extract_quick_tunnel_origin(&clean)
                    } else {
                        None
                    };
                    let mut g = inner_clone.lock().await;
                    if let Some(orig) = found_origin {
                        g.public_origin = Some(orig);
                    }
                    if clean.to_ascii_lowercase().contains("error")
                        || clean.starts_with("gemini-bridge:")
                    {
                        g.last_error = Some(clean.clone());
                    }
                    Self::push_log(&mut g, clean);
                }
            });
        }

        if mode == GeminiBridgeTunnelMode::CustomReverseProxy {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
            let mut local_ready = false;
            loop {
                tokio::time::sleep(Duration::from_millis(250)).await;
                {
                    let mut g = self.inner.lock().await;
                    if let Some(ref mut ch) = g.child
                        && let Ok(Some(status)) = ch.try_wait()
                    {
                        let err_tail = g
                            .last_error
                            .clone()
                            .or_else(|| g.logs.back().cloned())
                            .unwrap_or_else(|| format!("进程提前退出 ({status})"));
                        g.child = None;
                        g.active_port = None;
                        g.public_origin = None;
                        g.last_error = Some(err_tail.clone());
                        bail!("Gemini Bridge 本地服务启动失败: {err_tail}");
                    }
                }
                if tokio::time::timeout(
                    Duration::from_millis(200),
                    tokio::net::TcpStream::connect(("127.0.0.1", port)),
                )
                .await
                .is_ok_and(|r| r.is_ok())
                {
                    local_ready = true;
                    break;
                }
                if tokio::time::Instant::now() >= deadline {
                    break;
                }
            }

            if let Some((ssh_bin, target, ssh_port, remote_port, key_opt)) = ssh_cfg {
                let mut scmd = Command::new(&ssh_bin);
                #[cfg(windows)]
                {
                    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                    scmd.creation_flags(CREATE_NO_WINDOW);
                }
                scmd.args([
                    "-N",
                    "-T",
                    "-o",
                    "ExitOnForwardFailure=yes",
                    "-o",
                    "BatchMode=yes",
                    "-o",
                    "ServerAliveInterval=30",
                    "-o",
                    "ServerAliveCountMax=3",
                    "-o",
                    "ConnectTimeout=10",
                ])
                .arg("-p")
                .arg(ssh_port.to_string());
                if let Some(key_path) = key_opt {
                    scmd.arg("-i").arg(key_path);
                }
                scmd.arg("-R")
                    .arg(format!("127.0.0.1:{remote_port}:127.0.0.1:{port}"))
                    .arg("--")
                    .arg(&target)
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped());

                let mut ssh_child = match scmd.spawn() {
                    Ok(c) => c,
                    Err(e) => {
                        self.stop().await;
                        bail!("启动本机 SSH 反向隧道失败: {e}");
                    }
                };
                let s_out = ssh_child.stdout.take();
                let s_err = ssh_child.stderr.take();
                {
                    let mut g = self.inner.lock().await;
                    Self::push_log(
                        &mut g,
                        format!(
                            "[ssh] 正在建立纯客户端反向转发 {target}:{ssh_port} (VPS 127.0.0.1:{remote_port} -> 本机 127.0.0.1:{port})..."
                        ),
                    );
                    g.ssh_child = Some(ssh_child);
                }
                if let Some(out) = s_out {
                    let inner_clone = self.inner.clone();
                    tokio::spawn(async move {
                        let mut lines = BufReader::new(out).lines();
                        while let Ok(Some(line)) = lines.next_line().await {
                            let clean = line.trim_end();
                            if !clean.is_empty() {
                                let mut g = inner_clone.lock().await;
                                Self::push_log(&mut g, format!("[ssh] {clean}"));
                            }
                        }
                    });
                }
                if let Some(err) = s_err {
                    let inner_clone = self.inner.clone();
                    tokio::spawn(async move {
                        let mut lines = BufReader::new(err).lines();
                        while let Ok(Some(line)) = lines.next_line().await {
                            let clean = line.trim_end();
                            if !clean.is_empty() {
                                let mut g = inner_clone.lock().await;
                                g.last_error = Some(format!("[ssh] {clean}"));
                                Self::push_log(&mut g, format!("[ssh] {clean}"));
                            }
                        }
                    });
                }

                let ssh_deadline = tokio::time::Instant::now() + Duration::from_millis(1500);
                while tokio::time::Instant::now() < ssh_deadline {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    let exited = {
                        let mut g = self.inner.lock().await;
                        if let Some(ref mut sc) = g.ssh_child
                            && let Ok(Some(st)) = sc.try_wait()
                        {
                            let detail = g
                                .last_error
                                .clone()
                                .or_else(|| g.logs.back().cloned())
                                .unwrap_or_else(|| format!("SSH 退出 ({st})"));
                            g.ssh_child = None;
                            Some(detail)
                        } else {
                            None
                        }
                    };
                    if let Some(detail) = exited {
                        self.stop().await;
                        bail!(
                            "本机 SSH 反向隧道连接失败（请确认已配置免密公钥且远端端口 127.0.0.1:{remote_port} 未被占用）: {detail}"
                        );
                    }
                }
                let mcp = format!("{}/mcp", fixed_origin.as_deref().unwrap_or(""));
                return Ok(format!(
                    "本地 MCP 服务 (:{} {}) 与 SSH 反向转发已就绪，公网地址: {mcp}",
                    port,
                    if local_ready { "已监听" } else { "启动中" }
                ));
            }

            let mcp = format!("{}/mcp", fixed_origin.as_deref().unwrap_or(""));
            return Ok(if local_ready {
                format!("本地 MCP 服务已就绪 (127.0.0.1:{port})，请通过自建反代访问: {mcp}")
            } else {
                format!("本地 MCP 服务正在后台启动 (127.0.0.1:{port})，固定地址: {mcp}")
            });
        }

        // CloudflareQuick / CloudflareNamed：等待最多 25 秒让本地监听与公网 Origin 就绪
        let deadline = tokio::time::Instant::now() + Duration::from_secs(25);
        loop {
            tokio::time::sleep(Duration::from_millis(350)).await;
            let mut g = self.inner.lock().await;
            if let Some(ref mut ch) = g.child
                && let Ok(Some(status)) = ch.try_wait()
            {
                let err_tail = g
                    .last_error
                    .clone()
                    .or_else(|| g.logs.back().cloned())
                    .unwrap_or_else(|| format!("进程提前退出 ({status})"));
                g.child = None;
                g.active_port = None;
                g.public_origin = None;
                g.last_error = Some(err_tail.clone());
                bail!("Gemini Bridge 隧道启动失败: {err_tail}");
            }
            if let Some(ref origin) = g.public_origin {
                let ready = if mode == GeminiBridgeTunnelMode::CloudflareNamed {
                    tokio::time::timeout(
                        Duration::from_millis(180),
                        tokio::net::TcpStream::connect(("127.0.0.1", port)),
                    )
                    .await
                    .is_ok_and(|r| r.is_ok())
                } else {
                    true
                };
                if ready {
                    let mcp = format!("{origin}/mcp");
                    return Ok(format!("Gemini Bridge 隧道已就绪: {mcp}"));
                }
            }
            if tokio::time::Instant::now() >= deadline {
                return Ok(format!(
                    "Gemini Bridge 已在后台启动 (127.0.0.1:{port})，正在等待隧道连接就绪…"
                ));
            }
        }
    }

    /// 优雅停止受管服务（同步停止可能运行的本机 SSH 反向转发进程）。
    pub async fn stop(&self) {
        let (child_opt, ssh_opt) = {
            let mut g = self.inner.lock().await;
            g.active_port = None;
            g.public_origin = None;
            (g.child.take(), g.ssh_child.take())
        };
        if let Some(mut ssh_ch) = ssh_opt {
            let _ = ssh_ch.kill().await;
            let _ = ssh_ch.wait().await;
            let mut g = self.inner.lock().await;
            Self::push_log(&mut g, "[ssh] 本机 SSH 反向转发已停止".into());
        }
        if let Some(mut child) = child_opt {
            #[cfg(unix)]
            if let Some(pid) = child.id() {
                unsafe {
                    libc_sigterm(pid as i32);
                }
                if tokio::time::timeout(Duration::from_secs(4), child.wait())
                    .await
                    .is_ok()
                {
                    let mut g = self.inner.lock().await;
                    Self::push_log(&mut g, "[agy-route] Gemini Bridge 服务已停止".into());
                    return;
                }
            }
            let _ = child.kill().await;
            let _ = child.wait().await;
            let mut g = self.inner.lock().await;
            Self::push_log(&mut g, "[agy-route] Gemini Bridge 服务已停止".into());
        }
    }

    /// 采集四大组件安装状态 + 实时在线服务状态 + 工作区目录清单。
    pub async fn snapshot(&self, agy_data_dir: &Path) -> GeminiBridgeSnapshot {
        let state_dir = resolve_gemini_bridge_state_dir();
        let cli = detect_gemini_bridge_cli();
        let mf_path = expected_native_manifest_path();
        let addon = detect_firefox_addon_dir(agy_data_dir);
        let cf = detect_cloudflared(agy_data_dir);
        let ssh_bin = detect_ssh_binary();

        let (
            managed_alive,
            ssh_alive,
            active_mode,
            mut active_port,
            mut public_origin,
            recent_logs,
            last_error,
        ) = {
            let mut g = self.inner.lock().await;
            let mut alive = false;
            if let Some(ref mut ch) = g.child {
                match ch.try_wait() {
                    Ok(Some(code)) => {
                        let msg = format!("[agy-route] 服务进程已退出 ({code})");
                        Self::push_log(&mut g, msg);
                        g.child = None;
                        g.active_port = None;
                        g.public_origin = None;
                    }
                    Ok(None) => alive = true,
                    Err(_) => {
                        g.child = None;
                    }
                }
            }
            let mut s_alive = false;
            if let Some(ref mut sc) = g.ssh_child {
                match sc.try_wait() {
                    Ok(Some(code)) => {
                        let msg = format!("[ssh] 本机 SSH 反向转发已退出 ({code})");
                        Self::push_log(&mut g, msg);
                        g.ssh_child = None;
                    }
                    Ok(None) => s_alive = true,
                    Err(_) => {
                        g.ssh_child = None;
                    }
                }
            }
            (
                alive,
                s_alive,
                g.active_mode,
                g.active_port,
                g.public_origin.clone(),
                g.logs.iter().cloned().collect::<Vec<_>>(),
                g.last_error.clone(),
            )
        };

        let mut service_running = managed_alive;
        let mut paired_connections = 0usize;
        let mut pending_approvals = 0usize;
        let mut workspaces = Vec::new();

        // 若 Native Host 已安装，调一次轻量 `dashboard.get` 读取权威运行态（兼容外部终端启动的实例）
        if cli.is_some()
            && let Ok(reply) = call_native_host_v1(json!({ "v": 1, "op": "dashboard.get" })).await
            && reply.get("ok").and_then(Value::as_bool) == Some(true)
            && let Some(data) = reply.get("data")
        {
            if data
                .pointer("/service/state")
                .and_then(Value::as_str)
                .is_some_and(|s| s == "ready")
            {
                service_running = true;
                if let Some(p) = data.pointer("/service/port").and_then(Value::as_u64) {
                    active_port = Some(p as u16);
                }
                if let Some(orig) = data
                    .pointer("/service/origin")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    public_origin = Some(orig.to_string());
                }
            }
            paired_connections = data
                .get("connections")
                .and_then(Value::as_array)
                .map(|a| a.len())
                .unwrap_or(0);
            pending_approvals = data
                .get("pendingCount")
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize;

            if let Some(projs) = data.get("projects").and_then(Value::as_array) {
                for item in projs {
                    if let (Some(id), Some(p)) = (
                        item.get("id").and_then(Value::as_str),
                        item.get("path").and_then(Value::as_str),
                    ) {
                        workspaces.push(GeminiBridgeWorkspaceItem {
                            id: id.to_string(),
                            path: p.to_string(),
                            is_default: item
                                .get("isDefault")
                                .and_then(Value::as_bool)
                                .unwrap_or(false),
                        });
                    }
                }
            }
        }

        if workspaces.is_empty() {
            workspaces = read_workspaces_from_disk(&state_dir);
        }

        let mcp_endpoint = public_origin.as_deref().and_then(format_mcp_endpoint);

        GeminiBridgeSnapshot {
            cli_available: cli.is_some(),
            cli_path: cli.map(|p| p.display().to_string()),
            native_manifest_installed: mf_path.is_file(),
            native_manifest_path: mf_path.display().to_string(),
            addon_available: addon.is_some(),
            addon_dir: addon.map(|p| p.display().to_string()),
            cloudflared_available: cf.is_some(),
            cloudflared_path: cf.map(|p| p.display().to_string()),
            ssh_available: ssh_bin.is_some(),
            ssh_path: ssh_bin.map(|p| p.display().to_string()),
            ssh_tunnel_running: ssh_alive,
            active_mode,
            state_dir: state_dir.display().to_string(),
            service_running,
            managed_by_agy_route: managed_alive,
            active_port,
            public_origin,
            mcp_endpoint,
            paired_connections,
            pending_approvals,
            workspaces,
            recent_logs,
            last_error,
        }
    }
}

#[cfg(unix)]
unsafe fn libc_sigterm(pid: i32) {
    unsafe extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    const SIGTERM: i32 = 15;
    let _ = unsafe { kill(pid, SIGTERM) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_tunnel_url_extraction_and_mcp_formatting_work() {
        let log = "2026-12-09T06:15:00Z INF |  https://quiet-river-4291.trycloudflare.com  |";
        let origin = extract_quick_tunnel_origin(log).unwrap();
        assert_eq!(origin, "https://quiet-river-4291.trycloudflare.com");
        assert_eq!(
            format_mcp_endpoint(&origin).as_deref(),
            Some("https://quiet-river-4291.trycloudflare.com/mcp")
        );
        assert_eq!(format_mcp_endpoint("http://127.0.0.1:47645"), None);
    }

    #[test]
    fn native_messaging_v1_frame_roundtrip_works() {
        let req = json!({ "v": 1, "op": "dashboard.get" });
        let frame = encode_native_frame(&req).unwrap();
        assert_eq!(frame.len(), 4 + serde_json::to_vec(&req).unwrap().len());
        let decoded = decode_native_frame(&frame).unwrap();
        assert_eq!(decoded, req);
    }

    #[test]
    fn projects_json_parser_sorts_default_first() {
        let raw = r#"{
            "default": "sandbox",
            "projects": {
                "alpha": {"root": "/tmp/alpha", "tasks": {}},
                "sandbox": {"root": "/Users/demo/Code/sandbox", "tasks": {}}
            }
        }"#;
        let items = parse_projects_json_str(raw);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].id, "sandbox");
        assert!(items[0].is_default);
        assert_eq!(items[1].id, "alpha");
        assert!(!items[1].is_default);
    }

    #[test]
    fn log_redactor_masks_named_tunnel_token() {
        let tok = "eyJhIjoiMTIzNDU2Nzg5MCIsInQiOiJhYmNkZWZnaCJ9";
        let line = format!("starting cloudflared --tunnel-token {tok} now");
        let redacted = redact_sensitive_log(&line, tok);
        assert!(!redacted.contains(tok));
        assert!(redacted.contains("[REDACTED_TUNNEL_TOKEN]"));
    }

    #[test]
    fn normalize_public_origin_handles_mcp_suffix_and_rejects_invalid_hosts() {
        assert_eq!(
            normalize_public_origin("https://mcp.example.com/mcp/").unwrap(),
            "https://mcp.example.com"
        );
        assert_eq!(
            normalize_public_origin("  https://bridge.my-domain.org/  ").unwrap(),
            "https://bridge.my-domain.org"
        );
        assert!(normalize_public_origin("http://mcp.example.com").is_err());
        assert!(normalize_public_origin("https://localhost:47645").is_err());
        assert!(normalize_public_origin("https://127.0.0.1").is_err());
        assert!(normalize_public_origin("https://1.2.3.4").is_err());
        assert!(normalize_public_origin("https://mcp.example.com/extra/path").is_err());
    }

    #[test]
    fn validate_ssh_target_blocks_option_injection() {
        assert_eq!(
            validate_ssh_target("user@vps.example.com").unwrap(),
            "user@vps.example.com"
        );
        assert_eq!(validate_ssh_target("my-vps-alias").unwrap(), "my-vps-alias");
        assert!(validate_ssh_target("-oProxyCommand=calc").is_err());
        assert!(validate_ssh_target("user@host extra").is_err());
        assert!(validate_ssh_target("   ").is_err());
    }

    #[test]
    fn reverse_proxy_templates_reflect_custom_settings() {
        let mut s = AppSettings::default();
        s.gemini_bridge_port = 47645;
        s.gemini_bridge_custom_origin = "https://mcp.demo.dev/mcp".to_string();
        s.gemini_bridge_ssh_target = "deploy@demo.dev".to_string();
        s.gemini_bridge_ssh_port = 2222;
        s.gemini_bridge_ssh_remote_port = 18888;
        let tpl = build_reverse_proxy_templates(&s);
        assert_eq!(tpl.host, "mcp.demo.dev");
        assert!(tpl.caddy.contains("mcp.demo.dev"));
        assert!(tpl.caddy.contains("reverse_proxy 127.0.0.1:18888"));
        assert!(tpl.nginx.contains("proxy_pass http://127.0.0.1:18888"));
        assert!(tpl.ssh_cmd.contains("-p 2222"));
        assert!(tpl.ssh_cmd.contains("-R 127.0.0.1:18888:127.0.0.1:47645 deploy@demo.dev"));
        assert!(tpl.frpc.contains("remotePort = 18888"));
    }
}
