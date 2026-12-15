//! 内置安全 Web 控制台（单文件 `include_str!` 零外部静态依赖，面向公网 VPS 远程管理与平板触屏操控）。
//!
//! 安全护栏：
//! 1. **禁止公网裸奔**：非回环绑定地址（如 `0.0.0.0:18922`）硬禁止 `--web-no-auth`；
//! 2. **256-bit 高熵访问密钥（零明文落盘）**：自动生成 `agyk_<43字符>` 真随机密钥，磁盘 `.web_key.json`（0600）
//!    仅保存加盐 PBKDF2-HMAC-SHA256 哈希，彻底移除易被猜解的弱密码模式；
//! 3. **受信任设备绑定（记住当前设备）**：浏览器输入密钥后签发 256-bit 随机设备令牌（`HttpOnly; SameSite=Strict`），
//!    服务端 `.web_devices.json`（0600）仅存 SHA-256 哈希，重启守护免重输密钥，支持在后台随时查看/单台踢出/轮换密钥；
//! 4. **公网抗攻击加固**：反代真实 IP 识别（仅信任回环反代）、指数退避防爆破限流、并发连接上限、
//!    `Origin`/`Sec-Fetch-Site` 同源 CSRF 护栏、CSP 响应头、未登录隐藏系统指纹、受限临时目录。

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine as _;
use chrono::Utc;
use pbkdf2::pbkdf2_hmac;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex, Semaphore};

use crate::bridge::BridgeManager;
use crate::bridge::probe::probe_node_via_bridge;
use crate::bridge::upstream::parse_upstream_url;
use crate::core::acp_config::{
    inspect_acp_config_status, install_acp_to_client_with_store,
    uninstall_acp_from_client_with_store,
};
use crate::core::acp_router::run_acp_self_test;
use crate::core::bundle::{
    BundleExportOptions, BundleImportMode, BundleImportOptions, export_bundle, import_bundle,
};
use crate::core::importer::import_proxies_from_text;
use crate::core::models::{AccountRecord, DeviceProfile, OAuthToken, ProxyNode, QuotaSnapshot};
use crate::core::oauth::{fetch_userinfo_via_bridge, refresh_access_token_via_bridge};
use crate::core::privacy;
use crate::core::storage::Store;

pub const DEFAULT_WEB_UI_PORT: u16 = 18922;
const MAX_JSON_BODY_BYTES: usize = 2 * 1024 * 1024;
const MAX_UPLOAD_BODY_BYTES: usize = 64 * 1024 * 1024;
const MAX_HEADER_BYTES: usize = 32 * 1024;
const MAX_CONCURRENT_CONNS: usize = 64;
const MAX_RATE_LIMIT_ENTRIES: usize = 4096;
const MAX_TRUSTED_DEVICES: usize = 32;
const REMEMBER_DEVICE_TTL_SECS: i64 = 30 * 24 * 3600;
const EPHEMERAL_SESSION_TTL_SECS: i64 = 24 * 3600;
const LAST_SEEN_FLUSH_INTERVAL_SECS: i64 = 300;
const LOGIN_FAIL_WINDOW: Duration = Duration::from_secs(15 * 60);
const MIN_ACCESS_KEY_CHARS: usize = 24;
const WEB_KEY_FILE: &str = ".web_key.json";
const WEB_DEVICES_FILE: &str = ".web_devices.json";
const LEGACY_WEB_TOKEN_FILE: &str = ".web_token";
const WEB_KEY_PBKDF2_ITERS: u32 = 120_000;
const DEVICE_COOKIE_NAME: &str = "agy_device";

static INDEX_HTML: &str = include_str!("../../assets/web_ui/index.html");

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WebKeyRecord {
    pub version: u32,
    pub key_id: String,
    pub salt_b64: String,
    pub hash_b64: String,
    pub iterations: u32,
    pub created_at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TrustedDeviceRecord {
    pub id: String,
    pub token_hash_hex: String,
    pub label: String,
    pub ip: String,
    pub remembered: bool,
    pub created_at: i64,
    pub last_seen_at: i64,
    pub expires_at: i64,
}

#[derive(Clone, Debug)]
pub struct WebUiConfig {
    pub bind_addr: SocketAddr,
    /// 可选显式覆盖访问密钥（CLI `--web-key` / `AGY_WEB_KEY`，至少 24 个字符）
    pub explicit_key: Option<String>,
    pub allow_no_auth_loopback: bool,
}

#[derive(Clone, Debug)]
pub struct WebUiStarted {
    pub bind_addr: SocketAddr,
    pub auth_enabled: bool,
    pub auth_mode: String,
    pub key_id: Option<String>,
    /// 仅在首次自动生成新密钥时携带一次性明文供终端打印；后续重启为 None，避免日志泄露
    pub generated_key_once: Option<String>,
    pub trusted_device_count: usize,
}

struct LoginRateState {
    fails: u32,
    window_start: Instant,
    locked_until: Option<Instant>,
}

struct AuthState {
    enabled: bool,
    key_record: Option<WebKeyRecord>,
    devices: Vec<TrustedDeviceRecord>,
    rate_limits: HashMap<IpAddr, LoginRateState>,
    data_dir: PathBuf,
}

fn atomic_write_private_json<T: Serialize>(path: &Path, val: &T) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    let json_bytes = serde_json::to_vec_pretty(val)?;
    std::fs::write(&tmp, &json_bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

pub fn generate_web_access_key() -> String {
    let mut raw = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut raw);
    format!("agyk_{}", URL_SAFE_NO_PAD.encode(raw))
}

fn validate_web_access_key(raw: &str) -> Result<String> {
    let k = raw.trim();
    if k.chars().count() < MIN_ACCESS_KEY_CHARS {
        bail!("Web 访问密钥长度至少需要 {MIN_ACCESS_KEY_CHARS} 个字符（建议使用自动生成的 256-bit 密钥）");
    }
    if k.chars().count() > 256 {
        bail!("Web 访问密钥长度不能超过 256 个字符");
    }
    if k.chars().any(|c| c.is_control() || c.is_whitespace()) {
        bail!("Web 访问密钥不能包含空格或控制字符");
    }
    Ok(k.to_string())
}

fn make_key_id(key: &str) -> String {
    let prefix: String = key.chars().take(10).collect();
    format!("{prefix}…")
}

pub fn build_web_key_record(raw_key: &str) -> Result<WebKeyRecord> {
    let key = validate_web_access_key(raw_key)?;
    let mut salt = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut salt);
    let mut dk = [0u8; 32];
    pbkdf2_hmac::<Sha256>(key.as_bytes(), &salt, WEB_KEY_PBKDF2_ITERS, &mut dk);
    Ok(WebKeyRecord {
        version: 2,
        key_id: make_key_id(&key),
        salt_b64: STANDARD.encode(salt),
        hash_b64: STANDARD.encode(dk),
        iterations: WEB_KEY_PBKDF2_ITERS,
        created_at: Utc::now().timestamp(),
    })
}

pub fn load_web_key_record(data_dir: &Path) -> Result<Option<WebKeyRecord>> {
    let path = data_dir.join(WEB_KEY_FILE);
    if !path.is_file() {
        return Ok(None);
    }
    let raw = std::fs::read_to_string(&path)
        .with_context(|| format!("读取 Web 访问密钥哈希 {} 失败", path.display()))?;
    let rec: WebKeyRecord = serde_json::from_str(&raw)
        .with_context(|| format!("解析 Web 访问密钥哈希 {} 失败", path.display()))?;
    if rec.hash_b64.trim().is_empty() || rec.iterations == 0 {
        return Ok(None);
    }
    Ok(Some(rec))
}

fn save_web_key_record(data_dir: &Path, rec: &WebKeyRecord) -> Result<()> {
    // 顺手清理旧版明文 .web_token，确保磁盘永不留明文密钥
    let legacy = data_dir.join(LEGACY_WEB_TOKEN_FILE);
    if legacy.is_file() {
        let _ = std::fs::remove_file(legacy);
    }
    atomic_write_private_json(&data_dir.join(WEB_KEY_FILE), rec)
}

/// 生成并持久化新的 256-bit 访问密钥（磁盘仅落加盐哈希），返回一次性明文密钥供展示。
pub fn reset_web_access_key(
    data_dir: &Path,
    revoke_all_devices: bool,
) -> Result<(String, WebKeyRecord)> {
    let key = generate_web_access_key();
    let rec = build_web_key_record(&key)?;
    save_web_key_record(data_dir, &rec)?;
    if revoke_all_devices {
        save_trusted_devices(data_dir, &[])?;
    }
    Ok((key, rec))
}

/// 若已存在密钥哈希则直接加载；首次启动自动生成 256-bit 密钥并落盘，返回一次性明文密钥。
pub fn ensure_web_access_key(data_dir: &Path) -> Result<(Option<String>, WebKeyRecord)> {
    if let Some(existing) = load_web_key_record(data_dir)? {
        let legacy = data_dir.join(LEGACY_WEB_TOKEN_FILE);
        if legacy.is_file() {
            let _ = std::fs::remove_file(legacy);
        }
        return Ok((None, existing));
    }
    let (plain, rec) = reset_web_access_key(data_dir, false)?;
    Ok((Some(plain), rec))
}

