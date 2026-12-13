use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;
use url::Url;

use crate::core::models::{BridgeMode, ProxyNode};

const DIAL_TIMEOUT: Duration = Duration::from_secs(12);
const DNS_CACHE_TTL: Duration = Duration::from_secs(60);

#[derive(Clone, Debug)]
pub enum UpstreamScheme {
    Socks5,
    Http,
}

#[derive(Clone, Debug)]
pub struct ParsedUpstream {
    pub scheme: UpstreamScheme,
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
}

/// 解析上游代理 URL，支持 `socks5://`、`socks5h://`、`http://` 以及 `host:port:user:pass` 简写。
pub fn parse_upstream_url(raw: &str) -> Result<ParsedUpstream> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("上游代理地址为空");
    }

    // 兼容 `host:port:user:pass` 四段格式（仅当无 scheme 且含 3 个冒号且非 IPv6 时）
    let normalized = if !trimmed.contains("://") {
        let parts: Vec<&str> = trimmed.split(':').collect();
        if parts.len() == 4 && parts[1].parse::<u16>().is_ok() {
            format!("socks5://{}:{}@{}:{}", parts[2], parts[3], parts[0], parts[1])
        } else {
            format!("socks5://{trimmed}")
        }
    } else {
        trimmed.to_string()
    };

    let url = Url::parse(&normalized).with_context(|| format!("无法解析上游代理 URL: {raw}"))?;
    let scheme = match url.scheme().to_ascii_lowercase().as_str() {
        "socks5" | "socks5h" | "socks" => UpstreamScheme::Socks5,
        "http" | "https" => UpstreamScheme::Http,
        other => bail!("不支持的上游代理协议: {other}"),
    };
    let host_raw = url
        .host_str()
        .ok_or_else(|| anyhow!("上游代理缺少主机名: {raw}"))?;
    // url::Url 对 IPv6 字面量会保留方括号，拨号时统一剥离
    let host = host_raw
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_string();
    let port = url
        .port()
        .ok_or_else(|| anyhow!("上游代理缺少端口号: {raw}"))?;

    let username = if url.username().is_empty() {
        None
    } else {
        Some(percent_decode(url.username()))
    };
    let password = url.password().map(percent_decode);

    Ok(ParsedUpstream {
        scheme,
        host,
        port,
        username,
        password,
    })
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex_str, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

#[derive(Clone)]
struct DnsCacheEntry {
    ips: Vec<IpAddr>,
    expires_at: Instant,
}

static DNS_CACHE: OnceLock<Mutex<HashMap<String, DnsCacheEntry>>> = OnceLock::new();

async fn resolve_cached(host: &str) -> Result<Vec<IpAddr>> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(vec![ip]);
    }
    let cache = DNS_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock() {
        if let Some(entry) = guard.get(host) {
            if Instant::now() < entry.expires_at && !entry.ips.is_empty() {
                return Ok(entry.ips.clone());
            }
        }
    }
    let addrs: Vec<IpAddr> = timeout(
        Duration::from_secs(5),
        tokio::net::lookup_host((host, 0u16)),
    )
    .await
    .map_err(|_| anyhow!("DNS 解析超时: {host}"))?
    .with_context(|| format!("DNS 解析失败: {host}"))?
    .map(|sa| sa.ip())
    .collect();
    if addrs.is_empty() {
        bail!("DNS 未返回有效地址: {host}");
    }
    if let Ok(mut guard) = cache.lock() {
        guard.insert(
            host.to_string(),
            DnsCacheEntry {
                ips: addrs.clone(),
                expires_at: Instant::now() + DNS_CACHE_TTL,
            },
        );
    }
    Ok(addrs)
}

/// 解析本机前置跳板（默认 `127.0.0.1:10808`），返回 `(scheme, host, port)`。
fn parse_local_hop(raw: &str) -> Result<(UpstreamScheme, String, u16)> {
    let trimmed = raw.trim();
    if trimmed.contains("://") {
        let parsed = parse_upstream_url(trimmed)?;
        Ok((parsed.scheme, parsed.host, parsed.port))
    } else {
        let sa: SocketAddr = trimmed
            .parse()
            .with_context(|| format!("无效前置 hop 地址: {trimmed}"))?;
        Ok((UpstreamScheme::Socks5, sa.ip().to_string(), sa.port()))
    }
}

