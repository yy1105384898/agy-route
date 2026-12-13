use std::collections::VecDeque;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use serde::Serialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{RwLock, watch};
use tokio::time::timeout;
use url::Url;

use crate::bridge::split::{IdeSplitPolicy, OutboundDecision};
use crate::bridge::upstream::{
    dial_direct, dial_through_effective_node, dial_through_local_hop, dial_through_node,
};
use crate::core::models::{BridgeMode, ProxyNode};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_RECENT_HOSTS: usize = 200;

/// 单条桥接最近转发过的目标主机记录（让用户直观验证流量走桥零漏流及分流路线）。
#[derive(Clone, Debug, Serialize)]
pub struct RecentHostHit {
    pub proto: String,
    pub target: String,
    #[serde(default)]
    pub route: String,
    #[serde(default)]
    pub egress: String,
    pub ok: bool,
    pub timestamp: i64,
}

#[derive(Default)]
pub struct BridgeStats {
    pub active_conns: AtomicUsize,
    pub total_conns: AtomicU64,
    pub failed_conns: AtomicU64,
    pub split_account_conns: AtomicU64,
    pub split_bypass_conns: AtomicU64,
    pub bytes_tx: AtomicU64,
    pub bytes_rx: AtomicU64,
    pub last_error: RwLock<Option<String>>,
    pub recent_hosts: RwLock<VecDeque<RecentHostHit>>,
}

impl BridgeStats {
    pub async fn record_host(
        &self,
        proto: &str,
        target: String,
        route: &str,
        egress: String,
        ok: bool,
    ) {
        let mut q = self.recent_hosts.write().await;
        q.push_front(RecentHostHit {
            proto: proto.to_string(),
            target,
            route: route.to_string(),
            egress,
            ok,
            timestamp: chrono::Utc::now().timestamp(),
        });
        while q.len() > MAX_RECENT_HOSTS {
            q.pop_back();
        }
    }
}

#[derive(Clone, Debug)]
pub struct BridgeStatusSnapshot {
    pub proxy_id: String,
    pub local_port: u16,
    pub bridge_mode: BridgeMode,
    pub listening: bool,
    pub active_conns: usize,
    pub total_conns: u64,
    pub failed_conns: u64,
    pub bytes_tx: u64,
    pub bytes_rx: u64,
    pub last_error: Option<String>,
    pub recent_hosts: Vec<RecentHostHit>,
}

/// IDE 动态路由当前目标（每次切号原子替换，旧 generation 的 cancel_tx 会立即断开残留长连接）。
#[derive(Clone)]
pub struct IdeRouteEntry {
    pub account_id: String,
    pub account_email: String,
    pub node: ProxyNode,
    pub generation: u64,
    pub cancel_tx: watch::Sender<bool>,
}

/// IDE 动态路由运行态快照（供 Dashboard、控制 API 与 CLI 实时观测验证零漏流）。
#[derive(Clone, Debug, Default, Serialize)]
pub struct IdeRouterSnapshot {
    pub port: u16,
    pub listening: bool,
    pub account_id: Option<String>,
    pub account_email: Option<String>,
    pub proxy_id: Option<String>,
    pub proxy_name: Option<String>,
    pub proxy_port: Option<u16>,
    pub egress_ip: Option<String>,
    pub generation: u64,
    pub active_conns: usize,
    pub total_conns: u64,
    pub failed_conns: u64,
    pub route_mode: String,
    pub split_fallback: String,
    pub split_account_conns: u64,
    pub split_bypass_conns: u64,
    pub bytes_tx: u64,
    pub bytes_rx: u64,
    pub last_error: Option<String>,
    pub recent_hosts: Vec<RecentHostHit>,
}