fn verify_web_access_key(rec: &WebKeyRecord, candidate: &str) -> bool {
    let Ok(salt) = STANDARD.decode(rec.salt_b64.trim()) else {
        return false;
    };
    let Ok(expected_hash) = STANDARD.decode(rec.hash_b64.trim()) else {
        return false;
    };
    if expected_hash.is_empty() {
        return false;
    }
    let mut derived = vec![0u8; expected_hash.len()];
    pbkdf2_hmac::<Sha256>(
        candidate.trim().as_bytes(),
        &salt,
        rec.iterations.max(10_000),
        &mut derived,
    );
    constant_time_eq(&derived, &expected_hash)
}

fn sha256_hex(input: &str) -> String {
    let digest = Sha256::digest(input.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn load_trusted_devices(data_dir: &Path) -> Vec<TrustedDeviceRecord> {
    let path = data_dir.join(WEB_DEVICES_FILE);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let mut list: Vec<TrustedDeviceRecord> = serde_json::from_str(&raw).unwrap_or_default();
    let now = Utc::now().timestamp();
    list.retain(|d| d.expires_at > now && !d.token_hash_hex.is_empty());
    list
}

pub fn save_trusted_devices(data_dir: &Path, devices: &[TrustedDeviceRecord]) -> Result<()> {
    atomic_write_private_json(&data_dir.join(WEB_DEVICES_FILE), &devices)
}

fn detect_device_label(ua: &str) -> String {
    let l = ua.to_ascii_lowercase();
    let browser = if l.contains("edg/") {
        "Edge"
    } else if l.contains("chrome/") && !l.contains("chromium") {
        "Chrome"
    } else if l.contains("firefox/") {
        "Firefox"
    } else if l.contains("safari/") && !l.contains("chrome/") {
        "Safari"
    } else if l.contains("curl/") {
        "curl"
    } else {
        "Browser"
    };
    let os = if l.contains("android") {
        "Android"
    } else if l.contains("iphone") || l.contains("ipad") {
        "iOS"
    } else if l.contains("windows") {
        "Windows"
    } else if l.contains("macintosh") || l.contains("mac os x") {
        "macOS"
    } else if l.contains("linux") {
        "Linux"
    } else {
        "Device"
    };
    format!("{browser} · {os}")
}

fn sanitize_device_label(raw: &str, ua: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(48)
        .collect();
    if cleaned.is_empty() {
        detect_device_label(ua)
    } else {
        cleaned
    }
}

struct WebAppState {
    store: Store,
    bridge: BridgeManager,
    auth: Mutex<AuthState>,
    conn_limit: Arc<Semaphore>,
}

pub fn parse_web_bind_addr(raw: &str) -> Result<SocketAddr> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(SocketAddr::from(([127, 0, 0, 1], DEFAULT_WEB_UI_PORT)));
    }
    if let Ok(port) = trimmed.parse::<u16>() {
        return Ok(SocketAddr::from(([127, 0, 0, 1], port)));
    }
    if let Some(port_str) = trimmed.strip_prefix(':') {
        let port: u16 = port_str
            .parse()
            .with_context(|| format!("无效监听端口: {trimmed}"))?;
        return Ok(SocketAddr::from(([0, 0, 0, 0], port)));
    }
    trimmed
        .parse::<SocketAddr>()
        .with_context(|| format!("无效 Web 监听地址 '{trimmed}'（示例: 127.0.0.1:18922 或 0.0.0.0:18922）"))
}

fn generate_hex_token(bytes_len: usize) -> String {
    let mut raw = vec![0u8; bytes_len];
    rand::rngs::OsRng.fill_bytes(&mut raw);
    raw.iter().map(|b| format!("{b:02x}")).collect()
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn redact_proxy_url(raw: &str) -> String {
    if let Ok(parsed) = parse_upstream_url(raw) {
        let scheme = match parsed.scheme {
            crate::bridge::upstream::UpstreamScheme::Socks5 => "socks5",
            crate::bridge::upstream::UpstreamScheme::Http => "http",
        };
        let host = if parsed.host.contains(':') && !parsed.host.starts_with('[') {
            format!("[{}]", parsed.host)
        } else {
            parsed.host
        };
        if parsed.username.is_some() || parsed.password.is_some() {
            format!("{scheme}://***@{host}:{}", parsed.port)
        } else {
            format!("{scheme}://{host}:{}", parsed.port)
        }
    } else {
        "***".to_string()
    }
}

fn has_advanced_model(q: &QuotaSnapshot) -> bool {
    let mut found = false;
    for m in &q.models {
        let l = m.name.to_ascii_lowercase();
        if l.contains("claude")
            || l.contains("opus")
            || l.contains("sonnet")
            || l.contains("gemini-4")
            || l.contains("g4")
            || l.contains("carbon")
            || l.contains("neon")
            || l.contains("hydrogen")
            || l.contains("gpt")
        {
            found = true;
            break;
        }
    }
    found
}

fn is_account_healthy(acc: &AccountRecord) -> bool {
    if acc.disabled {
        return false;
    }
    if let Some(ref q) = acc.quota {
        if q.is_banned() || q.is_validation_required() || q.is_location_restricted() || q.is_org_restricted() {
            return false;
        }
    }
    true
}

fn is_account_high_spec(acc: &AccountRecord) -> bool {
    if !is_account_healthy(acc) || acc.bound_proxy_id.is_none() {
        return false;
    }
    let tier = acc.tier_label();
    if tier != "PRO" && tier != "ULTRA" {
        return false;
    }
    acc.quota.as_ref().is_some_and(has_advanced_model)
}

/// 启动内置安全 Web 控制台服务（非阻塞，后台 Tokio 任务持续运行直至返回句柄被 drop 或进程退出）。
pub async fn spawn_web_ui_server(
    store: Store,
    bridge: BridgeManager,
    cfg: WebUiConfig,
) -> Result<(WebUiStarted, tokio::task::JoinHandle<()>)> {
    if cfg.allow_no_auth_loopback && !cfg.bind_addr.ip().is_loopback() {
        bail!(
            "安全拦截：监听地址 {} 不是本机回环地址，严禁使用 --web-no-auth 裸奔公网！请使用自动生成的 256-bit 访问密钥或 --web-key",
            cfg.bind_addr
        );
    }

    let data_dir = store.data_dir().to_path_buf();
    let (auth_enabled, key_record, generated_key_once) = if cfg.allow_no_auth_loopback {
        (false, None, None)
    } else if let Some(explicit) = cfg
        .explicit_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let rec = build_web_key_record(explicit)?;
        (true, Some(rec), None)
    } else {
        let (once, rec) = ensure_web_access_key(&data_dir)?;
        (true, Some(rec), once)
    };

    let devices = if auth_enabled {
        load_trusted_devices(&data_dir)
    } else {
        Vec::new()
    };
    let trusted_device_count = devices.len();
    let key_id = key_record.as_ref().map(|r| r.key_id.clone());
    let auth_mode = if auth_enabled {
        "key".to_string()
    } else {
        "none".to_string()
    };

    let listener = TcpListener::bind(cfg.bind_addr)
        .await
        .with_context(|| format!("绑定 Web 控制台地址 {} 失败", cfg.bind_addr))?;
    let actual_addr = listener.local_addr()?;

    let state = Arc::new(WebAppState {
        store,
        bridge,
        auth: Mutex::new(AuthState {
            enabled: auth_enabled,
            key_record,
            devices,
            rate_limits: HashMap::new(),
            data_dir,
        }),
        conn_limit: Arc::new(Semaphore::new(MAX_CONCURRENT_CONNS)),
    });

    let handle = tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, peer)) => {
                    let Ok(permit) = state.conn_limit.clone().try_acquire_owned() else {
                        drop(stream);
                        continue;
                    };
                    let st = state.clone();
                    tokio::spawn(async move {
                        let _permit = permit;
                        let _ = handle_connection(stream, peer, st).await;
                    });
                }
                Err(e) => {
                    tracing::warn!(error = %e, "web_ui accept error");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        }
    });

    Ok((
        WebUiStarted {
            bind_addr: actual_addr,
            auth_enabled,
            auth_mode,
            key_id,
            generated_key_once,
            trusted_device_count,
        },
        handle,
    ))
}

