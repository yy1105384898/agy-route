pub mod listener;
pub mod probe;
pub mod split;
pub mod upstream;

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use tokio::net::TcpStream;
use tokio::sync::{Mutex, RwLock, watch};
use tokio::time::timeout;

use crate::bridge::listener::{
    BridgeStats, BridgeStatusSnapshot, IdeRouteEntry, IdeRouterSnapshot, spawn_bridge_listener,
    spawn_ide_router_listener,
};
use crate::bridge::split::IdeSplitPolicy;
use crate::core::models::{BridgeMode, HopStatus, ProxyNode};

struct RunningEntry {
    fingerprint: String,
    local_port: u16,
    stop_tx: watch::Sender<bool>,
    stats: Arc<BridgeStats>,
}

struct RunningIdeRouter {
    port: u16,
    stop_tx: watch::Sender<bool>,
    stats: Arc<BridgeStats>,
}

fn node_fingerprint(node: &ProxyNode) -> String {
    format!(
        "{}|{}|{}|{}|{}|{}|{:?}",
        node.bridge_mode.as_str(),
        node.local_port,
        node.external_port.unwrap_or(0),
        node.upstream_url,
        node.local_hop.as_deref().unwrap_or(""),
        node.prefer_ipv6_local_dns,
        node.hk_redirected
    )
}

/// 异步探测本地回环端口是否正在监听（用于 External 复用端口检测与 hop 探活，零外网流量）。
pub async fn check_local_port_open(host: &str, port: u16, timeout_ms: u64) -> Option<u64> {
    let start = Instant::now();
    match timeout(
        Duration::from_millis(timeout_ms),
        TcpStream::connect((host, port)),
    )
    .await
    {
        Ok(Ok(_)) => Some(start.elapsed().as_millis() as u64),
        _ => None,
    }
}

/// 探测本机前置跳板（如 `127.0.0.1:10808` xray）的实时存活状态与回环延迟。
pub async fn probe_hop_status(raw_addr: &str) -> HopStatus {
    let trimmed = raw_addr.trim();
    let checked_at = chrono::Utc::now().timestamp();
    if trimmed.is_empty() {
        return HopStatus {
            addr: "直连（未配置前置 hop）".into(),
            online: true,
            latency_ms: Some(0),
            checked_at,
        };
    }

    let (host, port) = if trimmed.contains("://") {
        match url::Url::parse(trimmed) {
            Ok(u) => (
                u.host_str().unwrap_or("127.0.0.1").to_string(),
                u.port().unwrap_or(10808),
            ),
            Err(_) => ("127.0.0.1".to_string(), 10808),
        }
    } else if let Some((h, p)) = trimmed.rsplit_once(':') {
        (h.to_string(), p.parse::<u16>().unwrap_or(10808))
    } else {
        (trimmed.to_string(), 10808)
    };

    let latency_ms = check_local_port_open(&host, port, 180).await;
    HopStatus {
        addr: format!("{host}:{port}"),
        online: latency_ms.is_some(),
        latency_ms,
        checked_at,
    }
}

/// 探测到的常见本机代理客户端监听端口（用于设置页一键填入前置跳板）。
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LocalProxyCandidate {
    pub addr: String,
    pub label: String,
    pub latency_ms: u64,
}

/// 规范化用户输入的前置代理跳板（支持纯端口号如 `7890` / `:7890` 自动补全为 `127.0.0.1:7890`，留空返回空串表示直连）。
pub fn normalize_local_hop_input(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let port_candidate = trimmed.strip_prefix(':').unwrap_or(trimmed);
    if !port_candidate.is_empty()
        && port_candidate.chars().all(|c| c.is_ascii_digit())
        && port_candidate.parse::<u16>().is_ok_and(|p| p > 0)
    {
        return format!("127.0.0.1:{port_candidate}");
    }
    trimmed.to_string()
}

