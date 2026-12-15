use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;
use url::Url;

use crate::core::models::{BridgeMode, ProxyNode};

const DIAL_TIMEOUT: Duration = Duration::from_secs(12);
const DNS_CACHE_TTL: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpstreamScheme {
    Socks5,
    Http,
}

impl UpstreamScheme {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Socks5 => "socks5",
            Self::Http => "http",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Socks5 => "SOCKS5",
            Self::Http => "HTTP",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedUpstream {
    pub scheme: UpstreamScheme,
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
    pub remark: Option<String>,
}

impl ParsedUpstream {
    pub fn is_ipv6(&self) -> bool {
        self.host.parse::<Ipv6Addr>().is_ok()
    }

    /// 规范化为无备注的标准上游代理 URL（IPv6 自动加方括号，鉴权特殊字符自动百分号编码）。
    pub fn to_canonical_url(&self) -> String {
        let host_part = if self.host.contains(':')
            && !(self.host.starts_with('[') && self.host.ends_with(']'))
        {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        let auth_part = match (
            self.username.as_deref().filter(|s| !s.is_empty()),
            self.password.as_deref().filter(|s| !s.is_empty()),
        ) {
            (Some(u), Some(p)) => format!("{}@{}:", format!("{}:{}", percent_encode_userinfo(u), percent_encode_userinfo(p)), "")
                .trim_end_matches(':')
                .to_string(),
            (Some(u), None) => format!("{}@", percent_encode_userinfo(u)),
            _ => String::new(),
        };
        format!("{}://{}{}:{}", self.scheme.as_str(), auth_part, host_part, self.port)
    }
}

fn percent_encode_userinfo(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        let safe = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~');
        if safe {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn try_decode_base64_utf8(raw: &str) -> Option<String> {
    let clean = raw.trim();
    if clean.len() < 4 {
        return None;
    }
    let decoded = STANDARD
        .decode(clean)
        .or_else(|_| STANDARD_NO_PAD.decode(clean))
        .or_else(|_| URL_SAFE.decode(clean))
        .or_else(|_| URL_SAFE_NO_PAD.decode(clean))
        .ok()?;
    let text = String::from_utf8(decoded).ok()?;
    if text
        .chars()
        .all(|c| !c.is_control() && c != '\u{FFFD}')
    {
        Some(text)
    } else {
        None
    }
}

/// 解析多行或键值描述形式的代理文本（如面板复制的「主机/IP、端口、用户名、密码」）。
fn try_parse_kv_proxy(raw: &str) -> Option<ParsedUpstream> {
    if !raw.contains('\n') && !raw.contains("端口") && !raw.to_ascii_lowercase().contains("port") {
        return None;
    }
    let mut scheme = UpstreamScheme::Socks5;
    let mut host: Option<String> = None;
    let mut port: Option<u16> = None;
    let mut username: Option<String> = None;
    let mut password: Option<String> = None;
    let mut remark: Option<String> = None;

    for line in raw.lines() {
        let l = line.trim();
        if l.is_empty() {
            continue;
        }
        let sep_idx = l
            .find('：')
            .map(|i| (i, '：'.len_utf8()))
            .or_else(|| l.find(':').map(|i| (i, 1)))
            .or_else(|| l.find('=').map(|i| (i, 1)));
        let Some((idx, sep_len)) = sep_idx else {
            continue;
        };
        let key = l[..idx].trim().to_ascii_lowercase();
        let val = l[idx + sep_len..].trim();
        if val.is_empty() {
            continue;
        }
        if key.contains("协议") || key.contains("类型") || key == "scheme" || key == "protocol" || key == "type" {
            let vl = val.to_ascii_lowercase();
            if vl.contains("http") {
                scheme = UpstreamScheme::Http;
            } else if vl.contains("socks") {
                scheme = UpstreamScheme::Socks5;
            }
        } else if key.contains("主机") || key.contains("地址") || key == "ip" || key.contains("host") || key.contains("server") {
            let clean = val.trim_start_matches('[').trim_end_matches(']');
            if let Some((h, p)) = split_host_port_loose(clean) {
                host = Some(h);
                if port.is_none() {
                    port = Some(p);
                }
            } else {
                host = Some(clean.to_string());
            }
        } else if key.contains("端口") || key.contains("port") {
            if let Ok(p) = val.parse::<u16>() {
                port = Some(p);
            }
        } else if key.contains("用户") || key.contains("账号") || key.contains("user") || key == "account" {
            username = Some(val.to_string());
        } else if key.contains("密码") || key.contains("口令") || key.contains("pass") || key == "pwd" {
            password = Some(val.to_string());
        } else if key.contains("备注") || key.contains("名称") || key == "name" || key == "remark" {
            remark = Some(val.to_string());
        }
    }

    Some(ParsedUpstream {
        scheme,
        host: host?,
        port: port?,
        username,
        password,
        remark,
    })
}

fn split_host_port_loose(s: &str) -> Option<(String, u16)> {
    let t = s.trim();
    if let Some(rest) = t.strip_prefix('[') {
        let (h, after) = rest.split_once("]:")?;
        let p = after.parse::<u16>().ok()?;
        return Some((h.to_string(), p));
    }
    if t.matches(':').count() == 1 {
        let (h, p_str) = t.split_once(':')?;
        let p = p_str.parse::<u16>().ok()?;
        if !h.is_empty() {
            return Some((h.to_string(), p));
        }
    }
    None
}

/// 智能解析常见代理格式：
/// - v2ray / Shadowrocket Base64：`socks://base64(user:pass)@host:port#remark`、`socks://base64(user:pass)@[ipv6]:port#remark`
/// - 标准 URL：`socks5://`、`socks5h://`、`socks://`、`http://`、`https://`（支持 `#remark` 与 `[IPv6]`）
/// - 无协议简写：`user:pass@host:port`、`host:port:user:pass`、`[ipv6]:port:user:pass`、`host:port`
/// - 空格/Tab/竖线分隔：`host port user pass`、`host|port|user|pass`
/// - 多行键值对：`IP: ... / 端口: ... / 用户名: ... / 密码: ...`
pub fn parse_upstream_url(raw: &str) -> Result<ParsedUpstream> {
    let trimmed = raw.trim_start_matches('\u{feff}').trim();
    if trimmed.is_empty() {
        bail!("上游代理地址为空");
    }

    // 0. 优先识别多行键值对面板文本
    if let Some(kv) = try_parse_kv_proxy(trimmed) {
        return Ok(kv);
    }

    // 多行输入但非键值对时取第一条非空行
    let single_line = trimmed
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or(trimmed);

    // 1. 兼容 v2ray 整段 Base64：`socks://base64(user:pass@host:port)#remark`
    let mut working = single_line.to_string();
    let mut extracted_remark: Option<String> = None;

    // 仅在包含 `://` 或 `@` 时，将最后一个位于主机段之后的 `#` 识别为备注（避免误切四段明文密码中的 `#`）
    if working.contains("://") || working.contains('@') {
        let after_at = working.rfind('@').map(|i| i + 1).unwrap_or(0);
        if let Some(rel_hash) = working[after_at..].find('#') {
            let hash_idx = after_at + rel_hash;
            let rem = percent_decode(working[hash_idx + 1..].trim());
            if !rem.trim().is_empty() {
                extracted_remark = Some(rem.trim().to_string());
            }
            working = working[..hash_idx].trim().to_string();
        }
    }

    // 若协议头后整个主体无 `@` 且无 `:`（纯 Base64 整段编码），尝试解码
    if let Some((sch, body)) = working.split_once("://") {
        let sch_lower = sch.to_ascii_lowercase();
        if matches!(sch_lower.as_str(), "socks" | "socks5" | "socks5h" | "http" | "https")
            && !body.contains('@')
            && !body.contains(':')
        {
            if let Some(decoded) = try_decode_base64_utf8(body.trim_end_matches('/')) {
                if decoded.contains(':') {
                    working = format!("{sch_lower}://{decoded}");
                }
            }
        }
    }

    // 2. 无协议头时的各种常见简写归一化
    let normalized = if !working.contains("://") {
        // 2a. `[ipv6]:port:user:pass`
        if let Some(rest) = working.strip_prefix('[') {
            if let Some((v6_host, tail)) = rest.split_once("]:") {
                let tail_parts: Vec<&str> = tail.splitn(3, ':').collect();
                if tail_parts.len() == 3 && tail_parts[0].parse::<u16>().is_ok() {
                    format!(
                        "socks5://{}:{}@[{}]:{}",
                        percent_encode_userinfo(tail_parts[1]),
                        percent_encode_userinfo(tail_parts[2]),
                        v6_host,
                        tail_parts[0]
                    )
                } else {
                    format!("socks5://{working}")
                }
            } else {
                format!("socks5://{working}")
            }
        } else {
            // 2b. 空格 / Tab / 竖线分隔的 `host port [user pass]`
            let tokens: Vec<&str> = if working.contains('|') && !working.contains('@') {
                working.split('|').map(str::trim).filter(|s| !s.is_empty()).collect()
            } else if working.contains(char::is_whitespace) && !working.contains('@') {
                working.split_whitespace().collect()
            } else {
                Vec::new()
            };
            if tokens.len() == 4 && tokens[1].parse::<u16>().is_ok() {
                let h = if tokens[0].contains(':') && !tokens[0].starts_with('[') {
                    format!("[{}]", tokens[0])
                } else {
                    tokens[0].to_string()
                };
                format!(
                    "socks5://{}:{}@{}:{}",
                    percent_encode_userinfo(tokens[2]),
                    percent_encode_userinfo(tokens[3]),
                    h,
                    tokens[1]
                )
            } else if tokens.len() == 2 && tokens[1].parse::<u16>().is_ok() {
                let h = if tokens[0].contains(':') && !tokens[0].starts_with('[') {
                    format!("[{}]", tokens[0])
                } else {
                    tokens[0].to_string()
                };
                format!("socks5://{h}:{}", tokens[1])
            } else {
                // 2c. `host:port:user:pass` 四段冒号格式（密码内可含冒号，用 splitn(4, ':')）
                let parts: Vec<&str> = working.splitn(4, ':').collect();
                if !working.contains('@')
                    && parts.len() == 4
                    && !parts[0].is_empty()
                    && parts[1].parse::<u16>().is_ok()
                {
                    format!(
                        "socks5://{}:{}@{}:{}",
                        percent_encode_userinfo(parts[2]),
                        percent_encode_userinfo(parts[3]),
                        parts[0],
                        parts[1]
                    )
                } else {
                    format!("socks5://{working}")
                }
            }
        }
    } else {
        working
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

    let mut username = if url.username().is_empty() {
        None
    } else {
        Some(percent_decode(url.username()))
    };
    let mut password = url.password().map(percent_decode);

    // 3. v2ray / Shadowrocket 格式自动解码：`socks://base64(user:pass)@host:port`
    if password.is_none() {
        if let Some(ref u) = username {
            if let Some(decoded) = try_decode_base64_utf8(u) {
                if let Some((du, dp)) = decoded.split_once(':') {
                    if !du.is_empty() {
                        username = Some(du.to_string());
                        password = Some(dp.to_string());
                    }
                }
            }
        }
    }

    let remark = extracted_remark.or_else(|| {
        url.fragment()
            .map(|f| percent_decode(f).trim().to_string())
            .filter(|s| !s.is_empty())
    });

    Ok(ParsedUpstream {
        scheme,
        host,
        port,
        username,
        password,
        remark,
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

        // v2ray Base64 + IPv6 + #remark 格式
        let p4 = parse_upstream_url(
            "socks://ZGVtb191c2VyOnBhc3MxMjM=@[2001:db8:4:1::1]:1080#demo-sg-v6",
        )
        .unwrap();
        assert_eq!(p4.scheme, UpstreamScheme::Socks5);
        assert_eq!(p4.host, "2001:db8:4:1::1");
        assert_eq!(p4.port, 1080);
        assert_eq!(p4.username.as_deref(), Some("demo_user"));
        assert_eq!(p4.password.as_deref(), Some("pass123"));
        assert_eq!(p4.remark.as_deref(), Some("demo-sg-v6"));
        assert!(p4.is_ipv6());
        assert_eq!(
            p4.to_canonical_url(),
            "socks5://demo_user:pass123@[2001:db8:4:1::1]:1080"
        );

        // [IPv6]:port:user:pass 格式
        let p5 = parse_upstream_url("[2001:db8::9]:12325:alice:p@ss:word").unwrap();
        assert_eq!(p5.host, "2001:db8::9");
        assert_eq!(p5.port, 12325);
        assert_eq!(p5.username.as_deref(), Some("alice"));
        assert_eq!(p5.password.as_deref(), Some("p@ss:word"));
        let roundtrip = parse_upstream_url(&p5.to_canonical_url()).unwrap();
        assert_eq!(roundtrip.password.as_deref(), Some("p@ss:word"));

        // 多行键值对面板文本
        let p6 = parse_upstream_url(
            "协议: HTTP\n主机: 198.51.100.20\n端口: 8080\n用户名: u1\n密码: p1\n备注: jp-home",
        )
        .unwrap();
        assert_eq!(p6.scheme, UpstreamScheme::Http);
        assert_eq!(p6.host, "198.51.100.20");
        assert_eq!(p6.port, 8080);
        assert_eq!(p6.username.as_deref(), Some("u1"));
        assert_eq!(p6.password.as_deref(), Some("p1"));
        assert_eq!(p6.remark.as_deref(), Some("jp-home"));
    }
}