/// 在 `127.0.0.1:<port>` 启动 IDE 专属免 TUN 动态路由监听（双协议 HTTP CONNECT + SOCKS5）。
/// 支持「分流模式」（Google 生态走账号出口、其余走跳板/直连）与「全局模式」（全量走账号出口）；
/// 凡判定走账号出口的流量，未绑定/禁用/送中时一律 Fail-Closed 拒连，绝不回退直连。
pub async fn spawn_ide_router_listener(
    port: u16,
    route_slot: Arc<RwLock<Option<IdeRouteEntry>>>,
    policy_slot: Arc<RwLock<IdeSplitPolicy>>,
) -> Result<(watch::Sender<bool>, Arc<BridgeStats>, u16)> {
    let bind_addr = format!("127.0.0.1:{port}");
    let listener = TcpListener::bind(&bind_addr)
        .await
        .map_err(|e| anyhow!("绑定 IDE 动态路由端口 {bind_addr} 失败: {e}"))?;
    let actual_port = listener.local_addr()?.port();

    let (stop_tx, mut stop_rx) = watch::channel(false);
    let stats = Arc::new(BridgeStats::default());
    let stats_bg = stats.clone();

    tokio::spawn(async move {
        loop {
            tokio::select! {
                res = stop_rx.changed() => {
                    if res.is_err() || *stop_rx.borrow() {
                        break;
                    }
                }
                accept_res = listener.accept() => {
                    match accept_res {
                        Ok((stream, _peer)) => {
                            let _ = stream.set_nodelay(true);
                            let slot = route_slot.clone();
                            let p_slot = policy_slot.clone();
                            let st = stats_bg.clone();
                            tokio::spawn(async move {
                                st.active_conns.fetch_add(1, Ordering::Relaxed);
                                st.total_conns.fetch_add(1, Ordering::Relaxed);
                                let route = slot.read().await.clone();
                                let policy = p_slot.read().await.clone();
                                let res = if !policy.proxy_egress_enabled {
                                    // 账号代理出口已关闭：跳过账号节点绑定检查，直接按分流策略走前置代理或本机直连
                                    handle_client_routed(stream, None, &st, true, Some(policy), None).await
                                } else if policy.is_global() {
                                    match route {
                                        None => reject_fail_closed(stream, &st, "IDE 动态路由尚未绑定任何账号出口（Fail-Closed 已拒连）").await,
                                        Some(entry) if !entry.node.enabled => {
                                            reject_fail_closed(stream, &st, &format!("出口 {} 已被禁用（Fail-Closed 已拒连）", entry.node.name)).await
                                        }
                                        Some(entry) if entry.node.hk_redirected == Some(true) => {
                                            reject_fail_closed(stream, &st, &format!("出口 {} 已标记送中（Fail-Closed 已拒连）", entry.node.name)).await
                                        }
                                        Some(entry) => {
                                            let cancel_rx = entry.cancel_tx.subscribe();
                                            handle_client_routed(stream, Some(entry.node), &st, true, Some(policy), Some(cancel_rx)).await
                                        }
                                    }
                                } else {
                                    let (node_opt, cancel_rx) = match route {
                                        Some(entry) => {
                                            let crx = entry.cancel_tx.subscribe();
                                            (Some(entry.node), Some(crx))
                                        }
                                        None => (None, None),
                                    };
                                    handle_client_routed(stream, node_opt, &st, true, Some(policy), cancel_rx).await
                                };
                                if let Err(err) = res {
                                    st.failed_conns.fetch_add(1, Ordering::Relaxed);
                                    let mut err_slot = st.last_error.write().await;
                                    *err_slot = Some(err.to_string());
                                    tracing::debug!(port = actual_port, error = %err, "ide router connection ended");
                                }
                                st.active_conns.fetch_sub(1, Ordering::Relaxed);
                            });
                        }
                        Err(e) => {
                            tracing::warn!(port = actual_port, error = %e, "ide router accept error");
                            tokio::time::sleep(Duration::from_millis(100)).await;
                        }
                    }
                }
            }
        }
        tracing::info!(port = actual_port, "ide router listener stopped");
    });

    Ok((stop_tx, stats, actual_port))
}