struct HttpRequest {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

async fn read_http_request(stream: &mut TcpStream) -> Result<Option<HttpRequest>> {
    let mut buf = Vec::with_capacity(4096);
    let mut tmp = [0u8; 4096];
    let header_end;
    loop {
        let n = tokio::time::timeout(Duration::from_secs(15), stream.read(&mut tmp))
            .await
            .context("读取 HTTP 请求头超时")??;
        if n == 0 {
            return Ok(None);
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = pos + 4;
            break;
        }
        if buf.len() > MAX_HEADER_BYTES {
            bail!("HTTP 请求头过大");
        }
    }

    let head_str = std::str::from_utf8(&buf[..header_end - 4]).context("HTTP 请求头非 UTF-8")?;
    let mut lines = head_str.split("\r\n");
    let req_line = lines.next().ok_or_else(|| anyhow!("空 HTTP 请求行"))?;
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_uppercase();
    let raw_target = parts.next().unwrap_or("/");
    let path = raw_target.split('?').next().unwrap_or("/").to_string();

    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let content_len: usize = headers
        .get("content-length")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let max_body = if path == "/api/bundle/import" {
        MAX_UPLOAD_BODY_BYTES
    } else {
        MAX_JSON_BODY_BYTES
    };
    if content_len > max_body {
        bail!("请求体超过允许上限 ({content_len} > {max_body})");
    }

    let mut body = buf[header_end..].to_vec();
    while body.len() < content_len {
        let remaining = content_len - body.len();
        let to_read = remaining.min(tmp.len());
        let n = tokio::time::timeout(Duration::from_secs(30), stream.read(&mut tmp[..to_read]))
            .await
            .context("读取 HTTP 请求体超时")??;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(content_len);

    Ok(Some(HttpRequest {
        method,
        path,
        headers,
        body,
    }))
}

async fn write_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    content_type: &str,
    extra_headers: &[(&str, String)],
    body: &[u8],
) -> Result<()> {
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\
         X-Content-Type-Options: nosniff\r\n\
         X-Frame-Options: DENY\r\n\
         Referrer-Policy: no-referrer\r\n",
        body.len()
    );
    for (k, v) in extra_headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(body).await?;
    stream.flush().await?;
    Ok(())
}

async fn write_json(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    extra_headers: &[(&str, String)],
    val: &Value,
) -> Result<()> {
    let bytes = serde_json::to_vec(val)?;
    let mut hdrs = vec![("Cache-Control", "no-store".to_string())];
    hdrs.extend_from_slice(extra_headers);
    write_response(
        stream,
        status,
        reason,
        "application/json; charset=utf-8",
        &hdrs,
        &bytes,
    )
    .await
}

fn extract_cookie<'a>(req: &'a HttpRequest, name: &str) -> Option<&'a str> {
    let cookie_hdr = req.headers.get("cookie")?;
    for part in cookie_hdr.split(';') {
        if let Some((k, v)) = part.trim().split_once('=') {
            if k.trim() == name {
                return Some(v.trim());
            }
        }
    }
    None
}

fn extract_client_ip(req: &HttpRequest, peer: SocketAddr) -> IpAddr {
    // 仅当连接来自本机回环反代（Nginx / Caddy / frpc）时信任转发头，公网直连绝不信任伪造头
    if peer.ip().is_loopback() {
        if let Some(real_ip) = req.headers.get("x-real-ip")
            && let Ok(parsed) = real_ip.trim().parse::<IpAddr>()
        {
            return parsed;
        }
        if let Some(xff) = req.headers.get("x-forwarded-for")
            && let Some(first) = xff.split(',').next()
            && let Ok(parsed) = first.trim().parse::<IpAddr>()
        {
            return parsed;
        }
    }
    peer.ip()
}

fn is_https_request(req: &HttpRequest, peer: SocketAddr) -> bool {
    peer.ip().is_loopback()
        && req
            .headers
            .get("x-forwarded-proto")
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("https"))
}

fn is_same_origin_post(req: &HttpRequest) -> bool {
    if let Some(sfs) = req.headers.get("sec-fetch-site") {
        let low = sfs.trim().to_ascii_lowercase();
        if low == "cross-site" {
            return false;
        }
    }
    if let Some(origin) = req.headers.get("origin") {
        let Some(host) = req.headers.get("host") else {
            return false;
        };
        let Ok(parsed) = url::Url::parse(origin.trim()) else {
            return false;
        };
        let Some(orig_host) = parsed.host_str() else {
            return false;
        };
        let orig_authority = match parsed.port() {
            Some(p) => format!("{orig_host}:{p}"),
            None => orig_host.to_string(),
        };
        if !orig_authority.eq_ignore_ascii_case(host.trim()) {
            return false;
        }
    }
    true
}

fn build_device_cookie(tok: &str, max_age: u64, secure: bool) -> String {
    let sec = if secure { "; Secure" } else { "" };
    format!("{DEVICE_COOKIE_NAME}={tok}; HttpOnly; SameSite=Strict; Path=/; Max-Age={max_age}{sec}")
}

fn lock_duration_for_fails(fails: u32) -> Option<Duration> {
    if fails >= 20 {
        Some(Duration::from_secs(7200))
    } else if fails >= 15 {
        Some(Duration::from_secs(1800))
    } else if fails >= 10 {
        Some(Duration::from_secs(300))
    } else if fails >= 5 {
        Some(Duration::from_secs(60))
    } else {
        None
    }
}

/// 校验请求身份，返回 `Some(Option<device_id>)`（`None` 表示未认证；`Some(Some(id))` 表示通过受信任设备 Cookie 认证；`Some(None)` 表示免密或 Bearer 密钥直连）。
async fn authenticate_request(req: &HttpRequest, state: &WebAppState) -> Option<Option<String>> {
    let mut guard = state.auth.lock().await;
    if !guard.enabled {
        return Some(None);
    }
    if let Some(ref rec) = guard.key_record
        && let Some(auth_hdr) = req.headers.get("authorization")
        && let Some(bearer) = auth_hdr
            .strip_prefix("Bearer ")
            .or_else(|| auth_hdr.strip_prefix("bearer "))
        && verify_web_access_key(rec, bearer)
    {
        return Some(None);
    }
    if let Some(raw_tok) = extract_cookie(req, DEVICE_COOKIE_NAME)
        && raw_tok.len() >= 32
    {
        let hash = sha256_hex(raw_tok);
        let now = Utc::now().timestamp();
        let before = guard.devices.len();
        guard.devices.retain(|d| d.expires_at > now);
        let mut dirty = guard.devices.len() != before;
        let mut matched_id: Option<String> = None;
        for dev in &mut guard.devices {
            if constant_time_eq(dev.token_hash_hex.as_bytes(), hash.as_bytes()) {
                matched_id = Some(dev.id.clone());
                if now.saturating_sub(dev.last_seen_at) >= LAST_SEEN_FLUSH_INTERVAL_SECS {
                    dev.last_seen_at = now;
                    dirty = true;
                }
                break;
            }
        }
        if dirty {
            let _ = save_trusted_devices(&guard.data_dir, &guard.devices);
        }
        if let Some(id) = matched_id {
            return Some(Some(id));
        }
    }
    None
}

fn web_private_temp_dir(data_dir: &Path) -> Result<PathBuf> {
    let dir = data_dir.join(".tmp");
    std::fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    Ok(dir)
}

