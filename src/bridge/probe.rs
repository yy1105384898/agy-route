use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use reqwest::{Client, Proxy, redirect::Policy};

use crate::core::models::{ProbeResult, ProxyNode};

/// Antigravity 2.x 启动刷新模型列表的第一跳 Google Cloud Code API 端点（仅做无凭据 TLS + HTTP 可达预检）。
pub const GOOGLE_API_PREFLIGHT_URL: &str =
    "https://daily-cloudcode-pa.googleapis.com/v1internal:loadCodeAssist";

/// 托管重启 / 启动 / 切号前出口连通预检默认超时（秒）。
pub const DEFAULT_PREFLIGHT_TIMEOUT_SECS: u64 = 6;

/// 控制面 HTTP 请求与外部进程出站路由目标。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProxyTarget {
    /// 走账号专属本地桥接端口（127.0.0.1:<port>）
    LocalPort(u16),
    /// 账号代理出口已关闭，直接走前置代理（如 127.0.0.1:7890 / socks5://127.0.0.1:10808 / http://...）
    LocalHop(String),
    /// 账号代理出口已关闭且前置代理为直连，交由系统网络 / TUN 直出
    Direct,
}

impl ProxyTarget {
    /// 从设置中的 `default_local_hop` 构建出站目标（空字符串返回 `Direct`）。
    pub fn from_hop_setting(raw_hop: &str) -> Self {
        let norm = crate::bridge::normalize_local_hop_input(raw_hop);
        if norm.is_empty() {
            Self::Direct
        } else {
            Self::LocalHop(norm)
        }
    }

    /// 解析 `reqwest` 使用的代理 URL（`Direct` 返回 `None` 表示跟随系统网络/直连）。
    pub fn reqwest_proxy_url(&self) -> Option<String> {
        match self {
            Self::LocalPort(port) => Some(format!("http://127.0.0.1:{port}")),
            Self::LocalHop(raw) => {
                let t = raw.trim();
                if t.is_empty() {
                    return None;
                }
                if let Some(rest) = t.strip_prefix("socks5://") {
                    Some(format!("socks5h://{rest}"))
                } else if let Some(rest) = t.strip_prefix("socks://") {
                    Some(format!("socks5h://{rest}"))
                } else if t.contains("://") {
                    Some(t.to_string())
                } else {
                    // 常见纯 SOCKS5 本地端口默认用 socks5h://，其余（如 Clash 7890/7897 混合端口）用 http://
                    let port = t
                        .rsplit_once(':')
                        .and_then(|(_, p)| p.parse::<u16>().ok())
                        .unwrap_or(0);
                    if matches!(port, 1080 | 10808 | 6153) {
                        Some(format!("socks5h://{t}"))
                    } else {
                        Some(format!("http://{t}"))
                    }
                }
            }
            Self::Direct => None,
        }
    }

    /// 返回适合注入 `HTTP_PROXY` / `HTTPS_PROXY` / `ALL_PROXY` 的代理 URL（`Direct` 返回 `None`）。
    pub fn env_proxy_url(&self) -> Option<String> {
        match self {
            Self::LocalPort(port) => Some(format!("http://127.0.0.1:{port}")),
            Self::LocalHop(raw) => {
                let t = raw.trim();
                if t.is_empty() {
                    None
                } else if t.contains("://") {
                    Some(t.to_string())
                } else {
                    Some(format!("http://{t}"))
                }
            }
            Self::Direct => None,
        }
    }

    /// 返回适合日志与提示文案展示的简短标签。
    pub fn display_label(&self) -> String {
        match self {
            Self::LocalPort(port) => format!("127.0.0.1:{port}"),
            Self::LocalHop(raw) => format!("前置代理 {raw}"),
            Self::Direct => "本机直连".to_string(),
        }
    }
}