/// 从 Windows 系统代理注册表 `ProxyServer` 字符串中解析本机代理 `127.0.0.1:<port>`（支持 `127.0.0.1:7890`、`localhost:7897`、`http=127.0.0.1:10809;...`、`socks=127.0.0.1:10808`）。
pub fn parse_windows_proxy_server_local_port(raw: &str) -> Option<u16> {
    let mut best: Option<(u8, u16)> = None;
    for part in raw.split(';') {
        let seg = part.trim();
        if seg.is_empty() {
            continue;
        }
        let (prio, val) = if let Some((k, v)) = seg.split_once('=') {
            let p = match k.trim().to_ascii_lowercase().as_str() {
                "socks" | "socks5" => 0,
                "https" => 1,
                "http" => 2,
                _ => 3,
            };
            (p, v.trim())
        } else {
            (0, seg)
        };
        let cleaned = val
            .trim_start_matches("http://")
            .trim_start_matches("https://")
            .trim_start_matches("socks5://")
            .trim_start_matches("socks://")
            .trim_end_matches('/');
        if let Some((host, port_str)) = cleaned.rsplit_once(':') {
            let h = host.trim().trim_matches(['[', ']']).to_ascii_lowercase();
            if matches!(h.as_str(), "127.0.0.1" | "localhost" | "::1") {
                if let Ok(port) = port_str.trim().parse::<u16>() {
                    if port > 0 && best.map(|(bp, _)| prio < bp).unwrap_or(true) {
                        best = Some((prio, port));
                    }
                }
            }
        }
    }
    best.map(|(_, p)| p)
}

#[cfg(windows)]
fn read_windows_system_proxy_local_port() -> Option<u16> {
    type Hkey = isize;
    const HKEY_CURRENT_USER: Hkey = -2147483647_isize;
    const KEY_READ: u32 = 0x0002_0019;
    const ERROR_SUCCESS: i32 = 0;

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegOpenKeyExW(
            hkey: Hkey,
            sub_key: *const u16,
            options: u32,
            sam_desired: u32,
            phk_result: *mut Hkey,
        ) -> i32;
        fn RegQueryValueExW(
            hkey: Hkey,
            value_name: *const u16,
            reserved: *mut u32,
            reg_type: *mut u32,
            data: *mut u8,
            cb_data: *mut u32,
        ) -> i32;
        fn RegCloseKey(hkey: Hkey) -> i32;
    }

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    let subkey = to_wide(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings");
    let mut hkey: Hkey = 0;
    if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut hkey) }
        != ERROR_SUCCESS
    {
        return None;
    }

    // 1. 检查 ProxyEnable == 1
    let enable_name = to_wide("ProxyEnable");
    let mut reg_type: u32 = 0;
    let mut enable_val: u32 = 0;
    let mut cb_enable: u32 = 4;
    let rc_en = unsafe {
        RegQueryValueExW(
            hkey,
            enable_name.as_ptr(),
            std::ptr::null_mut(),
            &mut reg_type,
            (&mut enable_val as *mut u32) as *mut u8,
            &mut cb_enable,
        )
    };
    if rc_en != ERROR_SUCCESS || enable_val == 0 {
        unsafe { RegCloseKey(hkey) };
        return None;
    }

    // 2. 读取 ProxyServer 字符串
    let srv_name = to_wide("ProxyServer");
    let mut cb_srv: u32 = 0;
    let rc1 = unsafe {
        RegQueryValueExW(
            hkey,
            srv_name.as_ptr(),
            std::ptr::null_mut(),
            &mut reg_type,
            std::ptr::null_mut(),
            &mut cb_srv,
        )
    };
    if rc1 != ERROR_SUCCESS || cb_srv == 0 {
        unsafe { RegCloseKey(hkey) };
        return None;
    }
    let mut buf = vec![0u8; cb_srv as usize];
    let rc2 = unsafe {
        RegQueryValueExW(
            hkey,
            srv_name.as_ptr(),
            std::ptr::null_mut(),
            &mut reg_type,
            buf.as_mut_ptr(),
            &mut cb_srv,
        )
    };
    unsafe { RegCloseKey(hkey) };
    if rc2 != ERROR_SUCCESS {
        return None;
    }
    let u16s: Vec<u16> = buf[..cb_srv as usize]
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .take_while(|&w| w != 0)
        .collect();
    let raw = String::from_utf16_lossy(&u16s);
    parse_windows_proxy_server_local_port(&raw)
}