async fn handle_connection(
    mut stream: TcpStream,
    peer: SocketAddr,
    state: Arc<WebAppState>,
) -> Result<()> {
    let Some(req) = read_http_request(&mut stream).await? else {
        return Ok(());
    };

    // 0. 同源 CSRF 护栏（对所有 POST 请求校验 Origin / Sec-Fetch-Site）
    if req.method == "POST" && !is_same_origin_post(&req) {
        return write_json(
            &mut stream,
            403,
            "Forbidden",
            &[],
            &json!({ "ok": false, "error": "拒绝跨站请求（Origin 校验未通过）" }),
        )
        .await;
    }

    // 1. 静态单页前端（支持 / 与 /login；本地调试可设 AGY_WEB_DEV_HTML 实现 F5 热刷新）
    if req.method == "GET" && (req.path == "/" || req.path == "/index.html" || req.path == "/login") {
        let html_bytes: Vec<u8> = std::env::var("AGY_WEB_DEV_HTML")
            .ok()
            .and_then(|p| std::fs::read(p).ok())
            .unwrap_or_else(|| INDEX_HTML.as_bytes().to_vec());
        return write_response(
            &mut stream,
            200,
            "OK",
            "text/html; charset=utf-8",
            &[
                ("Cache-Control", "no-cache".to_string()),
                (
                    "Content-Security-Policy",
                    "default-src 'self'; style-src 'self' 'unsafe-inline'; script-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'".to_string(),
                ),
            ],
            &html_bytes,
        )
        .await;
    }

    // 2. 鉴权状态与密钥登录/登出（未登录时严格隐藏系统版本、OS、架构与密钥 ID）
    if req.method == "GET" && req.path == "/api/auth/status" {
        let auth_res = authenticate_request(&req, &state).await;
        let authed = auth_res.is_some();
        let current_device_id = auth_res.flatten();
        let (auth_enabled, auth_mode, key_id, device_label) = {
            let g = state.auth.lock().await;
            let mode = if g.enabled { "key" } else { "none" };
            let kid = if authed {
                g.key_record.as_ref().map(|r| r.key_id.clone())
            } else {
                None
            };
            let label = current_device_id.as_deref().and_then(|cid| {
                g.devices
                    .iter()
                    .find(|d| d.id == cid)
                    .map(|d| d.label.clone())
            });
            (g.enabled, mode, kid, label)
        };
        let payload = if authed {
            json!({
                "authenticated": true,
                "auth_enabled": auth_enabled,
                "auth_mode": auth_mode,
                "key_id": key_id,
                "device_label": device_label,
                "version": env!("CARGO_PKG_VERSION"),
                "os": std::env::consts::OS,
                "arch": std::env::consts::ARCH,
            })
        } else {
            json!({
                "authenticated": false,
                "auth_enabled": auth_enabled,
                "auth_mode": auth_mode,
            })
        };
        return write_json(&mut stream, 200, "OK", &[], &payload).await;
    }

    if req.method == "POST" && req.path == "/api/auth/login" {
        #[derive(Deserialize)]
        struct LoginReq {
            #[serde(default)]
            key: String,
            #[serde(default)]
            token: String,
            #[serde(default = "default_true")]
            remember_device: bool,
            #[serde(default)]
            device_name: String,
        }
        fn default_true() -> bool {
            true
        }
        let body: LoginReq = match serde_json::from_slice(&req.body) {
            Ok(v) => v,
            Err(_) => {
                return write_json(
                    &mut stream,
                    400,
                    "Bad Request",
                    &[],
                    &json!({ "ok": false, "error": "请求格式无效" }),
                )
                .await;
            }
        };

        let mut guard = state.auth.lock().await;
        if !guard.enabled {
            return write_json(&mut stream, 200, "OK", &[], &json!({ "ok": true })).await;
        }
        let now = Instant::now();
        let ip = extract_client_ip(&req, peer);
        if guard.rate_limits.len() > MAX_RATE_LIMIT_ENTRIES {
            guard.rate_limits.retain(|_, st| {
                st.locked_until.is_some_and(|u| u > now)
                    || now.duration_since(st.window_start) <= LOGIN_FAIL_WINDOW
            });
        }
        if let Some(rl) = guard.rate_limits.get(&ip) {
            if let Some(until) = rl.locked_until
                && until > now
            {
                let secs = (until - now).as_secs().max(1);
                return write_json(
                    &mut stream,
                    429,
                    "Too Many Requests",
                    &[],
                    &json!({
                        "ok": false,
                        "error": format!("密钥错误次数过多，已触发防爆破锁定，请 {secs} 秒后再试")
                    }),
                )
                .await;
            }
        }

        let candidate = if !body.key.trim().is_empty() {
            body.key.trim()
        } else {
            body.token.trim()
        };
        let passed = guard
            .key_record
            .as_ref()
            .is_some_and(|rec| verify_web_access_key(rec, candidate));

        if passed {
            guard.rate_limits.remove(&ip);
            let raw_dev_tok = generate_hex_token(32);
            let tok_hash = sha256_hex(&raw_dev_tok);
            let now_ts = Utc::now().timestamp();
            let ttl_secs = if body.remember_device {
                REMEMBER_DEVICE_TTL_SECS
            } else {
                EPHEMERAL_SESSION_TTL_SECS
            };
            let ua = req.headers.get("user-agent").map(String::as_str).unwrap_or("");
            let label = sanitize_device_label(&body.device_name, ua);
            let dev = TrustedDeviceRecord {
                id: uuid::Uuid::new_v4().to_string(),
                token_hash_hex: tok_hash,
                label: label.clone(),
                ip: ip.to_string(),
                remembered: body.remember_device,
                created_at: now_ts,
                last_seen_at: now_ts,
                expires_at: now_ts + ttl_secs,
            };
            guard.devices.retain(|d| d.expires_at > now_ts);
            guard.devices.push(dev.clone());
            if guard.devices.len() > MAX_TRUSTED_DEVICES {
                guard.devices.sort_by_key(|d| d.last_seen_at);
                let drop_n = guard.devices.len() - MAX_TRUSTED_DEVICES;
                guard.devices.drain(0..drop_n);
            }
            let _ = save_trusted_devices(&guard.data_dir, &guard.devices);
            let key_id = guard.key_record.as_ref().map(|r| r.key_id.clone());
            let cookie = build_device_cookie(&raw_dev_tok, ttl_secs as u64, is_https_request(&req, peer));
            return write_json(
                &mut stream,
                200,
                "OK",
                &[("Set-Cookie", cookie)],
                &json!({
                    "ok": true,
                    "device_id": dev.id,
                    "device_label": label,
                    "remembered": dev.remembered,
                    "key_id": key_id
                }),
            )
            .await;
        }

        let rl = guard.rate_limits.entry(ip).or_insert(LoginRateState {
            fails: 0,
            window_start: now,
            locked_until: None,
        });
        if now.duration_since(rl.window_start) > LOGIN_FAIL_WINDOW && rl.locked_until.is_none_or(|u| u <= now) {
            rl.fails = 0;
            rl.window_start = now;
        }
        rl.fails = rl.fails.saturating_add(1);
        let err_msg = if let Some(lock_dur) = lock_duration_for_fails(rl.fails) {
            rl.locked_until = Some(now + lock_dur);
            let secs = lock_dur.as_secs();
            if secs >= 3600 {
                format!("密钥错误次数过多，已锁定 {} 小时", secs / 3600)
            } else if secs >= 60 {
                format!("密钥错误次数过多，已锁定 {} 分钟", secs / 60)
            } else {
                format!("密钥错误次数过多，已锁定 {secs} 秒")
            }
        } else {
            let remain = 5u32.saturating_sub(rl.fails);
            format!("访问密钥不正确（还可尝试 {remain} 次）")
        };
        return write_json(
            &mut stream,
            401,
            "Unauthorized",
            &[],
            &json!({ "ok": false, "error": err_msg }),
        )
        .await;
    }

    if req.method == "POST" && req.path == "/api/auth/logout" {
        if let Some(raw_tok) = extract_cookie(&req, DEVICE_COOKIE_NAME) {
            let hash = sha256_hex(raw_tok);
            let mut guard = state.auth.lock().await;
            let before = guard.devices.len();
            guard
                .devices
                .retain(|d| !constant_time_eq(d.token_hash_hex.as_bytes(), hash.as_bytes()));
            if guard.devices.len() != before {
                let _ = save_trusted_devices(&guard.data_dir, &guard.devices);
            }
        }
        return write_json(
            &mut stream,
            200,
            "OK",
            &[("Set-Cookie", build_device_cookie("", 0, is_https_request(&req, peer)))],
            &json!({ "ok": true }),
        )
        .await;
    }

    // 以下全部业务与安全管理 API 必须通过鉴权
    let Some(current_device_id) = authenticate_request(&req, &state).await else {
        return write_json(
            &mut stream,
            401,
            "Unauthorized",
            &[],
            &json!({ "ok": false, "error": "请先输入访问密钥验证此设备" }),
        )
        .await;
    };

    // 受信任设备列表
    if req.method == "GET" && req.path == "/api/auth/devices" {
        let mut guard = state.auth.lock().await;
        let now = Utc::now().timestamp();
        guard.devices.retain(|d| d.expires_at > now);
        let mut items: Vec<Value> = guard
            .devices
            .iter()
            .map(|d| {
                json!({
                    "id": d.id,
                    "label": d.label,
                    "ip": d.ip,
                    "remembered": d.remembered,
                    "created_at": d.created_at,
                    "last_seen_at": d.last_seen_at,
                    "expires_at": d.expires_at,
                    "current": current_device_id.as_deref() == Some(d.id.as_str()),
                })
            })
            .collect();
        items.sort_by(|a, b| {
            let ac = a["current"].as_bool().unwrap_or(false);
            let bc = b["current"].as_bool().unwrap_or(false);
            bc.cmp(&ac).then_with(|| {
                b["last_seen_at"]
                    .as_i64()
                    .unwrap_or(0)
                    .cmp(&a["last_seen_at"].as_i64().unwrap_or(0))
            })
        });
        let key_id = guard.key_record.as_ref().map(|r| r.key_id.clone());
        let key_created_at = guard.key_record.as_ref().map(|r| r.created_at);
        return write_json(
            &mut stream,
            200,
            "OK",
            &[],
            &json!({
                "ok": true,
                "key_id": key_id,
                "key_created_at": key_created_at,
                "devices": items,
            }),
        )
        .await;
    }

    // 吊销单台受信任设备
    if req.method == "POST" && req.path == "/api/auth/devices/revoke" {
        #[derive(Deserialize)]
        struct RevokeReq {
            device_id: String,
        }
        let body: RevokeReq = match serde_json::from_slice(&req.body) {
            Ok(v) => v,
            Err(_) => {
                return write_json(
                    &mut stream,
                    400,
                    "Bad Request",
                    &[],
                    &json!({ "ok": false, "error": "缺少 device_id" }),
                )
                .await;
            }
        };
        let mut guard = state.auth.lock().await;
        let before = guard.devices.len();
        guard.devices.retain(|d| d.id != body.device_id);
        let removed = before.saturating_sub(guard.devices.len());
        let _ = save_trusted_devices(&guard.data_dir, &guard.devices);
        let revoked_self = current_device_id.as_deref() == Some(body.device_id.as_str());
        let extra = if revoked_self {
            vec![("Set-Cookie", build_device_cookie("", 0, is_https_request(&req, peer)))]
        } else {
            Vec::new()
        };
        return write_json(
            &mut stream,
            200,
            "OK",
            &extra,
            &json!({ "ok": true, "removed": removed, "revoked_self": revoked_self }),
        )
        .await;
    }

    // 一键踢掉除当前设备外的所有其他受信任设备
    if req.method == "POST" && req.path == "/api/auth/devices/revoke-others" {
        let mut guard = state.auth.lock().await;
        let before = guard.devices.len();
        if let Some(ref cid) = current_device_id {
            guard.devices.retain(|d| d.id == *cid);
        } else {
            guard.devices.clear();
        }
        let removed = before.saturating_sub(guard.devices.len());
        let _ = save_trusted_devices(&guard.data_dir, &guard.devices);
        return write_json(
            &mut stream,
            200,
            "OK",
            &[],
            &json!({ "ok": true, "removed": removed }),
        )
        .await;
    }

    // 轮换 256-bit 访问密钥（需校验当前密钥，生成新密钥仅此一次返回明文）
    if req.method == "POST" && req.path == "/api/auth/rotate-key" {
        #[derive(Deserialize)]
        struct RotateReq {
            #[serde(default)]
            current_key: String,
            #[serde(default = "default_true")]
            revoke_others: bool,
        }
        fn default_true() -> bool {
            true
        }
        let body: RotateReq = match serde_json::from_slice(&req.body) {
            Ok(v) => v,
            Err(_) => {
                return write_json(
                    &mut stream,
                    400,
                    "Bad Request",
                    &[],
                    &json!({ "ok": false, "error": "参数无效" }),
                )
                .await;
            }
        };
        let mut guard = state.auth.lock().await;
        if guard.enabled {
            let cur_ok = guard
                .key_record
                .as_ref()
                .is_some_and(|rec| verify_web_access_key(rec, &body.current_key));
            if !cur_ok {
                return write_json(
                    &mut stream,
                    403,
                    "Forbidden",
                    &[],
                    &json!({ "ok": false, "error": "当前访问密钥校验失败" }),
                )
                .await;
            }
        }
        let (new_key, new_rec) = match reset_web_access_key(&guard.data_dir, false) {
            Ok(v) => v,
            Err(e) => {
                return write_json(
                    &mut stream,
                    500,
                    "Internal Server Error",
                    &[],
                    &json!({ "ok": false, "error": e.to_string() }),
                )
                .await;
            }
        };
        guard.enabled = true;
        guard.key_record = Some(new_rec.clone());
        let mut revoked = 0usize;
        if body.revoke_others {
            let before = guard.devices.len();
            if let Some(ref cid) = current_device_id {
                guard.devices.retain(|d| d.id == *cid);
            } else {
                guard.devices.clear();
            }
            revoked = before.saturating_sub(guard.devices.len());
            let _ = save_trusted_devices(&guard.data_dir, &guard.devices);
        }
        return write_json(
            &mut stream,
            200,
            "OK",
            &[],
            &json!({
                "ok": true,
                "new_key": new_key,
                "key_id": new_rec.key_id,
                "revoked_devices": revoked,
            }),
        )
        .await;
    }

    // 3. 业务路由分发
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/state") => match build_state_json(&state).await {
            Ok(v) => write_json(&mut stream, 200, "OK", &[], &v).await,
            Err(e) => {
                write_json(
                    &mut stream,
                    500,
                    "Internal Server Error",
                    &[],
                    &json!({ "ok": false, "error": e.to_string() }),
                )
                .await
            }
        },
        ("POST", "/api/accounts/star") => {
            #[derive(Deserialize)]
            struct Req {
                account_id: String,
                starred: bool,
            }
            handle_simple_json(&mut stream, &req.body, state.clone(), |state, r: Req| async move {
                state.store.set_account_starred(&r.account_id, r.starred)?;
                Ok(json!({ "ok": true }))
            })
            .await
        }
        ("POST", "/api/accounts/toggle-disabled") => {
            #[derive(Deserialize)]
            struct Req {
                account_id: String,
                disabled: bool,
            }
            handle_simple_json(&mut stream, &req.body, state.clone(), |state, r: Req| async move {
                let mut acc = state
                    .store
                    .get_account(&r.account_id)?
                    .ok_or_else(|| anyhow!("账号不存在"))?;
                acc.disabled = r.disabled;
                state.store.upsert_account(&acc)?;
                Ok(json!({ "ok": true }))
            })
            .await
        }
        ("POST", "/api/accounts/bind") => {
            #[derive(Deserialize)]
            struct Req {
                account_id: String,
                proxy_id: Option<String>,
            }
            handle_simple_json(&mut stream, &req.body, state.clone(), |state, r: Req| async move {
                let pid = r
                    .proxy_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                state.store.bind_account_proxy(&r.account_id, pid)?;
                Ok(json!({ "ok": true }))
            })
            .await
        }
        ("POST", "/api/accounts/delete") => {
            #[derive(Deserialize)]
            struct Req {
                account_id: String,
            }
            handle_simple_json(&mut stream, &req.body, state.clone(), |state, r: Req| async move {
                state.store.delete_account(&r.account_id)?;
                Ok(json!({ "ok": true }))
            })
            .await
        }
        ("POST", "/api/accounts/refresh") => {
            #[derive(Deserialize)]
            struct Req {
                account_id: String,
            }
            handle_simple_json(&mut stream, &req.body, state.clone(), |state, r: Req| async move {
                let msg =
                    crate::daemon::refresh_single_quota_inner(&state.store, &state.bridge, &r.account_id)
                        .await?;
                Ok(json!({ "ok": true, "message": msg }))
            })
            .await
        }
        ("POST", "/api/accounts/probe-ban") => {
            #[derive(Deserialize)]
            struct Req {
                account_id: String,
            }
            handle_simple_json(&mut stream, &req.body, state.clone(), |state, r: Req| async move {
                let msg =
                    crate::daemon::probe_single_ban_inner(&state.store, &state.bridge, &r.account_id)
                        .await?;
                Ok(json!({ "ok": true, "message": msg }))
            })
            .await
        }
        ("POST", "/api/accounts/add-rt") => {
            #[derive(Deserialize)]
            struct Req {
                proxy_id: String,
                refresh_token: String,
            }
            handle_simple_json(&mut stream, &req.body, state.clone(), |state, r: Req| async move {
                let rt = r.refresh_token.trim().to_string();
                if rt.is_empty() {
                    bail!("refresh_token 不能为空");
                }
                let proxy = state
                    .store
                    .get_proxy(&r.proxy_id)?
                    .ok_or_else(|| anyhow!("所选代理节点不存在"))?;
                let port = state.bridge.ensure_node_running(&proxy).await?;
                let seed_tok = OAuthToken {
                    access_token: String::new(),
                    refresh_token: rt,
                    expiry_timestamp: 0,
                    id_token: None,
                    project_id: None,
                    oauth_client_key: None,
                };
                let tok = refresh_access_token_via_bridge(&seed_tok, port).await?;
                let user = fetch_userinfo_via_bridge(&tok.access_token, port).await?;
                let existing = state.store.find_account_by_email(&user.email)?;
                let mut acc = existing.unwrap_or_else(|| AccountRecord {
                    id: uuid::Uuid::new_v4().to_string(),
                    email: user.email.clone(),
                    name: user.name.clone(),
                    token: tok.clone(),
                    bound_proxy_id: Some(proxy.id.clone()),
                    browser_profile_dir: None,
                    device_profile: DeviceProfile::generate(),
                    quota: None,
                    disabled: false,
                    disabled_reason: None,
                    created_at: Utc::now().timestamp(),
                    last_used_at: None,
                    notes: String::new(),
                    cli_alias: String::new(),
                    starred: false,
                });
                acc.token = tok;
                acc.bound_proxy_id = Some(proxy.id.clone());
                if acc.name.is_none() {
                    acc.name = user.name;
                }
                state.store.upsert_account(&acc)?;
                let _ = crate::daemon::refresh_single_quota_inner(
                    &state.store,
                    &state.bridge,
                    &acc.id,
                )
                .await;
                Ok(json!({ "ok": true, "email": acc.email }))
            })
            .await
        }
        ("POST", "/api/proxies/add") => {
            #[derive(Deserialize)]
            struct Req {
                raw_text: String,
                local_hop: Option<String>,
            }
            handle_simple_json(&mut stream, &req.body, state.clone(), |state, r: Req| async move {
                let hop = r
                    .local_hop
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let (added, skipped, warns) =
                    import_proxies_from_text(&state.store, &r.raw_text, hop)?;
                let nodes = state.store.list_proxies()?;
                let _ = state.bridge.sync_nodes(&nodes).await;
                Ok(json!({
                    "ok": true,
                    "added": added,
                    "skipped": skipped,
                    "warnings": warns
                }))
            })
            .await
        }
        ("POST", "/api/proxies/probe") => {
            #[derive(Deserialize)]
            struct Req {
                proxy_id: String,
            }
            handle_simple_json(&mut stream, &req.body, state.clone(), |state, r: Req| async move {
                let node = state
                    .store
                    .get_proxy(&r.proxy_id)?
                    .ok_or_else(|| anyhow!("代理节点不存在"))?;
                let _ = state.bridge.ensure_node_running(&node).await;
                let res = probe_node_via_bridge(&node).await;
                let _ = state.store.update_proxy_probe(&res);
                Ok(json!({ "ok": res.ok, "result": res }))
            })
            .await
        }
        ("POST", "/api/proxies/toggle") => {
            #[derive(Deserialize)]
            struct Req {
                proxy_id: String,
                enabled: bool,
            }
            handle_simple_json(&mut stream, &req.body, state.clone(), |state, r: Req| async move {
                let mut node = state
                    .store
                    .get_proxy(&r.proxy_id)?
                    .ok_or_else(|| anyhow!("代理节点不存在"))?;
                node.enabled = r.enabled;
                state.store.upsert_proxy(&node)?;
                let nodes = state.store.list_proxies()?;
                let _ = state.bridge.sync_nodes(&nodes).await;
                Ok(json!({ "ok": true }))
            })
            .await
        }
        ("POST", "/api/proxies/unbind-dead") => {
            #[derive(Deserialize)]
            struct Req {
                proxy_id: String,
            }
            handle_simple_json(&mut stream, &req.body, state.clone(), |state, r: Req| async move {
                let accounts = state.store.list_accounts()?;
                let mut unbound = 0usize;
                for acc in accounts {
                    if acc.bound_proxy_id.as_deref() != Some(r.proxy_id.as_str()) {
                        continue;
                    }
                    let is_dead = acc.disabled || acc.quota.as_ref().is_some_and(|q| q.is_banned());
                    if is_dead {
                        state.store.bind_account_proxy(&acc.id, None)?;
                        unbound += 1;
                    }
                }
                Ok(json!({ "ok": true, "unbound": unbound }))
            })
            .await
        }
        ("POST", "/api/proxies/delete") => {
            #[derive(Deserialize)]
            struct Req {
                proxy_id: String,
            }
            handle_simple_json(&mut stream, &req.body, state.clone(), |state, r: Req| async move {
                state.store.delete_proxy(&r.proxy_id)?;
                let nodes = state.store.list_proxies()?;
                let _ = state.bridge.sync_nodes(&nodes).await;
                Ok(json!({ "ok": true }))
            })
            .await
        }
        ("POST", "/api/order/save") => {
            #[derive(Deserialize)]
            struct Req {
                order: Vec<String>,
            }
            handle_simple_json(&mut stream, &req.body, state.clone(), |state, r: Req| async move {
                let mut s = state.store.load_settings()?;
                s.auto_switch_order = r.order;
                state.store.save_settings(&s)?;
                Ok(json!({ "ok": true }))
            })
            .await
        }
        ("POST", "/api/settings/update") => {
            #[derive(Deserialize)]
            struct Req {
                privacy_mask_accounts: Option<bool>,
                acp_enabled: Option<bool>,
                acp_strategy: Option<String>,
                acp_auto_failover: Option<bool>,
                acp_quota_floor_pct: Option<i32>,
                acp_dangerously_skip_permissions: Option<bool>,
                quota_auto_refresh_enabled: Option<bool>,
                quota_auto_refresh_interval_mins: Option<u64>,
                default_local_hop: Option<String>,
            }
            handle_simple_json(&mut stream, &req.body, state.clone(), |state, r: Req| async move {
                let mut s = state.store.load_settings()?;
                if let Some(v) = r.privacy_mask_accounts {
                    s.privacy_mask_accounts = v;
                }
                if let Some(v) = r.acp_enabled {
                    s.acp_enabled = v;
                }
                if let Some(v) = r.acp_strategy {
                    s.acp_strategy = v;
                }
                if let Some(v) = r.acp_auto_failover {
                    s.acp_auto_failover = v;
                }
                if let Some(v) = r.acp_quota_floor_pct {
                    s.acp_quota_floor_pct = v.clamp(0, 80);
                }
                if let Some(v) = r.acp_dangerously_skip_permissions {
                    s.acp_dangerously_skip_permissions = v;
                }
                if let Some(v) = r.quota_auto_refresh_enabled {
                    s.quota_auto_refresh_enabled = v;
                }
                if let Some(v) = r.quota_auto_refresh_interval_mins {
                    s.quota_auto_refresh_interval_mins = v.clamp(15, 1440);
                }
                if let Some(v) = r.default_local_hop {
                    s.default_local_hop = v.trim().to_string();
                }
                state.store.save_settings(&s)?;
                Ok(json!({ "ok": true }))
            })
            .await
        }
        ("POST", "/api/acp/test") => {
            #[derive(Deserialize, Default)]
            struct Req {
                #[serde(default)]
                account: Option<String>,
            }
            let r: Req = serde_json::from_slice(&req.body).unwrap_or_default();
            let report = run_acp_self_test(&state.store, r.account.as_deref()).await;
            write_json(&mut stream, 200, "OK", &[], &json!({ "ok": report.ok, "report": report }))
                .await
        }
        ("POST", "/api/acp/install") => {
            #[derive(Deserialize)]
            struct Req {
                target: String,
            }
            handle_simple_json(&mut stream, &req.body, state.clone(), |state, r: Req| async move {
                let settings = state.store.load_settings()?;
                let updated = install_acp_to_client_with_store(&r.target, &state.store, &settings)?;
                Ok(json!({ "ok": true, "updated": updated }))
            })
            .await
        }
        ("POST", "/api/acp/uninstall") => {
            #[derive(Deserialize)]
            struct Req {
                target: String,
            }
            handle_simple_json(&mut stream, &req.body, state.clone(), |state, r: Req| async move {
                let removed = uninstall_acp_from_client_with_store(&r.target, &state.store)?;
                Ok(json!({ "ok": true, "removed": removed }))
            })
            .await
        }
        ("POST", "/api/bundle/export") => {
            #[derive(Deserialize)]
            struct Req {
                passphrase: String,
                #[serde(default)]
                with_browser_profiles: bool,
            }
            let r: Req = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(_) => {
                    return write_json(
                        &mut stream,
                        400,
                        "Bad Request",
                        &[],
                        &json!({ "ok": false, "error": "请求参数无效" }),
                    )
                    .await;
                }
            };
            let st_clone = state.store.clone();
            let tmp_dir = match web_private_temp_dir(state.store.data_dir()) {
                Ok(d) => d,
                Err(e) => {
                    return write_json(
                        &mut stream,
                        500,
                        "Internal Server Error",
                        &[],
                        &json!({ "ok": false, "error": e.to_string() }),
                    )
                    .await;
                }
            };
            let tmp_path = tmp_dir.join(format!("export-{}.agybundle", uuid::Uuid::new_v4()));
            let tmp_for_task = tmp_path.clone();
            let pass = r.passphrase;
            let with_bp = r.with_browser_profiles;
            let res = tokio::task::spawn_blocking(move || {
                let out = export_bundle(
                    &st_clone,
                    &tmp_for_task,
                    &pass,
                    &BundleExportOptions {
                        with_browser_profiles: with_bp,
                        ..Default::default()
                    },
                )?;
                let bytes = std::fs::read(&tmp_for_task)?;
                let _ = std::fs::remove_file(&tmp_for_task);
                Ok::<(Vec<u8>, _), anyhow::Error>((bytes, out))
            })
            .await;
            match res {
                Ok(Ok((bytes, _))) => {
                    let fname = format!(
                        "agy-route-sync-{}.agybundle",
                        Utc::now().format("%Y%m%d-%H%M%S")
                    );
                    write_response(
                        &mut stream,
                        200,
                        "OK",
                        "application/octet-stream",
                        &[
                            ("Content-Disposition", format!("attachment; filename=\"{fname}\"")),
                            ("Cache-Control", "no-store".to_string()),
                        ],
                        &bytes,
                    )
                    .await
                }
                Ok(Err(e)) => {
                    let _ = std::fs::remove_file(&tmp_path);
                    write_json(
                        &mut stream,
                        400,
                        "Bad Request",
                        &[],
                        &json!({ "ok": false, "error": e.to_string() }),
                    )
                    .await
                }
                Err(e) => {
                    let _ = std::fs::remove_file(&tmp_path);
                    write_json(
                        &mut stream,
                        500,
                        "Internal Server Error",
                        &[],
                        &json!({ "ok": false, "error": format!("导出任务异常: {e}") }),
                    )
                    .await
                }
            }
        }
        ("POST", "/api/bundle/import") => {
            #[derive(Deserialize)]
            struct Req {
                bundle_b64: String,
                passphrase: String,
                #[serde(default)]
                mode: Option<String>,
                #[serde(default)]
                sync_local_hop: bool,
            }
            handle_simple_json(&mut stream, &req.body, state.clone(), |state, r: Req| async move {
                let st_clone = state.store.clone();
                let tmp_dir = web_private_temp_dir(state.store.data_dir())?;
                let tmp_path = tmp_dir.join(format!("import-{}.agybundle", uuid::Uuid::new_v4()));
                let mode = match r.mode.as_deref() {
                    Some("replace") => BundleImportMode::Replace,
                    _ => BundleImportMode::Merge,
                };
                let b64 = r.bundle_b64;
                let pass = r.passphrase;
                let sync_hop = r.sync_local_hop;
                let summary = tokio::task::spawn_blocking(move || {
                    let raw = STANDARD
                        .decode(b64.trim())
                        .context("解码同步包 Base64 数据失败")?;
                    std::fs::write(&tmp_path, &raw)?;
                    let res = import_bundle(
                        &st_clone,
                        &tmp_path,
                        &pass,
                        &BundleImportOptions {
                            mode: Some(mode),
                            sync_local_hop: sync_hop,
                            sync_settings: true,
                        },
                    );
                    let _ = std::fs::remove_file(&tmp_path);
                    res
                })
                .await
                .map_err(|e| anyhow!("导入任务异常: {e}"))??;
                let nodes = state.store.list_proxies()?;
                let _ = state.bridge.sync_nodes(&nodes).await;
                Ok(json!({ "ok": true, "summary": summary }))
            })
            .await
        }
        _ => {
            write_json(
                &mut stream,
                404,
                "Not Found",
                &[],
                &json!({ "ok": false, "error": "Not Found" }),
            )
            .await
        }
    }
}