/// 按出站目标构建 HTTP Client：
/// - `LocalPort` / `LocalHop`：严格绑定指定代理并禁用系统代理回退；
/// - `Direct`：不硬编码代理，跟随系统网络 / TUN 直出。
pub fn build_http_client_for_target(target: &ProxyTarget, timeout_secs: u64) -> Result<Client> {
    let mut builder = Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(timeout_secs));
    if let Some(proxy_url) = target.reqwest_proxy_url() {
        let proxy = Proxy::all(&proxy_url)
            .map_err(|e| anyhow!("构造代理 {proxy_url} 失败: {e}"))?;
        builder = builder.no_proxy().proxy(proxy);
    }
    builder
        .build()
        .map_err(|e| anyhow!("构建 HTTP Client 失败: {e}"))
}

/// 构建严格绑定至指定本地桥接端口的纯净 HTTP Client（禁用系统代理回退，杜绝直连泄露）。
pub fn build_bound_http_client(local_port: u16, timeout_secs: u64) -> Result<Client> {
    build_http_client_for_target(&ProxyTarget::LocalPort(local_port), timeout_secs)
}

/// 经指定出站目标快速验证目标 URL 的真实 TLS 握手与 HTTP 首包可达性。
pub async fn preflight_url_for_target(
    target: &ProxyTarget,
    url: &str,
    timeout_secs: u64,
) -> Result<u64> {
    let effective_timeout = timeout_secs.max(1);
    let connect_timeout = effective_timeout.min(5).max(1);
    let mut builder = Client::builder()
        .redirect(Policy::none())
        .connect_timeout(Duration::from_secs(connect_timeout))
        .timeout(Duration::from_secs(effective_timeout));
    if let Some(proxy_url) = target.reqwest_proxy_url() {
        let proxy = Proxy::all(&proxy_url)
            .map_err(|e| anyhow!("构造代理 {proxy_url} 失败: {e}"))?;
        builder = builder.no_proxy().proxy(proxy);
    }
    let client = builder
        .build()
        .map_err(|e| anyhow!("构建预检 HTTP Client 失败: {e}"))?;

    let is_https = url.trim().to_ascii_lowercase().starts_with("https://");
    let label = target.display_label();
    let start = Instant::now();
    let send_res = tokio::time::timeout(
        Duration::from_secs(effective_timeout.saturating_add(1)),
        client.get(url).send(),
    )
    .await;

    match send_res {
        Ok(Ok(resp)) => {
            let status = resp.status().as_u16();
            if !is_https && matches!(status, 502 | 503 | 504) {
                bail!("代理 {label} 返回网关异常 HTTP {status}");
            }
            Ok(start.elapsed().as_millis() as u64)
        }
        Ok(Err(e)) => {
            if e.is_timeout() {
                bail!(
                    "经 {label} 访问 Google API 超时（>{effective_timeout}s，上游节点可能已失效或 TLS 握手挂死）"
                );
            }
            if e.is_connect() {
                bail!("经 {label} 建立代理隧道或 TLS 握手失败: {e}");
            }
            bail!("经 {label} 访问 Google API 失败: {e}");
        }
        Err(_) => {
            bail!("经 {label} 访问 Google API 超时（>{effective_timeout}s，上游节点无响应）");
        }
    }
}

/// 经指定出站目标快速验证到 Google Cloud Code API 的真实 TLS 握手与 HTTP 响应可达性。
pub async fn preflight_google_api_for_target(
    target: &ProxyTarget,
    timeout_secs: u64,
) -> Result<u64> {
    preflight_url_for_target(target, GOOGLE_API_PREFLIGHT_URL, timeout_secs).await
}

/// 经指定本地代理端口快速验证目标 URL 的真实代理隧道、TLS 握手与 HTTP 首包可达性。
pub async fn preflight_url_via_port(
    local_port: u16,
    url: &str,
    timeout_secs: u64,
) -> Result<u64> {
    preflight_url_for_target(&ProxyTarget::LocalPort(local_port), url, timeout_secs).await
}