/// 按节点有效模式建链：Managed 模式直拨前置 hop + 远端上游；External 模式经本地 `127.0.0.1:<external_port>` 级联转发，均绝不回退直连。
pub async fn dial_through_effective_node(
    node: &ProxyNode,
    target_host: &str,
    target_port: u16,
) -> Result<TcpStream> {
    if node.bridge_mode == BridgeMode::External {
        let ext_port = node.effective_port();
        let mut s = timeout(DIAL_TIMEOUT, TcpStream::connect(("127.0.0.1", ext_port)))
            .await
            .map_err(|_| anyhow!("连接外部本地桥接 127.0.0.1:{ext_port} 超时"))?
            .with_context(|| format!("连接外部本地桥接 127.0.0.1:{ext_port} 失败"))?;
        let _ = s.set_nodelay(true);
        // 先走无认证 SOCKS5（兼容外部本地代理桥），若对端为纯 HTTP 代理再回退 HTTP CONNECT
        match socks5_client_handshake(&mut s, None, None, target_host, target_port).await {
            Ok(()) => return Ok(s),
            Err(socks_err) => {
                let mut s2 = timeout(DIAL_TIMEOUT, TcpStream::connect(("127.0.0.1", ext_port)))
                    .await
                    .map_err(|_| anyhow!("外部桥接 127.0.0.1:{ext_port} SOCKS5 失败({socks_err})，HTTP 重连超时"))?
                    .with_context(|| format!("外部桥接 127.0.0.1:{ext_port} SOCKS5 失败({socks_err})，HTTP 重连失败"))?;
                let _ = s2.set_nodelay(true);
                http_connect_handshake(&mut s2, None, None, target_host, target_port)
                    .await
                    .with_context(|| format!("外部桥接 127.0.0.1:{ext_port} SOCKS5({socks_err}) 与 HTTP CONNECT 均失败"))?;
                return Ok(s2);
            }
        }
    }
    dial_through_node(node, target_host, target_port).await
}

/// 本机直连目标 `(target_host, target_port)`（仅用于 IDE 分流模式下的非 Google / 私网流量）。
pub async fn dial_direct(target_host: &str, target_port: u16) -> Result<TcpStream> {
    let dial_addr = if let Ok(ip) = target_host.parse::<IpAddr>() {
        SocketAddr::new(ip, target_port)
    } else {
        let ips = resolve_cached(target_host).await?;
        SocketAddr::new(ips[0], target_port)
    };
    let s = timeout(DIAL_TIMEOUT, TcpStream::connect(dial_addr))
        .await
        .map_err(|_| anyhow!("本机直连 {target_host}:{target_port} 超时"))?
        .with_context(|| format!("本机直连 {target_host}:{target_port} 失败"))?;
    let _ = s.set_nodelay(true);
    Ok(s)
}

/// 经本机前置通用代理跳板（如 Clash / v2rayN / Xray）转发非 Google 分流流量。
/// 未显式指定协议时先试 SOCKS5，失败自动回退同端口 HTTP CONNECT（兼容混合端口）。
pub async fn dial_through_local_hop(
    hop_raw: &str,
    target_host: &str,
    target_port: u16,
) -> Result<TcpStream> {
    let explicit_scheme = hop_raw.trim().contains("://");
    let (hop_scheme, hop_host, hop_port) = parse_local_hop(hop_raw)?;
    let mut s = timeout(DIAL_TIMEOUT, TcpStream::connect((hop_host.as_str(), hop_port)))
        .await
        .map_err(|_| anyhow!("连接本机跳板 {hop_raw} 超时"))?
        .with_context(|| format!("连接本机跳板 {hop_raw} 失败"))?;
    let _ = s.set_nodelay(true);

    match hop_scheme {
        UpstreamScheme::Socks5 => {
            match socks5_client_handshake(&mut s, None, None, target_host, target_port).await {
                Ok(()) => Ok(s),
                Err(socks_err) if !explicit_scheme => {
                    let mut s2 =
                        timeout(DIAL_TIMEOUT, TcpStream::connect((hop_host.as_str(), hop_port)))
                            .await
                            .map_err(|_| {
                                anyhow!(
                                    "本机跳板 {hop_raw} SOCKS5 失败({socks_err})，HTTP 重连超时"
                                )
                            })?
                            .with_context(|| {
                                format!(
                                    "本机跳板 {hop_raw} SOCKS5 失败({socks_err})，HTTP 重连失败"
                                )
                            })?;
                    let _ = s2.set_nodelay(true);
                    http_connect_handshake(&mut s2, None, None, target_host, target_port)
                        .await
                        .with_context(|| {
                            format!(
                                "本机跳板 {hop_raw} SOCKS5({socks_err}) 与 HTTP CONNECT 均失败"
                            )
                        })?;
                    Ok(s2)
                }
                Err(e) => Err(e).with_context(|| {
                    format!("经本机跳板 {hop_raw} 转发 {target_host}:{target_port} 失败")
                }),
            }
        }
        UpstreamScheme::Http => {
            http_connect_handshake(&mut s, None, None, target_host, target_port)
                .await
                .with_context(|| {
                    format!("经 HTTP 跳板 {hop_raw} 转发 {target_host}:{target_port} 失败")
                })?;
            Ok(s)
        }
    }
}