/// 从 macOS `scutil --proxy` 输出文本中解析当前启用的本机回环代理端口（优先级：`SOCKS` > `HTTPS` > `HTTP`）。
pub fn parse_macos_scutil_proxy_local_port(raw: &str) -> Option<u16> {
    let mut map = std::collections::HashMap::new();
    for line in raw.lines() {
        if let Some((k, v)) = line.split_once(':') {
            map.insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    let check_proto = |en_key: &str, host_key: &str, port_key: &str| -> Option<u16> {
        if map.get(en_key).map(String::as_str) != Some("1") {
            return None;
        }
        let host = map
            .get(host_key)?
            .trim()
            .trim_matches(['[', ']'])
            .to_ascii_lowercase();
        if !matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1") {
            return None;
        }
        let port = map.get(port_key)?.parse::<u16>().ok()?;
        if port > 0 && port != 18921 {
            Some(port)
        } else {
            None
        }
    };
    check_proto("SOCKSEnable", "SOCKSProxy", "SOCKSPort")
        .or_else(|| check_proto("HTTPSEnable", "HTTPSProxy", "HTTPSPort"))
        .or_else(|| check_proto("HTTPEnable", "HTTPProxy", "HTTPPort"))
}

#[cfg(target_os = "macos")]
fn read_windows_system_proxy_local_port() -> Option<u16> {
    let out = std::process::Command::new("/usr/sbin/scutil")
        .arg("--proxy")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_macos_scutil_proxy_local_port(&String::from_utf8_lossy(&out.stdout))
}

#[cfg(not(any(windows, target_os = "macos")))]
fn read_windows_system_proxy_local_port() -> Option<u16> {
    None
}

/// 并发探测系统代理与常见本机代理客户端端口（Clash / Surge / Clash Verge / Mihomo / v2rayN / V2RayU / NekoBox / Hiddify / Sing-box），零外网流量。
pub async fn detect_local_proxy_candidates() -> Vec<LocalProxyCandidate> {
    const COMMON_PORTS: &[(u16, &str)] = &[
        (7890, "Clash / ClashX / FlClash"),
        (7897, "Clash Verge / Mihomo"),
        (6152, "Surge HTTP"),
        (6153, "Surge SOCKS5"),
        (10808, "v2rayN / Xray SOCKS5"),
        (10809, "v2rayN HTTP"),
        (1087, "V2RayU / ShadowsocksX HTTP"),
        (2080, "NekoBox / sing-box"),
        (12334, "Hiddify"),
        (20170, "v2rayA / Sing-box"),
        (1080, "通用 SOCKS5"),
    ];

    let mut targets: Vec<(u16, String)> = Vec::new();
    if let Some(sys_port) = read_windows_system_proxy_local_port() {
        let sys_default_label = if cfg!(target_os = "macos") {
            "macOS 系统代理"
        } else {
            "Windows 系统代理"
        };
        let base_label = COMMON_PORTS
            .iter()
            .find(|(p, _)| *p == sys_port)
            .map(|(_, l)| format!("系统代理 · {l}"))
            .unwrap_or_else(|| sys_default_label.to_string());
        targets.push((sys_port, base_label));
    }
    for &(port, label) in COMMON_PORTS {
        if !targets.iter().any(|(p, _)| *p == port) {
            targets.push((port, label.to_string()));
        }
    }

    let mut handles = Vec::with_capacity(targets.len());
    for (port, label) in targets {
        handles.push(tokio::spawn(async move {
            check_local_port_open("127.0.0.1", port, 120)
                .await
                .map(|latency_ms| LocalProxyCandidate {
                    addr: format!("127.0.0.1:{port}"),
                    label,
                    latency_ms,
                })
        }));
    }
    let mut found = Vec::new();
    for h in handles {
        if let Ok(Some(cand)) = h.await {
            found.push(cand);
        }
    }
    found
}

/// 多路本地常驻双协议桥接管理器（支持 Managed 109XX 独立托管 + External 108XX 复用探活 + IDE 动态路由口 18921）。
#[derive(Clone, Default)]
pub struct BridgeManager {
    running: Arc<Mutex<HashMap<String, RunningEntry>>>,
    ide_router: Arc<Mutex<Option<RunningIdeRouter>>>,
    ide_route_target: Arc<RwLock<Option<IdeRouteEntry>>>,
    ide_split_policy: Arc<RwLock<IdeSplitPolicy>>,
    ide_generation: Arc<AtomicU64>,
}

impl BridgeManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// 确保 IDE 专属动态路由口（默认 127.0.0.1:18921）常驻监听；端口号变化时热重启监听。
    pub async fn ensure_ide_router_running(&self, port: u16) -> Result<u16> {
        {
            let mut guard = self.ide_router.lock().await;
            if let Some(ref existing) = *guard {
                if existing.port == port {
                    return Ok(existing.port);
                }
                let _ = existing.stop_tx.send(true);
                *guard = None;
            }
        }
        tokio::task::yield_now().await;

        let (stop_tx, stats, actual_port) = spawn_ide_router_listener(
            port,
            self.ide_route_target.clone(),
            self.ide_split_policy.clone(),
        )
        .await?;
        let mut guard = self.ide_router.lock().await;
        *guard = Some(RunningIdeRouter {
            port: actual_port,
            stop_tx,
            stats,
        });
        Ok(actual_port)
    }

    /// 热更新 IDE 动态路由 (:18921) 的出站分流策略（无需重启 Antigravity 立即生效）。
    /// 当策略发生实际变化（特别是从 `split` 切换至 `global` 或分流规则收敛）时，主动换代并切断存量长连接，
    /// 防止此前通过 `hop` / `direct` 建立的长连接在切入 `global` 后继续复用。
    pub async fn set_ide_split_policy(&self, policy: IdeSplitPolicy) {
        let changed = {
            let mut slot = self.ide_split_policy.write().await;
            if *slot == policy {
                false
            } else {
                *slot = policy;
                true
            }
        };
        if changed {
            self.reset_active_ide_connections().await;
        }
    }

    /// 保持当前 IDE 路由账号与出口节点不变，仅递增代际并向存量长连接发送取消信号（供模式切换/策略收敛调用）。
    pub async fn reset_active_ide_connections(&self) {
        let old_cancel = {
            let mut slot = self.ide_route_target.write().await;
            if let Some(entry) = slot.as_mut() {
                let generation = self.ide_generation.fetch_add(1, Ordering::SeqCst) + 1;
                let (new_cancel_tx, _) = watch::channel(false);
                let prev_cancel_tx = std::mem::replace(&mut entry.cancel_tx, new_cancel_tx);
                entry.generation = generation;
                Some(prev_cancel_tx)
            } else {
                None
            }
        };
        if let Some(prev) = old_cancel {
            let _ = prev.send(true);
        }
    }

    /// 原子切换 IDE 动态路由口指向目标账号的专属出口，并立即断开上一代残留连接。
    pub async fn set_ide_route(
        &self,
        account_id: &str,
        account_email: &str,
        node: ProxyNode,
    ) -> Result<u64> {
        if !node.enabled {
            bail!("出口节点 {} 已被禁用，拒绝绑定至 IDE 路由", node.name);
        }
        if node.hk_redirected == Some(true) {
            bail!("出口节点 {} 已被标记送中，拒绝绑定至 IDE 路由", node.name);
        }
        let generation = self.ide_generation.fetch_add(1, Ordering::SeqCst) + 1;
        let (cancel_tx, _) = watch::channel(false);
        let new_entry = IdeRouteEntry {
            account_id: account_id.to_string(),
            account_email: account_email.to_string(),
            node,
            generation,
            cancel_tx,
        };
        let old = {
            let mut slot = self.ide_route_target.write().await;
            slot.replace(new_entry)
        };
        if let Some(prev) = old {
            let _ = prev.cancel_tx.send(true);
        }
        // 清理上一次错误提示（如果有）
        if let Some(ref router) = *self.ide_router.lock().await {
            let mut err_slot = router.stats.last_error.write().await;
            *err_slot = None;
        }
        Ok(generation)
    }

    /// 清空 IDE 动态路由（进入 Fail-Closed 拒连态）并主动断开现有连接。
    pub async fn clear_ide_route(&self) {
        let old = {
            let mut slot = self.ide_route_target.write().await;
            slot.take()
        };
        if let Some(prev) = old {
            let _ = prev.cancel_tx.send(true);
        }
    }

    /// 刷新当前 IDE 动态路由中的节点配置（例如编辑出口参数或禁用/送中标记变更后立即生效）。
    pub async fn refresh_ide_route_from_nodes(&self, nodes: &[ProxyNode]) {
        let current = self.ide_route_target.read().await.clone();
        let Some(entry) = current else { return };
        match nodes.iter().find(|n| n.id == entry.node.id) {
            Some(updated) if updated.enabled && updated.hk_redirected != Some(true) => {
                if node_fingerprint(updated) != node_fingerprint(&entry.node)
                    || updated.last_egress_ip != entry.node.last_egress_ip
                {
                    let _ = self
                        .set_ide_route(&entry.account_id, &entry.account_email, updated.clone())
                        .await;
                }
            }
            _ => {
                self.clear_ide_route().await;
            }
        }
    }

    /// 返回当前 IDE 动态路由端口的实时运行与流量快照。
    pub async fn ide_router_snapshot(&self, configured_port: u16) -> IdeRouterSnapshot {
        let route = self.ide_route_target.read().await.clone();
        let policy = self.ide_split_policy.read().await.clone();
        let router_guard = self.ide_router.lock().await;
        let mut snap = IdeRouterSnapshot {
            port: router_guard
                .as_ref()
                .map(|r| r.port)
                .unwrap_or(configured_port),
            listening: router_guard.is_some(),
            route_mode: policy.mode,
            split_fallback: policy.fallback,
            ..Default::default()
        };
        if let Some(ref entry) = route {
            snap.account_id = Some(entry.account_id.clone());
            snap.account_email = Some(entry.account_email.clone());
            snap.proxy_id = Some(entry.node.id.clone());
            snap.proxy_name = Some(entry.node.name.clone());
            snap.proxy_port = Some(entry.node.effective_port());
            snap.egress_ip = entry.node.last_egress_ip.clone();
            snap.generation = entry.generation;
        }
        if let Some(ref router) = *router_guard {
            snap.active_conns = router.stats.active_conns.load(Ordering::Relaxed);
            snap.total_conns = router.stats.total_conns.load(Ordering::Relaxed);
            snap.failed_conns = router.stats.failed_conns.load(Ordering::Relaxed);
            snap.split_account_conns = router.stats.split_account_conns.load(Ordering::Relaxed);
            snap.split_bypass_conns = router.stats.split_bypass_conns.load(Ordering::Relaxed);
            snap.bytes_tx = router.stats.bytes_tx.load(Ordering::Relaxed);
            snap.bytes_rx = router.stats.bytes_rx.load(Ordering::Relaxed);
            snap.last_error = router.stats.last_error.read().await.clone();
            snap.recent_hosts = router
                .stats
                .recent_hosts
                .read()
                .await
                .iter()
                .cloned()
                .collect();
        }
        snap
    }

    /// 判断当前进程内的 `BridgeManager` 是否自己托管着指定端口的 IDE 动态路由器。
    pub async fn has_local_ide_router(&self, port: u16) -> bool {
        let guard = self.ide_router.lock().await;
        guard.as_ref().is_some_and(|r| r.port == port)
    }

    /// 同步所有已启用且未送中的 Managed 出口节点：未变更的端口保持零中断运行，新增/变更/送中/切为 External 的端口热启停并切断旧连接。
    pub async fn sync_nodes(&self, nodes: &[ProxyNode]) -> Vec<(String, Result<u16>)> {
        let mut results = Vec::new();
        let wanted: HashMap<String, &ProxyNode> = nodes
            .iter()
            .filter(|n| {
                n.enabled
                    && n.bridge_mode == BridgeMode::Managed
                    && n.hk_redirected != Some(true)
            })
            .map(|n| (n.id.clone(), n))
            .collect();

        // 1. 停止不再存在、已禁用、切为 External 或配置发生变化的旧监听
        {
            let mut map = self.running.lock().await;
            let to_stop: Vec<String> = map
                .iter()
                .filter(|(id, entry)| match wanted.get(*id) {
                    None => true,
                    Some(node) => node_fingerprint(node) != entry.fingerprint,
                })
                .map(|(id, _)| id.clone())
                .collect();
            for id in to_stop {
                if let Some(entry) = map.remove(&id) {
                    let _ = entry.stop_tx.send(true);
                }
            }
        }

        tokio::task::yield_now().await;

        // 2. 启动尚未监听的目标 Managed 节点
        for (id, node) in wanted {
            let already = {
                let map = self.running.lock().await;
                map.get(&id).map(|e| e.local_port)
            };
            if let Some(port) = already {
                results.push((id, Ok(port)));
                continue;
            }
            match spawn_bridge_listener(node.clone()).await {
                Ok((stop_tx, stats, actual_port)) => {
                    let mut map = self.running.lock().await;
                    map.insert(
                        id.clone(),
                        RunningEntry {
                            fingerprint: node_fingerprint(node),
                            local_port: actual_port,
                            stop_tx,
                            stats,
                        },
                    );
                    results.push((id, Ok(actual_port)));
                }
                Err(e) => {
                    results.push((id, Err(e)));
                }
            }
        }
        results
    }

    /// 确保单个指定节点可用：Managed 模式确保 109XX 监听在线；External 模式实时校验外部端口存活（绝不回退直连，送中节点 Fail-Closed 阻断）。
    pub async fn ensure_node_running(&self, node: &ProxyNode) -> Result<u16> {
        if !node.enabled {
            return Err(anyhow!("出口节点 {} 已被禁用", node.name));
        }
        if node.hk_redirected == Some(true) {
            return Err(anyhow!(
                "出口节点 {} 已检测为送中（HK 重定向），已 Fail-Closed 阻断启动",
                node.name
            ));
        }

        if node.bridge_mode == BridgeMode::External {
            let port = node.effective_port();
            if check_local_port_open("127.0.0.1", port, 300).await.is_some() {
                return Ok(port);
            }
            bail!(
                "外部桥接端口 127.0.0.1:{port}（节点 {}）未监听：请确认外部桥接服务在线，或在「代理桥」中将该节点切换为「内置双协议托管 (109XX)」模式",
                node.name
            );
        }

        let fp = node_fingerprint(node);
        {
            let mut map = self.running.lock().await;
            if let Some(entry) = map.get(&node.id) {
                if entry.fingerprint == fp {
                    return Ok(entry.local_port);
                }
                let _ = entry.stop_tx.send(true);
                map.remove(&node.id);
            }
        }
        tokio::task::yield_now().await;

        let (stop_tx, stats, actual_port) = spawn_bridge_listener(node.clone()).await?;
        let mut map = self.running.lock().await;
        map.insert(
            node.id.clone(),
            RunningEntry {
                fingerprint: fp,
                local_port: actual_port,
                stop_tx,
                stats,
            },
        );
        Ok(actual_port)
    }

    /// 停止单个 Managed 节点监听（如代理出口关闭状态下临时探活后的清理）。
    pub async fn stop_node(&self, proxy_id: &str) {
        let mut map = self.running.lock().await;
        if let Some(entry) = map.remove(proxy_id) {
            let _ = entry.stop_tx.send(true);
        }
    }

    /// 仅停止所有 Managed 账号节点本地桥接（:109XX）并清空 IDE 动态路由中的账号节点引用，
    /// 保留 :18921 分流监听以继续承接前置代理与本机直连分流。
    pub async fn stop_node_bridges(&self) {
        self.clear_ide_route().await;
        let mut map = self.running.lock().await;
        for (_, entry) in map.drain() {
            let _ = entry.stop_tx.send(true);
        }
    }

    pub async fn stop_all(&self) {
        self.clear_ide_route().await;
        if let Some(router) = self.ide_router.lock().await.take() {
            let _ = router.stop_tx.send(true);
        }
        let mut map = self.running.lock().await;
        for (_, entry) in map.drain() {
            let _ = entry.stop_tx.send(true);
        }
    }

    /// 获取全部 Managed 托管中端口的运行态与实时流量/域名快照。
    pub async fn status_snapshots(&self) -> Vec<BridgeStatusSnapshot> {
        let map = self.running.lock().await;
        let mut list = Vec::with_capacity(map.len());
        for (id, entry) in map.iter() {
            let last_error = entry.stats.last_error.read().await.clone();
            let recent_hosts = entry.stats.recent_hosts.read().await.iter().cloned().collect();
            list.push(BridgeStatusSnapshot {
                proxy_id: id.clone(),
                local_port: entry.local_port,
                bridge_mode: BridgeMode::Managed,
                listening: true,
                active_conns: entry.stats.active_conns.load(Ordering::Relaxed),
                total_conns: entry.stats.total_conns.load(Ordering::Relaxed),
                failed_conns: entry.stats.failed_conns.load(Ordering::Relaxed),
                bytes_tx: entry.stats.bytes_tx.load(Ordering::Relaxed),
                bytes_rx: entry.stats.bytes_rx.load(Ordering::Relaxed),
                last_error,
                recent_hosts,
            });
        }
        list.sort_by_key(|s| s.local_port);
        list
    }

    /// 合并 Managed 运行态与 External 外部端口实时探活态，返回全量节点的桥接状态快照。
    pub async fn status_snapshots_for(&self, nodes: &[ProxyNode]) -> Vec<BridgeStatusSnapshot> {
        let mut list = self.status_snapshots().await;
        for node in nodes {
            if node.bridge_mode == BridgeMode::External && node.enabled {
                let port = node.effective_port();
                let open = check_local_port_open("127.0.0.1", port, 120).await.is_some();
                list.push(BridgeStatusSnapshot {
                    proxy_id: node.id.clone(),
                    local_port: port,
                    bridge_mode: BridgeMode::External,
                    listening: open,
                    active_conns: 0,
                    total_conns: 0,
                    failed_conns: 0,
                    bytes_tx: 0,
                    bytes_rx: 0,
                    last_error: if open {
                        None
                    } else {
                        Some(format!("外部端口 127.0.0.1:{port} 未监听"))
                    },
                    recent_hosts: Vec::new(),
                });
            }
        }
        list.sort_by_key(|s| s.local_port);
        list
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_macos_scutil_proxy_dictionary_preferring_socks_and_skipping_18921() {
        let sample = r#"<dictionary> {
  ExceptionsList : <array> {
    0 : *.local
    1 : 169.254/16
  }
  HTTPEnable : 1
  HTTPPort : 7890
  HTTPProxy : 127.0.0.1
  HTTPSEnable : 1
  HTTPSPort : 7890
  HTTPSProxy : 127.0.0.1
  SOCKSEnable : 1
  SOCKSPort : 7897
  SOCKSProxy : 127.0.0.1
}"#;
        assert_eq!(parse_macos_scutil_proxy_local_port(sample), Some(7897));

        let http_only = "HTTPEnable : 1\nHTTPProxy : localhost\nHTTPPort : 6152\n";
        assert_eq!(parse_macos_scutil_proxy_local_port(http_only), Some(6152));

        let self_router = "HTTPEnable : 1\nHTTPProxy : 127.0.0.1\nHTTPPort : 18921\n";
        assert_eq!(parse_macos_scutil_proxy_local_port(self_router), None);
    }
}