/// 经指定本地代理端口快速验证到 Google Cloud Code API 的真实 TLS 握手与 HTTP 响应可达性。
/// - 不携带任何账号凭据，零封号/刷号风险；
/// - 只要在超时内完成代理隧道 + TLS 握手并收到 HTTP 状态码（含 401/404），即视为链路健康；
/// - 若出现代理拒绝、连接超时、TLS 握手超时或 EOF，则返回明确错误原因供 Fail-Closed 门禁阻断重启。
pub async fn preflight_google_api_via_port(local_port: u16, timeout_secs: u64) -> Result<u64> {
    preflight_url_via_port(local_port, GOOGLE_API_PREFLIGHT_URL, timeout_secs).await
}

/// 经指定代理节点的有效本地端口（Managed `:109XX` 或 External `:108XX`）执行 Google API 快速预检。
pub async fn preflight_proxy_node_google_api(node: &ProxyNode, timeout_secs: u64) -> Result<u64> {
    let port = node.effective_port();
    preflight_google_api_via_port(port, timeout_secs)
        .await
        .map_err(|e| anyhow!("出口「{}」(:{port}) 预检未通过: {e}", node.name))
}

/// 按需对单个出口节点执行出口 IP、延迟、Google 送中（searchdomaincheck）、OAuth 与 SOCKS5 双协议连通性探测。
pub async fn probe_node_via_bridge(node: &ProxyNode) -> ProbeResult {
    let checked_at = chrono::Utc::now().timestamp();
    let effective_port = node.effective_port();
    let proxy_url = format!("http://127.0.0.1:{effective_port}");

    let client = match Proxy::all(&proxy_url).and_then(|p| {
        Client::builder()
            .no_proxy()
            .proxy(p)
            .redirect(Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(15))
            .build()
    }) {
        Ok(c) => c,
        Err(e) => {
            return ProbeResult {
                proxy_id: node.id.clone(),
                local_port: effective_port,
                ok: false,
                egress_ip: None,
                latency_ms: None,
                hk_redirected: None,
                google_oauth_ok: false,
                socks5_ok: None,
                detail: format!("客户端构建失败: {e}"),
                checked_at,
            };
        }
    };

    // 1. 实测公网出口 IP 与延迟（HTTP CONNECT 路径，多源兜底防单一探测站抖动）
    let start = Instant::now();
    let ip_endpoints = [
        "https://api64.ipify.org",
        "https://api.ipify.org",
        "https://ifconfig.me/ip",
    ];
    let mut egress_ip: Option<String> = None;
    let mut last_ip_err: Option<String> = None;
    for ep in ip_endpoints {
        match client.get(ep).send().await {
            Ok(resp) if resp.status().is_success() => {
                let text = resp.text().await.unwrap_or_default().trim().to_string();
                if !text.is_empty() && text.len() <= 64 {
                    egress_ip = Some(text);
                    break;
                }
                last_ip_err = Some(format!("{ep} 返回空响应"));
            }
            Ok(resp) => {
                last_ip_err = Some(format!("{ep} 返回 HTTP {}", resp.status()));
            }
            Err(e) => {
                last_ip_err = Some(format!("出口探测连接失败: {e}"));
            }
        }
    }
    if egress_ip.is_none() {
        return ProbeResult {
            proxy_id: node.id.clone(),
            local_port: effective_port,
            ok: false,
            egress_ip: None,
            latency_ms: None,
            hk_redirected: None,
            google_oauth_ok: false,
            socks5_ok: None,
            detail: last_ip_err.unwrap_or_else(|| "出口 IP 探测失败".into()),
            checked_at,
        };
    }
    let latency_ms = start.elapsed().as_millis() as u64;

    // 2. Google 送中精准检测：访问 searchdomaincheck，302 跳转 google.com.hk 即实锤送中
    let (hk_redirected, hk_note) = match client
        .get("https://www.google.com/searchdomaincheck")
        .send()
        .await
    {
        Ok(resp) => {
            let status = resp.status().as_u16();
            let loc = resp
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_ascii_lowercase();
            if (300..400).contains(&status)
                && (loc.contains("google.com.hk") || loc.contains("hkredirect"))
            {
                (Some(true), format!("已送中 (HTTP {status} -> .hk)"))
            } else {
                (Some(false), format!("未送中 (HTTP {status})"))
            }
        }
        Err(e) => (None, format!("送中检测超时/失败: {e}")),
    };

    // 3. Google OAuth 端点可达性校验
    let google_oauth_ok = client
        .get("https://oauth2.googleapis.com")
        .send()
        .await
        .is_ok();

    // 4. 同端口 SOCKS5h 双协议验证（确认 Camoufox/curl 复用同一桥接端口同样畅通）
    let socks5_url = format!("socks5h://127.0.0.1:{effective_port}");
    let socks5_ok = match Proxy::all(&socks5_url).and_then(|p| {
        Client::builder()
            .no_proxy()
            .proxy(p)
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(10))
            .build()
    }) {
        Ok(sc) => Some(sc.get("https://api64.ipify.org").send().await.is_ok()),
        Err(_) => Some(false),
    };

    let ip_disp = egress_ip.as_deref().unwrap_or("-");
    let ok = egress_ip.is_some() && google_oauth_ok;
    let proto_note = if socks5_ok == Some(true) {
        "HTTP+SOCKS5 双协议✓"
    } else {
        "HTTP✓ / SOCKS5异常"
    };
    let detail = format!(
        "出口 {ip_disp} · {latency_ms}ms · {hk_note} · OAuth {} · {proto_note}",
        if google_oauth_ok { "可达" } else { "不可达" }
    );

    ProbeResult {
        proxy_id: node.id.clone(),
        local_port: effective_port,
        ok,
        egress_ip,
        latency_ms: Some(latency_ms),
        hk_redirected,
        google_oauth_ok,
        socks5_ok,
        detail,
        checked_at,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn preflight_rejects_closed_port_quickly() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed_port = listener.local_addr().unwrap().port();
        drop(listener);

        let start = Instant::now();
        let res = preflight_google_api_via_port(closed_port, 2).await;
        assert!(res.is_err(), "closed proxy port must fail preflight");
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "closed port should fail fast without hanging"
        );
    }

    #[tokio::test]
    async fn preflight_times_out_on_blackhole_proxy() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let hold = tokio::spawn(async move {
            if let Ok((_stream, _)) = listener.accept().await {
                tokio::time::sleep(Duration::from_secs(10)).await;
            }
        });

        let start = Instant::now();
        let res = preflight_google_api_via_port(port, 1).await;
        hold.abort();

        assert!(res.is_err(), "blackhole proxy must fail preflight on timeout");
        assert!(
            start.elapsed() < Duration::from_secs(4),
            "timeout guard must bound preflight duration"
        );
    }

    #[tokio::test]
    async fn preflight_rejects_connect_502_proxy_error() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let srv = tokio::spawn(async move {
            if let Ok((mut s, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf).await;
                let _ = s
                    .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .await;
            }
        });

        let res = preflight_google_api_via_port(port, 3).await;
        let _ = srv.await;
        assert!(res.is_err(), "HTTP CONNECT 502 must be rejected");
    }

    #[tokio::test]
    async fn preflight_accepts_401_and_404_http_responses_from_target() {
        for status_line in ["401 Unauthorized", "404 Not Found"] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let resp = format!(
                "HTTP/1.1 {status_line}\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
            );
            let srv = tokio::spawn(async move {
                if let Ok((mut s, _)) = listener.accept().await {
                    let mut buf = [0u8; 1024];
                    let _ = s.read(&mut buf).await;
                    let _ = s.write_all(resp.as_bytes()).await;
                }
            });

            let res = preflight_url_via_port(port, "http://example.invalid/v1internal:loadCodeAssist", 3).await;
            let _ = srv.await;
            assert!(
                res.is_ok(),
                "HTTP {status_line} from upstream should be treated as reachable, got: {res:?}"
            );
        }
    }

    #[tokio::test]
    async fn preflight_rejects_plain_http_502_from_proxy() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let srv = tokio::spawn(async move {
            if let Ok((mut s, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf).await;
                let _ = s
                    .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .await;
            }
        });

        let res = preflight_url_via_port(port, "http://example.invalid/check", 3).await;
        let _ = srv.await;
        assert!(res.is_err(), "plain HTTP 502 from proxy must be rejected");
    }
}