async fn reject_fail_closed(
    mut client: TcpStream,
    stats: &Arc<BridgeStats>,
    reason: &str,
) -> Result<()> {
    let mut first = [0u8; 1];
    if let Ok(Ok(n)) = timeout(Duration::from_millis(800), client.peek(&mut first)).await {
        if n > 0 && first[0] == 0x05 {
            // 最小 SOCKS5 拒连回复（不触发直连）
            let mut hdr = [0u8; 2];
            if timeout(Duration::from_millis(500), client.read_exact(&mut hdr)).await.is_ok() {
                let mut m = vec![0u8; hdr[1] as usize];
                let _ = timeout(Duration::from_millis(500), client.read_exact(&mut m)).await;
                let _ = client.write_all(&[0x05, 0x00]).await;
                let mut req_drain = [0u8; 264];
                let _ = timeout(Duration::from_millis(300), client.read(&mut req_drain)).await;
                let _ = client
                    .write_all(&[0x05, 0x02, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                    .await;
            }
        } else {
            // 先消费客户端发来的 HTTP 请求头，避免 Windows TCP 因未读缓冲发 RST 冲掉 503 响应
            let mut drain = [0u8; 2048];
            let _ = timeout(Duration::from_millis(500), client.read(&mut drain)).await;
            let _ = client
                .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await;
        }
        let _ = client.shutdown().await;
    }
    stats
        .record_host("BLOCKED", reason.to_string(), "blocked", "fail-closed".into(), false)
        .await;
    bail!("{reason}")
}

/// 在 `127.0.0.1:<local_port>` 启动双协议（HTTP CONNECT + SOCKS5）本地桥接监听。
pub async fn spawn_bridge_listener(
    node: ProxyNode,
) -> Result<(watch::Sender<bool>, Arc<BridgeStats>, u16)> {
    let bind_addr = format!("127.0.0.1:{}", node.local_port);
    // 重建同端口桥接（如切换前置跳板）时，Windows 上旧 listener 释放端口可能延迟数毫秒，短重试规避 AddrInUse 竞态
    let mut last_err = None;
    let mut listener_opt = None;
    for attempt in 0..15 {
        match TcpListener::bind(&bind_addr).await {
            Ok(l) => {
                listener_opt = Some(l);
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse && attempt < 14 => {
                last_err = Some(e);
                tokio::time::sleep(std::time::Duration::from_millis(30)).await;
            }
            Err(e) => {
                last_err = Some(e);
                break;
            }
        }
    }
    let listener = listener_opt.ok_or_else(|| {
        anyhow!(
            "绑定本地桥接端口 {bind_addr} 失败: {}",
            last_err
                .map(|e| e.to_string())
                .unwrap_or_else(|| "未知错误".into())
        )
    })?;
    let actual_port = listener.local_addr()?.port();

    let (stop_tx, mut stop_rx) = watch::channel(false);
    let stats = Arc::new(BridgeStats::default());
    let stats_bg = stats.clone();
    let node_arc = Arc::new(node);

    tokio::spawn(async move {
        loop {
            tokio::select! {
                res = stop_rx.changed() => {
                    if res.is_err() || *stop_rx.borrow() {
                        break;
                    }
                }
                accept_res = listener.accept() => {
                    match accept_res {
                        Ok((stream, _peer)) => {
                            let _ = stream.set_nodelay(true);
                            let n = node_arc.clone();
                            let st = stats_bg.clone();
                            let cancel = stop_rx.clone();
                            tokio::spawn(async move {
                                st.active_conns.fetch_add(1, Ordering::Relaxed);
                                st.total_conns.fetch_add(1, Ordering::Relaxed);
                                if let Err(err) = handle_client_routed(stream, Some((*n).clone()), &st, false, None, Some(cancel)).await {
                                    st.failed_conns.fetch_add(1, Ordering::Relaxed);
                                    let mut slot = st.last_error.write().await;
                                    *slot = Some(err.to_string());
                                    tracing::debug!(
                                        proxy = %n.name,
                                        port = n.local_port,
                                        error = %err,
                                        "bridge connection closed with error"
                                    );
                                }
                                st.active_conns.fetch_sub(1, Ordering::Relaxed);
                            });
                        }
                        Err(e) => {
                            tracing::warn!(port = actual_port, error = %e, "bridge accept error");
                            tokio::time::sleep(Duration::from_millis(100)).await;
                        }
                    }
                }
            }
        }
        tracing::info!(port = actual_port, "bridge listener stopped");
    });

    Ok((stop_tx, stats, actual_port))
}

async fn pump_bidirectional(
    client: &mut TcpStream,
    upstream: &mut TcpStream,
    stats: &Arc<BridgeStats>,
    cancel_rx: Option<watch::Receiver<bool>>,
) {
    match cancel_rx {
        Some(mut rx) => {
            if *rx.borrow() {
                return;
            }
            tokio::select! {
                res = tokio::io::copy_bidirectional(client, upstream) => {
                    if let Ok((tx, rx_bytes)) = res {
                        stats.bytes_tx.fetch_add(tx, Ordering::Relaxed);
                        stats.bytes_rx.fetch_add(rx_bytes, Ordering::Relaxed);
                    }
                }
                _ = async {
                    while rx.changed().await.is_ok() {
                        if *rx.borrow() {
                            break;
                        }
                    }
                } => {
                    let _ = client.shutdown().await;
                    let _ = upstream.shutdown().await;
                }
            }
        }
        None => {
            if let Ok((tx, rx_bytes)) = tokio::io::copy_bidirectional(client, upstream).await {
                stats.bytes_tx.fetch_add(tx, Ordering::Relaxed);
                stats.bytes_rx.fetch_add(rx_bytes, Ordering::Relaxed);
            }
        }
    }
}

async fn dial_target(
    node: &ProxyNode,
    target_host: &str,
    target_port: u16,
    use_effective: bool,
) -> Result<TcpStream> {
    if use_effective {
        dial_through_effective_node(node, target_host, target_port).await
    } else {
        dial_through_node(node, target_host, target_port).await
    }
}

enum DialError {
    FailClosed(String),
    Upstream(anyhow::Error),
}

async fn dial_with_policy(
    node: Option<&ProxyNode>,
    policy: Option<&IdeSplitPolicy>,
    target_host: &str,
    target_port: u16,
    use_effective: bool,
    stats: &Arc<BridgeStats>,
) -> std::result::Result<(TcpStream, &'static str, String), (DialError, &'static str, String)> {
    let decision = match policy {
        Some(p) => p.decide(target_host),
        None => OutboundDecision::AccountProxy,
    };
    match decision {
        OutboundDecision::AccountProxy => {
            let Some(n) = node else {
                return Err((
                    DialError::FailClosed(
                        "IDE 动态路由尚未绑定账号出口（Fail-Closed 已拒连）".into(),
                    ),
                    "blocked",
                    "未绑出口".into(),
                ));
            };
            if !n.enabled {
                return Err((
                    DialError::FailClosed(format!("出口 {} 已被禁用（Fail-Closed 已拒连）", n.name)),
                    "blocked",
                    n.name.clone(),
                ));
            }
            if n.hk_redirected == Some(true) {
                return Err((
                    DialError::FailClosed(format!(
                        "出口 {} 已标记送中（Fail-Closed 已拒连）",
                        n.name
                    )),
                    "blocked",
                    n.name.clone(),
                ));
            }
            stats.split_account_conns.fetch_add(1, Ordering::Relaxed);
            match dial_target(n, target_host, target_port, use_effective).await {
                Ok(s) => Ok((s, "account", n.name.clone())),
                Err(e) => Err((DialError::Upstream(e), "account", n.name.clone())),
            }
        }
        OutboundDecision::LocalHop(hop) => {
            stats.split_bypass_conns.fetch_add(1, Ordering::Relaxed);
            match dial_through_local_hop(&hop, target_host, target_port).await {
                Ok(s) => Ok((s, "hop", hop)),
                Err(e) => Err((DialError::Upstream(e), "hop", hop)),
            }
        }
        OutboundDecision::Direct => {
            stats.split_bypass_conns.fetch_add(1, Ordering::Relaxed);
            match dial_direct(target_host, target_port).await {
                Ok(s) => Ok((s, "direct", "direct".into())),
                Err(e) => Err((DialError::Upstream(e), "direct", "direct".into())),
            }
        }
    }
}

async fn handle_client_routed(
    client: TcpStream,
    node: Option<ProxyNode>,
    stats: &Arc<BridgeStats>,
    use_effective: bool,
    policy: Option<IdeSplitPolicy>,
    cancel_rx: Option<watch::Receiver<bool>>,
) -> Result<()> {
    let mut first = [0u8; 1];
    let n = timeout(HANDSHAKE_TIMEOUT, client.peek(&mut first))
        .await
        .map_err(|_| anyhow!("本地客户端首包超时"))??;
    if n == 0 {
        return Ok(());
    }

    if first[0] == 0x05 {
        handle_socks5(
            client,
            node.as_ref(),
            stats,
            use_effective,
            policy.as_ref(),
            cancel_rx,
        )
        .await
    } else {
        handle_http(
            client,
            node.as_ref(),
            stats,
            use_effective,
            policy.as_ref(),
            cancel_rx,
        )
        .await
    }
}

async fn handle_socks5(
    mut client: TcpStream,
    node: Option<&ProxyNode>,
    stats: &Arc<BridgeStats>,
    use_effective: bool,
    policy: Option<&IdeSplitPolicy>,
    cancel_rx: Option<watch::Receiver<bool>>,
) -> Result<()> {
    let mut hdr = [0u8; 2];
    timeout(HANDSHAKE_TIMEOUT, client.read_exact(&mut hdr)).await??;
    if hdr[0] != 0x05 {
        bail!("非法 SOCKS5 版本字节");
    }
    let nmethods = hdr[1] as usize;
    let mut methods = vec![0u8; nmethods];
    timeout(HANDSHAKE_TIMEOUT, client.read_exact(&mut methods)).await??;

    // 本地端口无认证
    client.write_all(&[0x05, 0x00]).await?;

    let mut req_hdr = [0u8; 4];
    timeout(HANDSHAKE_TIMEOUT, client.read_exact(&mut req_hdr)).await??;
    if req_hdr[0] != 0x05 || req_hdr[1] != 0x01 {
        let _ = client
            .write_all(&[0x05, 0x07, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
            .await;
        bail!("仅支持 SOCKS5 CONNECT 命令 (cmd={})", req_hdr[1]);
    }

    let target_host = match req_hdr[3] {
        0x01 => {
            let mut ip = [0u8; 4];
            timeout(HANDSHAKE_TIMEOUT, client.read_exact(&mut ip)).await??;
            Ipv4Addr::from(ip).to_string()
        }
        0x04 => {
            let mut ip = [0u8; 16];
            timeout(HANDSHAKE_TIMEOUT, client.read_exact(&mut ip)).await??;
            Ipv6Addr::from(ip).to_string()
        }
        0x03 => {
            let mut len = [0u8; 1];
            timeout(HANDSHAKE_TIMEOUT, client.read_exact(&mut len)).await??;
            let mut dom = vec![0u8; len[0] as usize];
            timeout(HANDSHAKE_TIMEOUT, client.read_exact(&mut dom)).await??;
            String::from_utf8(dom).map_err(|_| anyhow!("SOCKS5 域名非 UTF-8"))?
        }
        other => {
            let _ = client
                .write_all(&[0x05, 0x08, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                .await;
            bail!("不支持的 SOCKS5 ATYP: {other}");
        }
    };

    let mut port_buf = [0u8; 2];
    timeout(HANDSHAKE_TIMEOUT, client.read_exact(&mut port_buf)).await??;
    let target_port = u16::from_be_bytes(port_buf);

    let (mut upstream, route_tag) =
        match dial_with_policy(node, policy, &target_host, target_port, use_effective, stats).await
        {
            Ok((s, tag, egress)) => {
                stats
                    .record_host(
                        "SOCKS5",
                        format!("{target_host}:{target_port}"),
                        tag,
                        egress,
                        true,
                    )
                    .await;
                (s, tag)
            }
            Err((err, tag, egress)) => {
                let code = match &err {
                    DialError::FailClosed(_) => 0x02,
                    DialError::Upstream(_) => 0x05,
                };
                stats
                    .record_host(
                        "SOCKS5",
                        format!("{target_host}:{target_port}"),
                        tag,
                        egress,
                        false,
                    )
                    .await;
                let _ = client
                    .write_all(&[0x05, code, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                    .await;
                return match err {
                    DialError::FailClosed(msg) => bail!("{msg}"),
                    DialError::Upstream(e) => Err(e),
                };
            }
        };

    let active_cancel = if route_tag == "account" {
        cancel_rx
    } else {
        None
    };
    if active_cancel.as_ref().is_some_and(|r| *r.borrow()) {
        let _ = client
            .write_all(&[0x05, 0x02, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
            .await;
        bail!("拨号完成前账号路由已切换，已 Fail-Closed 拦截首批字节发往旧出口");
    }
    client
        .write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
        .await?;
    pump_bidirectional(&mut client, &mut upstream, stats, active_cancel).await;
    Ok(())
}

async fn handle_http(
    mut client: TcpStream,
    node: Option<&ProxyNode>,
    stats: &Arc<BridgeStats>,
    use_effective: bool,
    policy: Option<&IdeSplitPolicy>,
    cancel_rx: Option<watch::Receiver<bool>>,
) -> Result<()> {
    let mut raw = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    let header_end = loop {
        let n = timeout(HANDSHAKE_TIMEOUT, client.read(&mut chunk))
            .await
            .map_err(|_| anyhow!("HTTP 代理请求头读取超时"))??;
        if n == 0 {
            return Ok(());
        }
        raw.extend_from_slice(&chunk[..n]);
        if let Some(pos) = find_header_end(&raw) {
            break pos;
        }
        if raw.len() > 32 * 1024 {
            bail!("HTTP 代理请求头过大");
        }
    };

    let header_bytes = &raw[..header_end];
    let leftover = &raw[header_end..];
    let header_text = String::from_utf8_lossy(header_bytes);
    let first_line = header_text
        .lines()
        .next()
        .ok_or_else(|| anyhow!("HTTP 请求行为空"))?;
    let mut parts = first_line.split_whitespace();
    let method = parts.next().unwrap_or_default();
    let target = parts.next().unwrap_or_default();
    let version = parts.next().unwrap_or("HTTP/1.1");

    if method.eq_ignore_ascii_case("CONNECT") {
        let (host, port) = parse_authority(target, 443)?;
        let (mut upstream, route_tag) =
            match dial_with_policy(node, policy, &host, port, use_effective, stats).await {
                Ok((s, tag, egress)) => {
                    stats
                        .record_host("CONNECT", format!("{host}:{port}"), tag, egress, true)
                        .await;
                    (s, tag)
                }
                Err((err, tag, egress)) => {
                    stats
                        .record_host("CONNECT", format!("{host}:{port}"), tag, egress, false)
                        .await;
                    let status_line: &[u8] = match &err {
                        DialError::FailClosed(_) => {
                            b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        }
                        DialError::Upstream(_) => {
                            b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n"
                        }
                    };
                    let _ = client.write_all(status_line).await;
                    return match err {
                        DialError::FailClosed(msg) => bail!("{msg}"),
                        DialError::Upstream(e) => Err(e),
                    };
                }
            };
        let active_cancel = if route_tag == "account" {
            cancel_rx
        } else {
            None
        };
        if active_cancel.as_ref().is_some_and(|r| *r.borrow()) {
            let _ = client
                .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await;
            bail!("CONNECT 拨号完成前账号路由已切换，已中止向旧出口发送数据");
        }
        client
            .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .await?;
        if !leftover.is_empty() {
            upstream.write_all(leftover).await?;
            stats
                .bytes_tx
                .fetch_add(leftover.len() as u64, Ordering::Relaxed);
        }
        pump_bidirectional(&mut client, &mut upstream, stats, active_cancel).await;
        Ok(())
    } else {
        // 兼容普通明文 HTTP 代理请求（如 GET http://example.com/path HTTP/1.1）
        let url = Url::parse(target).map_err(|_| anyhow!("无法解析明文 HTTP 代理目标: {target}"))?;
        let host = url
            .host_str()
            .ok_or_else(|| anyhow!("明文 HTTP 代理缺少主机: {target}"))?
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_string();
        let port = url.port_or_known_default().unwrap_or(80);
        let mut path_and_query = url.path().to_string();
        if let Some(q) = url.query() {
            path_and_query.push('?');
            path_and_query.push_str(q);
        }

        let (mut upstream, route_tag) =
            match dial_with_policy(node, policy, &host, port, use_effective, stats).await {
                Ok((s, tag, egress)) => {
                    stats
                        .record_host("HTTP", format!("{host}:{port}"), tag, egress, true)
                        .await;
                    (s, tag)
                }
                Err((err, tag, egress)) => {
                    stats
                        .record_host("HTTP", format!("{host}:{port}"), tag, egress, false)
                        .await;
                    let status_line: &[u8] = match &err {
                        DialError::FailClosed(_) => {
                            b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        }
                        DialError::Upstream(_) => {
                            b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n"
                        }
                    };
                    let _ = client.write_all(status_line).await;
                    return match err {
                        DialError::FailClosed(msg) => bail!("{msg}"),
                        DialError::Upstream(e) => Err(e),
                    };
                }
            };

        let active_cancel = if route_tag == "account" {
            cancel_rx
        } else {
            None
        };
        if active_cancel.as_ref().is_some_and(|r| *r.borrow()) {
            let _ = client
                .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await;
            bail!("HTTP 拨号完成前账号路由已切换，已中止向旧出口发送请求");
        }

        let mut rewritten = format!("{method} {path_and_query} {version}\r\n");
        for line in header_text.lines().skip(1) {
            if line.is_empty() {
                continue;
            }
            let lower = line.to_ascii_lowercase();
            if lower.starts_with("proxy-connection:")
                || lower.starts_with("proxy-authorization:")
                || lower.starts_with("connection:")
                || lower.starts_with("keep-alive:")
            {
                continue;
            }
            rewritten.push_str(line);
            rewritten.push_str("\r\n");
        }
        // 强制 Connection: close，防止明文 HTTP Keep-Alive 复用隧道把后续不同域名绕过三路分流
        rewritten.push_str("Connection: close\r\n\r\n");

        upstream.write_all(rewritten.as_bytes()).await?;
        if !leftover.is_empty() {
            upstream.write_all(leftover).await?;
        }
        pump_bidirectional(&mut client, &mut upstream, stats, active_cancel).await;
        Ok(())
    }
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|idx| idx + 4)
}

fn parse_authority(target: &str, default_port: u16) -> Result<(String, u16)> {
    let trimmed = target.trim();
    if let Some(rest) = trimmed.strip_prefix('[') {
        let end = rest
            .find(']')
            .ok_or_else(|| anyhow!("非法 IPv6 authority: {trimmed}"))?;
        let host = rest[..end].to_string();
        let after = &rest[end + 1..];
        let port = if let Some(p_str) = after.strip_prefix(':') {
            p_str.parse::<u16>()?
        } else {
            default_port
        };
        Ok((host, port))
    } else if let Some((h, p_str)) = trimmed.rsplit_once(':') {
        let port = p_str.parse::<u16>()?;
        Ok((h.to_string(), port))
    } else {
        Ok((trimmed.to_string(), default_port))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_authority_ipv4_domain_ipv6() {
        assert_eq!(
            parse_authority("oauth2.googleapis.com:443", 443).unwrap(),
            ("oauth2.googleapis.com".into(), 443)
        );
        assert_eq!(
            parse_authority("[2606:4700:4700::1111]:443", 443).unwrap(),
            ("2606:4700:4700::1111".into(), 443)
        );
    }
}