/// 按节点配置建立到 `(target_host, target_port)` 的上游隧道，绝不回退直连。
pub async fn dial_through_node(
    node: &ProxyNode,
    target_host: &str,
    target_port: u16,
) -> Result<TcpStream> {
    let upstream = parse_upstream_url(&node.upstream_url)?;
    let is_loopback_upstream = upstream.host.eq_ignore_ascii_case("localhost")
        || upstream
            .host
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());

    // 1. 连接到上游代理本身（若上游已是本机回环代理，自动跳过前置 hop 杜绝自环套娃）
    let mut stream = if !is_loopback_upstream {
        if let Some(hop_raw) = node
            .local_hop
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            // 统一经 dial_through_local_hop 透传上游原始主机名/IP（支持 SOCKS5 失败自动回退 HTTP CONNECT，
            // 兼容 Mihomo mixed / Clash / v2rayN / HTTP-only 前置跳板）
            dial_through_local_hop(hop_raw, &upstream.host, upstream.port)
                .await
                .with_context(|| {
                    format!(
                        "经前置跳板 {hop_raw} 穿透至上游 {}:{} 失败",
                        upstream.host, upstream.port
                    )
                })?
        } else {
            let dial_addr = if let Ok(ip) = upstream.host.parse::<IpAddr>() {
                SocketAddr::new(ip, upstream.port)
            } else {
                let ips = resolve_cached(&upstream.host).await?;
                SocketAddr::new(ips[0], upstream.port)
            };
            let s = timeout(DIAL_TIMEOUT, TcpStream::connect(dial_addr))
                .await
                .map_err(|_| anyhow!("直连上游代理 {dial_addr} 超时"))?
                .with_context(|| format!("直连上游代理 {dial_addr} 失败"))?;
            let _ = s.set_nodelay(true);
            s
        }
    } else {
        let dial_addr = if let Ok(ip) = upstream.host.parse::<IpAddr>() {
            SocketAddr::new(ip, upstream.port)
        } else {
            SocketAddr::from(([127, 0, 0, 1], upstream.port))
        };
        let s = timeout(DIAL_TIMEOUT, TcpStream::connect(dial_addr))
            .await
            .map_err(|_| anyhow!("连接本机代理 {dial_addr} 超时"))?
            .with_context(|| format!("连接本机代理 {dial_addr} 失败"))?;
        let _ = s.set_nodelay(true);
        s
    };

    // 2. 纯 IPv6 家宽模式：本地先解析 AAAA 后发送 IPv6 字面量
    let final_target_host = if node.prefer_ipv6_local_dns
        && target_host.parse::<IpAddr>().is_err()
    {
        if let Ok(ips) = resolve_cached(target_host).await {
            if let Some(v6) = ips.into_iter().find(|ip| ip.is_ipv6()) {
                v6.to_string()
            } else {
                target_host.to_string()
            }
        } else {
            target_host.to_string()
        }
    } else {
        target_host.to_string()
    };

    // 3. 在上游代理上发起第二段隧道握手（本机无账密回环代理自动兼容 SOCKS5 ↔ HTTP CONNECT 双协议）
    let can_local_fallback =
        is_loopback_upstream && upstream.username.is_none() && upstream.password.is_none();
    match upstream.scheme {
        UpstreamScheme::Socks5 => {
            if let Err(socks_err) = socks5_client_handshake(
                &mut stream,
                upstream.username.as_deref(),
                upstream.password.as_deref(),
                &final_target_host,
                target_port,
            )
            .await
            {
                if can_local_fallback {
                    let dial_addr = if let Ok(ip) = upstream.host.parse::<IpAddr>() {
                        SocketAddr::new(ip, upstream.port)
                    } else {
                        SocketAddr::from(([127, 0, 0, 1], upstream.port))
                    };
                    let mut s2 = timeout(DIAL_TIMEOUT, TcpStream::connect(dial_addr))
                        .await
                        .map_err(|_| {
                            anyhow!("本机代理 {dial_addr} SOCKS5 失败({socks_err})，HTTP 重连超时")
                        })?
                        .with_context(|| {
                            format!("本机代理 {dial_addr} SOCKS5 失败({socks_err})，HTTP 重连失败")
                        })?;
                    let _ = s2.set_nodelay(true);
                    http_connect_handshake(&mut s2, None, None, &final_target_host, target_port)
                        .await
                        .with_context(|| {
                            format!(
                                "本机代理 {dial_addr} SOCKS5({socks_err}) 与 HTTP CONNECT 均失败"
                            )
                        })?;
                    return Ok(s2);
                }
                return Err(socks_err);
            }
        }
        UpstreamScheme::Http => {
            if let Err(http_err) = http_connect_handshake(
                &mut stream,
                upstream.username.as_deref(),
                upstream.password.as_deref(),
                &final_target_host,
                target_port,
            )
            .await
            {
                if can_local_fallback {
                    let dial_addr = if let Ok(ip) = upstream.host.parse::<IpAddr>() {
                        SocketAddr::new(ip, upstream.port)
                    } else {
                        SocketAddr::from(([127, 0, 0, 1], upstream.port))
                    };
                    let mut s2 = timeout(DIAL_TIMEOUT, TcpStream::connect(dial_addr))
                        .await
                        .map_err(|_| {
                            anyhow!("本机代理 {dial_addr} HTTP 失败({http_err})，SOCKS5 重连超时")
                        })?
                        .with_context(|| {
                            format!("本机代理 {dial_addr} HTTP 失败({http_err})，SOCKS5 重连失败")
                        })?;
                    let _ = s2.set_nodelay(true);
                    socks5_client_handshake(&mut s2, None, None, &final_target_host, target_port)
                        .await
                        .with_context(|| {
                            format!(
                                "本机代理 {dial_addr} HTTP({http_err}) 与 SOCKS5 均失败"
                            )
                        })?;
                    return Ok(s2);
                }
                return Err(http_err);
            }
        }
    }

    Ok(stream)
}