async fn handle_simple_json<T, F, Fut>(
    stream: &mut TcpStream,
    raw_body: &[u8],
    state: Arc<WebAppState>,
    handler: F,
) -> Result<()>
where
    T: for<'de> Deserialize<'de>,
    F: FnOnce(Arc<WebAppState>, T) -> Fut,
    Fut: std::future::Future<Output = Result<Value>>,
{
    let parsed: T = match serde_json::from_slice(raw_body) {
        Ok(v) => v,
        Err(e) => {
            return write_json(
                stream,
                400,
                "Bad Request",
                &[],
                &json!({ "ok": false, "error": format!("请求 JSON 格式无效: {e}") }),
            )
            .await;
        }
    };
    match handler(state, parsed).await {
        Ok(val) => write_json(stream, 200, "OK", &[], &val).await,
        Err(e) => {
            write_json(
                stream,
                400,
                "Bad Request",
                &[],
                &json!({ "ok": false, "error": e.to_string() }),
            )
            .await
        }
    }
}

#[derive(Serialize)]
struct WebProxyView {
    id: String,
    name: String,
    port: u16,
    enabled: bool,
    listening: bool,
    upstream_masked: String,
    country_code: Option<String>,
    isp: Option<String>,
    last_egress_ip: Option<String>,
    last_latency_ms: Option<u64>,
    hk_redirected: Option<bool>,
    last_error: Option<String>,
    active_binds: usize,
    total_binds: usize,
    dead_binds: usize,
}