async fn socks5_client_handshake(
    stream: &mut TcpStream,
    username: Option<&str>,
    password: Option<&str>,
    target_host: &str,
    target_port: u16,
) -> Result<()> {
    let has_auth = username.is_some();
    let methods: &[u8] = if has_auth {
        &[0x05, 0x02, 0x00, 0x02]
    } else {
        &[0x05, 0x01, 0x00]
    };

    timeout(DIAL_TIMEOUT, stream.write_all(methods))
        .await
        .map_err(|_| anyhow!("SOCKS5 握手写超时"))??;

    let mut resp = [0u8; 2];
    timeout(DIAL_TIMEOUT, stream.read_exact(&mut resp))
        .await
        .map_err(|_| anyhow!("SOCKS5 握手读超时"))??;
    if resp[0] != 0x05 {
        bail!("上游非 SOCKS5 协议 (ver={})", resp[0]);
    }
    match resp[1] {
        0x00 => {}
        0x02 => {
            let user = username.unwrap_or_default().as_bytes();
            let pass = password.unwrap_or_default().as_bytes();
            if user.len() > 255 || pass.len() > 255 {
                bail!("SOCKS5 用户名或密码超过 255 字节");
            }
            let mut auth_buf = Vec::with_capacity(3 + user.len() + pass.len());
            auth_buf.push(0x01);
            auth_buf.push(user.len() as u8);
            auth_buf.extend_from_slice(user);
            auth_buf.push(pass.len() as u8);
            auth_buf.extend_from_slice(pass);
            timeout(DIAL_TIMEOUT, stream.write_all(&auth_buf))
                .await
                .map_err(|_| anyhow!("SOCKS5 认证发送超时"))??;
            let mut auth_resp = [0u8; 2];
            timeout(DIAL_TIMEOUT, stream.read_exact(&mut auth_resp))
                .await
                .map_err(|_| anyhow!("SOCKS5 认证响应超时"))??;
            if auth_resp[1] != 0x00 {
                bail!("SOCKS5 账密认证失败 (status={})", auth_resp[1]);
            }
        }
        0xFF => bail!("SOCKS5 服务端拒绝所有认证方式"),
        other => bail!("SOCKS5 不支持的认证方式: {other}"),
    }

    // 构造 CONNECT 请求
    let mut req = Vec::with_capacity(64);
    req.extend_from_slice(&[0x05, 0x01, 0x00]);
    if let Ok(v4) = target_host.parse::<Ipv4Addr>() {
        req.push(0x01);
        req.extend_from_slice(&v4.octets());
    } else if let Ok(v6) = target_host.parse::<Ipv6Addr>() {
        req.push(0x04);
        req.extend_from_slice(&v6.octets());
    } else {
        let hb = target_host.as_bytes();
        if hb.len() > 255 {
            bail!("目标域名过长: {target_host}");
        }
        req.push(0x03);
        req.push(hb.len() as u8);
        req.extend_from_slice(hb);
    }
    req.extend_from_slice(&target_port.to_be_bytes());

    timeout(DIAL_TIMEOUT, stream.write_all(&req))
        .await
        .map_err(|_| anyhow!("SOCKS5 CONNECT 发送超时"))??;

    let mut rep_hdr = [0u8; 4];
    timeout(DIAL_TIMEOUT, stream.read_exact(&mut rep_hdr))
        .await
        .map_err(|_| anyhow!("SOCKS5 CONNECT 响应超时"))??;
    if rep_hdr[0] != 0x05 {
        bail!("SOCKS5 CONNECT 响应版本异常: {}", rep_hdr[0]);
    }
    if rep_hdr[1] != 0x00 {
        bail!("SOCKS5 CONNECT 被上游拒绝 (code={})", rep_hdr[1]);
    }

    // 读完剩余 BND.ADDR + BND.PORT
    match rep_hdr[3] {
        0x01 => {
            let mut rest = [0u8; 6];
            timeout(DIAL_TIMEOUT, stream.read_exact(&mut rest)).await??;
        }
        0x04 => {
            let mut rest = [0u8; 18];
            timeout(DIAL_TIMEOUT, stream.read_exact(&mut rest)).await??;
        }
        0x03 => {
            let mut len = [0u8; 1];
            timeout(DIAL_TIMEOUT, stream.read_exact(&mut len)).await??;
            let mut rest = vec![0u8; len[0] as usize + 2];
            timeout(DIAL_TIMEOUT, stream.read_exact(&mut rest)).await??;
        }
        other => bail!("SOCKS5 CONNECT 未知 ATYP: {other}"),
    }

    Ok(())
}