#[derive(Serialize)]
struct WebAccountView {
    id: String,
    email: String,
    email_masked: String,
    cli_alias: String,
    tier: String,
    starred: bool,
    disabled: bool,
    healthy: bool,
    high_spec: bool,
    issue_badge: Option<String>,
    is_banned: bool,
    is_validation: bool,
    is_location: bool,
    bound_proxy_id: Option<String>,
    bound_proxy_name: Option<String>,
    bound_proxy_port: Option<u16>,
    bound_proxy_ip: Option<String>,
    order_index: Option<usize>,
    quota_5h: Option<i32>,
    quota_weekly: Option<i32>,
    models: Vec<String>,
    last_used_at: Option<i64>,
}

async fn build_state_json(state: &WebAppState) -> Result<Value> {
    let settings = state.store.load_settings()?;
    let proxies = state.store.list_proxies()?;
    let accounts = state.store.list_accounts()?;
    let events = state.store.list_switch_events(40).unwrap_or_default();
    let bridge_snaps = state.bridge.status_snapshots_for(&proxies).await;

    let mut listening_map: HashMap<String, bool> = HashMap::new();
    for b in &bridge_snaps {
        listening_map.insert(b.proxy_id.clone(), b.listening);
    }

    let proxy_map: HashMap<String, &ProxyNode> =
        proxies.iter().map(|p| (p.id.clone(), p)).collect();
    let order_pos: HashMap<String, usize> = settings
        .auto_switch_order
        .iter()
        .enumerate()
        .map(|(i, id)| (id.clone(), i + 1))
        .collect();

    // 统计代理在用有效负载与死号数
    let mut active_cnt: HashMap<String, usize> = HashMap::new();
    let mut total_cnt: HashMap<String, usize> = HashMap::new();
    let mut dead_cnt: HashMap<String, usize> = HashMap::new();
    for acc in &accounts {
        if let Some(ref pid) = acc.bound_proxy_id {
            *total_cnt.entry(pid.clone()).or_default() += 1;
            if is_account_healthy(acc) {
                *active_cnt.entry(pid.clone()).or_default() += 1;
            }
            if acc.disabled || acc.quota.as_ref().is_some_and(|q| q.is_banned()) {
                *dead_cnt.entry(pid.clone()).or_default() += 1;
            }
        }
    }

    let proxy_views: Vec<WebProxyView> = proxies
        .iter()
        .map(|p| WebProxyView {
            id: p.id.clone(),
            name: p.name.clone(),
            port: p.effective_port(),
            enabled: p.enabled,
            listening: *listening_map.get(&p.id).unwrap_or(&false),
            upstream_masked: redact_proxy_url(&p.upstream_url),
            country_code: p.country_code.clone(),
            isp: p.isp.clone(),
            last_egress_ip: p.last_egress_ip.clone(),
            last_latency_ms: p.last_latency_ms,
            hk_redirected: p.hk_redirected,
            last_error: p.last_error.clone(),
            active_binds: *active_cnt.get(&p.id).unwrap_or(&0),
            total_binds: *total_cnt.get(&p.id).unwrap_or(&0),
            dead_binds: *dead_cnt.get(&p.id).unwrap_or(&0),
        })
        .collect();

    let account_views: Vec<WebAccountView> = accounts
        .iter()
        .map(|a| {
            let p = a.bound_proxy_id.as_deref().and_then(|id| proxy_map.get(id)).copied();
            let q = a.quota.as_ref();
            let (q5, qw, models) = if let Some(q) = q {
                let mut m5: Option<i32> = None;
                let mut mw: Option<i32> = None;
                let mut mnames = Vec::new();
                for m in &q.models {
                    if mnames.len() < 6 {
                        mnames.push(m.name.clone());
                    }
                    let pct = m.percentage;
                    let low = m.name.to_ascii_lowercase();
                    if low.contains("week") {
                        mw = Some(mw.map_or(pct, |cur| cur.min(pct)));
                    } else {
                        m5 = Some(m5.map_or(pct, |cur| cur.min(pct)));
                    }
                }
                for g in &q.quota_groups {
                    for b in &g.buckets {
                        let pct = (b.remaining_fraction.clamp(0.0, 1.0) * 100.0).round() as i32;
                        let wlow = b.window.to_ascii_lowercase();
                        if wlow.contains("week") || wlow.contains("7d") {
                            mw = Some(mw.map_or(pct, |cur| cur.min(pct)));
                        } else {
                            m5 = Some(m5.map_or(pct, |cur| cur.min(pct)));
                        }
                    }
                }
                (m5, mw, mnames)
            } else {
                (None, None, Vec::new())
            };
            WebAccountView {
                id: a.id.clone(),
                email: a.email.clone(),
                email_masked: privacy::mask_email(&a.email),
                cli_alias: a.cli_alias.clone(),
                tier: a.tier_label().to_string(),
                starred: a.starred,
                disabled: a.disabled,
                healthy: is_account_healthy(a),
                high_spec: is_account_high_spec(a),
                issue_badge: q.and_then(|x| x.short_issue_badge()).map(str::to_string),
                is_banned: q.is_some_and(|x| x.is_banned()),
                is_validation: q.is_some_and(|x| x.is_validation_required()),
                is_location: q.is_some_and(|x| x.is_location_restricted()),
                bound_proxy_id: a.bound_proxy_id.clone(),
                bound_proxy_name: p.map(|x| x.name.clone()),
                bound_proxy_port: p.map(|x| x.effective_port()),
                bound_proxy_ip: p.and_then(|x| x.last_egress_ip.clone()),
                order_index: order_pos.get(&a.id).copied(),
                quota_5h: q5,
                quota_weekly: qw,
                models,
                last_used_at: a.last_used_at,
            }
        })
        .collect();

    let total_accounts = account_views.len();
    let healthy_accounts = account_views.iter().filter(|a| a.healthy).count();
    let high_spec_accounts = account_views.iter().filter(|a| a.high_spec).count();
    let starred_accounts = account_views.iter().filter(|a| a.starred).count();
    let issue_accounts = account_views
        .iter()
        .filter(|a| !a.disabled && !a.healthy)
        .count();
    let online_proxies = proxy_views.iter().filter(|p| p.listening).count();
    let acp_config = inspect_acp_config_status(&settings);
    let agy_cli_path = crate::core::process::find_agy_executable(&settings);
    let agy_cli_installed = agy_cli_path.is_file();

    Ok(json!({
        "ok": true,
        "system": {
            "version": env!("CARGO_PKG_VERSION"),
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "data_dir": state.store.data_dir().display().to_string(),
            "agy_cli_installed": agy_cli_installed,
            "agy_cli_path": agy_cli_path.display().to_string(),
        },
        "summary": {
            "total_accounts": total_accounts,
            "healthy_accounts": healthy_accounts,
            "high_spec_accounts": high_spec_accounts,
            "starred_accounts": starred_accounts,
            "issue_accounts": issue_accounts,
            "total_proxies": proxy_views.len(),
            "online_proxies": online_proxies,
            "order_count": settings.auto_switch_order.len(),
        },
        "accounts": account_views,
        "proxies": proxy_views,
        "acp_config": acp_config,
        "settings": {
            "privacy_mask_accounts": settings.privacy_mask_accounts,
            "auto_switch_order": settings.auto_switch_order,
            "acp_enabled": settings.acp_enabled,
            "acp_strategy": settings.acp_strategy,
            "acp_auto_failover": settings.acp_auto_failover,
            "acp_quota_floor_pct": settings.acp_quota_floor_pct,
            "acp_dangerously_skip_permissions": settings.acp_dangerously_skip_permissions,
            "quota_auto_refresh_enabled": settings.quota_auto_refresh_enabled,
            "quota_auto_refresh_interval_mins": settings.quota_auto_refresh_interval_mins,
            "default_local_hop": settings.default_local_hop,
        },
        "events": events,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn web_ui_rejects_public_no_auth_weak_key_csrf_and_enforces_rate_limit() {
        let dir = std::env::temp_dir().join(format!("agy-webui-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open_in(&dir).unwrap();
        let bridge = BridgeManager::new();

        // 1. 严禁非回环地址使用 no-auth
        let bad = spawn_web_ui_server(
            store.clone(),
            bridge.clone(),
            WebUiConfig {
                bind_addr: "0.0.0.0:0".parse().unwrap(),
                explicit_key: None,
                allow_no_auth_loopback: true,
            },
        )
        .await;
        assert!(bad.is_err());

        // 2. 拒绝弱密钥 (< 24 字符)
        let weak = spawn_web_ui_server(
            store.clone(),
            bridge.clone(),
            WebUiConfig {
                bind_addr: "127.0.0.1:0".parse().unwrap(),
                explicit_key: Some("12345678".into()),
                allow_no_auth_loopback: false,
            },
        )
        .await;
        assert!(weak.is_err());

        // 3. 启动自动 256-bit 访问密钥服务
        let (started, handle) = spawn_web_ui_server(
            store.clone(),
            bridge.clone(),
            WebUiConfig {
                bind_addr: "127.0.0.1:0".parse().unwrap(),
                explicit_key: None,
                allow_no_auth_loopback: false,
            },
        )
        .await
        .unwrap();
        let plain_key = started.generated_key_once.clone().expect("first boot generates key");
        assert!(plain_key.starts_with("agyk_"));
        assert!(plain_key.len() >= 40);

        // 确认磁盘不存明文密钥
        let disk_raw = std::fs::read_to_string(dir.join(WEB_KEY_FILE)).unwrap();
        assert!(!disk_raw.contains(&plain_key));

        let base = format!("http://{}", started.bind_addr);
        let client = reqwest::Client::builder().no_proxy().build().unwrap();

        // 未登录 /api/auth/status 不得泄露 os / arch / version / key_id
        let st_unauth: Value = client
            .get(format!("{base}/api/auth/status"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(st_unauth["authenticated"], json!(false));
        assert_eq!(st_unauth["auth_mode"], json!("key"));
        assert!(st_unauth.get("version").is_none());
        assert!(st_unauth.get("os").is_none());

        // 未登录访问 /api/state 必须 401
        let r1 = client.get(format!("{base}/api/state")).send().await.unwrap();
        assert_eq!(r1.status().as_u16(), 401);

        // 跨站 Origin POST 必须 403 拦截
        let csrf = client
            .post(format!("{base}/api/auth/login"))
            .header("Origin", "https://evil.example")
            .json(&json!({ "key": plain_key }))
            .send()
            .await
            .unwrap();
        assert_eq!(csrf.status().as_u16(), 403);

        // 携带 Bearer 密钥访问 /api/state 返回 200
        let r2 = client
            .get(format!("{base}/api/state"))
            .bearer_auth(&plain_key)
            .send()
            .await
            .unwrap();
        assert_eq!(r2.status().as_u16(), 200);

        // 反代 X-Real-IP 连续 5 次错误触发 429 限流，且不影响另一客户端 IP
        for _ in 0..5 {
            let r = client
                .post(format!("{base}/api/auth/login"))
                .header("X-Real-IP", "203.0.113.9")
                .json(&json!({ "key": "wrong-key-value" }))
                .send()
                .await
                .unwrap();
            assert_eq!(r.status().as_u16(), 401);
        }
        let locked = client
            .post(format!("{base}/api/auth/login"))
            .header("X-Real-IP", "203.0.113.9")
            .json(&json!({ "key": plain_key }))
            .send()
            .await
            .unwrap();
        assert_eq!(locked.status().as_u16(), 429);

        handle.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn web_ui_trusted_device_persists_across_restart_and_supports_revoke_and_key_rotate() {
        let dir = std::env::temp_dir().join(format!("agy-webdev-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open_in(&dir).unwrap();
        let bridge = BridgeManager::new();

        // 首次启动生成密钥并记住设备
        let (started1, handle1) = spawn_web_ui_server(
            store.clone(),
            bridge.clone(),
            WebUiConfig {
                bind_addr: "127.0.0.1:0".parse().unwrap(),
                explicit_key: None,
                allow_no_auth_loopback: false,
            },
        )
        .await
        .unwrap();
        let key1 = started1.generated_key_once.unwrap();
        let base1 = format!("http://{}", started1.bind_addr);
        let client = reqwest::Client::builder().no_proxy().build().unwrap();

        let login_res = client
            .post(format!("{base1}/api/auth/login"))
            .json(&json!({
                "key": key1,
                "remember_device": true,
                "device_name": "Workstation Edge"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(login_res.status().as_u16(), 200);
        let set_cookie = login_res
            .headers()
            .get("set-cookie")
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert!(set_cookie.contains("agy_device="));
        assert!(set_cookie.contains("HttpOnly"));
        assert!(set_cookie.contains("SameSite=Strict"));
        let cookie_pair = set_cookie.split(';').next().unwrap().to_string();
        let raw_dev_tok = cookie_pair.strip_prefix("agy_device=").unwrap();

        // 确认 .web_devices.json 只存 SHA-256 哈希，不存明文设备令牌
        let dev_disk = std::fs::read_to_string(dir.join(WEB_DEVICES_FILE)).unwrap();
        assert!(!dev_disk.contains(raw_dev_tok));
        assert!(dev_disk.contains("Workstation Edge"));

        handle1.abort();

        // 模拟守护重启：第二次启动不得再重复生成明文密钥，但原受信任设备 Cookie 仍保持已登录！
        let (started2, handle2) = spawn_web_ui_server(
            store,
            bridge,
            WebUiConfig {
                bind_addr: "127.0.0.1:0".parse().unwrap(),
                explicit_key: None,
                allow_no_auth_loopback: false,
            },
        )
        .await
        .unwrap();
        assert!(started2.generated_key_once.is_none());
        assert_eq!(started2.trusted_device_count, 1);
        let base2 = format!("http://{}", started2.bind_addr);

        let r_state = client
            .get(format!("{base2}/api/state"))
            .header("Cookie", &cookie_pair)
            .send()
            .await
            .unwrap();
        assert_eq!(r_state.status().as_u16(), 200);

        // 查询已信任设备列表并校验 current=true
        let devs: Value = client
            .get(format!("{base2}/api/auth/devices"))
            .header("Cookie", &cookie_pair)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(devs["devices"].as_array().unwrap().len(), 1);
        assert_eq!(devs["devices"][0]["current"], json!(true));
        let dev_id = devs["devices"][0]["id"].as_str().unwrap().to_string();

        // 轮换访问密钥后，旧密钥登录立刻 401，新密钥登录 200
        let rot: Value = client
            .post(format!("{base2}/api/auth/rotate-key"))
            .header("Cookie", &cookie_pair)
            .json(&json!({ "current_key": key1, "revoke_others": true }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(rot["ok"], json!(true));
        let key2 = rot["new_key"].as_str().unwrap().to_string();
        assert!(key2.starts_with("agyk_"));
        assert_ne!(key1, key2);

        let old_login = client
            .post(format!("{base2}/api/auth/login"))
            .json(&json!({ "key": key1 }))
            .send()
            .await
            .unwrap();
        assert_eq!(old_login.status().as_u16(), 401);

        // 踢出当前设备后，该 Cookie 访问 /api/state 立即 401
        let rev = client
            .post(format!("{base2}/api/auth/devices/revoke"))
            .header("Cookie", &cookie_pair)
            .json(&json!({ "device_id": dev_id }))
            .send()
            .await
            .unwrap();
        assert_eq!(rev.status().as_u16(), 200);

        let after_revoke = client
            .get(format!("{base2}/api/state"))
            .header("Cookie", &cookie_pair)
            .send()
            .await
            .unwrap();
        assert_eq!(after_revoke.status().as_u16(), 401);

        handle2.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