async fn http_connect_handshake(
    stream: &mut TcpStream,
    username: Option<&str>,
    password: Option<&str>,
    target_host: &str,
    target_port: u16,
) -> Result<()> {
    let authority = if target_host.contains(':') {
        format!("[{target_host}]:{target_port}")
    } else {
        format!("{target_host}:{target_port}")
    };
    let mut req = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n");
    if let Some(u) = username {
        let token = STANDARD.encode(format!("{u}:{}", password.unwrap_or_default()));
        req.push_str(&format!("Proxy-Authorization: Basic {token}\r\n"));
    }
    req.push_str("\r\n");

    timeout(DIAL_TIMEOUT, stream.write_all(req.as_bytes()))
        .await
        .map_err(|_| anyhow!("HTTP CONNECT 发送超时"))??;

    let mut buf = Vec::with_capacity(512);
    let mut byte = [0u8; 1];
    loop {
        if buf.len() > 8192 {
            bail!("HTTP CONNECT 响应头过大");
        }
        timeout(DIAL_TIMEOUT, stream.read_exact(&mut byte))
            .await
            .map_err(|_| anyhow!("HTTP CONNECT 响应超时"))??;
        buf.push(byte[0]);
        if buf.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    let header_str = String::from_utf8_lossy(&buf);
    let status_line = header_str.lines().next().unwrap_or_default();
    let code: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    if !(200..300).contains(&code) {
        bail!("上游 HTTP CONNECT 失败: {status_line}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_various_upstreams() {
        let p1 = parse_upstream_url("socks5://demo_user:pass123@198.51.100.10:1080").unwrap();
        assert_eq!(p1.host, "198.51.100.10");
        assert_eq!(p1.port, 1080);
        assert_eq!(p1.username.as_deref(), Some("demo_user"));
        assert_eq!(p1.password.as_deref(), Some("pass123"));

        let p2 = parse_upstream_url("socks5://demo_user:pw@[2001:db8::1]:1080").unwrap();
        assert_eq!(p2.host, "2001:db8::1");
        assert_eq!(p2.port, 1080);

        let p3 = parse_upstream_url("203.0.113.25:8751:testuser:testpass123").unwrap();
        assert_eq!(p3.host, "203.0.113.25");
        assert_eq!(p3.port, 8751);
        assert_eq!(p3.username.as_deref(), Some("testuser"));
        assert_eq!(p3.password.as_deref(), Some("testpass123"));
    }
}
