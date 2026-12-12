//! 多账号 ACP（Agent Client Protocol）聚合路由器（2ACP 核心引擎）：
//!
//! 核心能力：
//! 1. **顺位吃满 + 原地无缝热切接力（默认 `sequential` + `auto_failover`）**：
//!    - 默认严格沿用 `agy-route` 主力账号编排顺位（`auto_switch_order` → 已开周倒计时优先 → 5H/周余量最优），
//!      平时只常驻 1 个主力账号的 `agy acp` 进程，最省 7 天周限、最省内存；
//!    - 维护虚拟会话映射 `client_sid <-> (account_id, backend_sid)` 与轻量对话流水；
//!    - 当主力号在 `session/prompt` 触发 429 / 额度耗尽时，拦截报错并在后台自动冷却旧号、
//!      拉起顺位下一满血号（走其独立 HTTP 代理）、自动还原模型/思考等级/模式、注入精简对话上下文
//!      接力完成当前提问，并自动回收旧后端进程释放内存——客户端不断连、不重启、不报错！
//! 2. **可选并发分摊 (`spread`)**：也保留了优先挑选空闲账号的并发分摊模式供多任务并发使用；
//! 3. **零系统 Keyring 竞争 + 独立 HTTP 代理 Fail-Closed**：复用 `acp_profile` 文件令牌隔离与本地 `:109XX` 端口
//!    （桌面端未运行时进程内按需起 `BridgeManager` 临时托管，绝不直连）；
//! 4. **双向请求 ID 防碰撞 + 跨重启会话恢复 + 桌面端实时观测**。

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{Mutex, mpsc};

use crate::bridge::BridgeManager;
use crate::bridge::probe::ProxyTarget;
use crate::core::acp_profile::{prepare_acp_profile_for_target, sync_refreshed_token_back};
use crate::core::autoswitch::rank_auto_switch_candidates_with_egress;
use crate::core::keyring_win::atomic_write;
use crate::core::models::{
    AccountRecord, AcpLiveBackendEntry, AcpLiveSessionSnapshot, AcpSelfTestReport, AppSettings,
    ProxyNode,
};
use crate::core::process::{ProcessTreeGuard, find_agy_executable};
use crate::core::storage::Store;
use crate::core::switcher::{
    detect_active_system_state_with_store, resolve_account_query, resolve_bound_proxy,
};

const COOLDOWN_SECS_ON_RATE_LIMIT: i64 = 600;
const MAX_PERSISTED_SESSION_MAP_ENTRIES: usize = 500;
const INTERNAL_RPC_TIMEOUT_SECS: u64 = 25;
const REVERSE_ID_BASE: u64 = 9_000_000_000;
const MAX_FAILOVER_ATTEMPTS_PER_TURN: u8 = 2;
const MAX_TRANSCRIPT_TURNS: usize = 12;
const MAX_TURN_SNIPPET_CHARS: usize = 2400;
const MAX_HANDOFF_TOTAL_CHARS: usize = 14000;

/// ACP 路由器启动选项。
#[derive(Clone, Debug)]
pub struct AcpRouterOptions {
    /// `"auto"` | `"active"` | 指定账号短别名/邮箱/序号
    pub account_selector: String,
    /// `"sequential"`（默认：顺位吃满主力号，耗尽自动无缝切下一个）| `"spread"`（优先空闲号并发分摊）
    pub strategy: String,
    /// 同会话遇到 429 / 额度触达止损线时是否自动无缝热切至下一满血号并接力上下文（默认 true）
    pub auto_failover: bool,
    pub dangerously_skip_permissions: bool,
    pub extra_agy_args: Vec<String>,
    /// 可选：仅作用于本次 ACP 进程的独立编排顺位（支持邮箱 / 别名 / ID），不影响全局 `auto_switch_order`
    pub order_override: Vec<String>,
    /// 可选：仅作用于本次 ACP 进程的独立额度止损线（0-80），为 `None` 时实时读取全局 `settings.acp_quota_floor_pct`
    pub quota_floor_override: Option<i32>,
}

impl AcpRouterOptions {
    pub fn from_settings(settings: &AppSettings) -> Self {
        Self {
            account_selector: if settings.acp_default_account.trim().is_empty() {
                "auto".to_string()
            } else {
                settings.acp_default_account.trim().to_string()
            },
            strategy: if settings.acp_strategy.trim().is_empty() {
                "sequential".to_string()
            } else {
                settings.acp_strategy.trim().to_string()
            },
            auto_failover: settings.acp_auto_failover,
            dangerously_skip_permissions: settings.acp_dangerously_skip_permissions,
            extra_agy_args: Vec::new(),
            order_override: Vec::new(),
            quota_floor_override: None,
        }
    }
}

/// 单个账号隔离后端的运行句柄。
pub struct SpawnedAcpBackend {
    pub account_id: String,
    pub account_email: String,
    pub account_alias: String,
    pub proxy_name: String,
    pub proxy_port: u16,
    pub token_file_path: Option<PathBuf>,
    pub stdin_tx: mpsc::UnboundedSender<String>,
    pub stdout_rx: mpsc::UnboundedReceiver<String>,
    pub _guard: Option<ProcessTreeGuard>,
    pub _child: Option<tokio::process::Child>,
}

/// 后端工厂抽象：生产环境启动真实 `agy.exe acp`，测试环境可注入内存 Mock ACP 后端。
pub trait AcpBackendFactory: Send + Sync {
    fn select_account<'a>(
        &'a self,
        selector: &'a str,
        strategy: &'a str,
        busy_account_ids: &'a HashSet<String>,
        cooldown_account_ids: &'a HashSet<String>,
    ) -> Pin<Box<dyn Future<Output = Result<String>> + Send + 'a>>;

    fn spawn_backend<'a>(
        &'a self,
        account_id: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<SpawnedAcpBackend>> + Send + 'a>>;

    /// 发送 `session/prompt` 前主动检测当前账号是否已触达或低于止损线。
    /// 若已触达，返回 `Some((current_remaining_pct, floor_pct))`。
    fn check_quota_floor_breached<'a>(
        &'a self,
        _account_id: &'a str,
        _model_hint: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Option<(i32, i32)>> + Send + 'a>> {
        Box::pin(async { None })
    }

    /// 每轮 `session/prompt` 完成后回调（真实环境可在后台节流刷新当前账号最新配额）。
    fn on_prompt_completed(&self, _account_id: &str) {}

    fn on_backend_shutdown(&self, _account_id: &str, _token_file_path: Option<&Path>) {}
}

/// 生产级真实 `agy.exe acp` 后端工厂。
pub struct RealAcpBackendFactory {
    store: Arc<Store>,
    options: AcpRouterOptions,
    local_bridge: Arc<Mutex<Option<BridgeManager>>>,
    last_quota_refresh: Arc<Mutex<HashMap<String, i64>>>,
}

impl RealAcpBackendFactory {
    pub fn new(store: Arc<Store>, options: AcpRouterOptions) -> Self {
        Self {
            store,
            options,
            local_bridge: Arc::new(Mutex::new(None)),
            last_quota_refresh: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub async fn stop_local_bridges(&self) {
        let mut guard = self.local_bridge.lock().await;
        if let Some(bm) = guard.take() {
            bm.stop_all().await;
        }
    }

    async fn ensure_proxy_listening(&self, proxy: &ProxyNode) -> Result<()> {
        let port = proxy.effective_port();
        if tcp_port_listening(port) {
            return Ok(());
        }
        // 桌面端未运行时，进程内按需临时启动独立桥接（无 GUI 也能稳定跑 ACP！）
        if proxy.bridge_mode == crate::core::models::BridgeMode::Managed {
            let mut guard = self.local_bridge.lock().await;
            let bm = guard.get_or_insert_with(BridgeManager::new);
            bm.ensure_node_running(proxy)
                .await
                .with_context(|| format!("按需启动账号专属代理桥接 :{} 失败", port))?;
            if tcp_port_listening(port) {
                return Ok(());
            }
        }
        bail!(
            "账号专属代理端口 127.0.0.1:{}（{}）未监听（Fail-Closed 拒绝直连；请确认 agy-route 桌面端已启动或检查代理配置）",
            port,
            proxy.name
        );
    }
}

impl AcpBackendFactory for RealAcpBackendFactory {
    fn select_account<'a>(
        &'a self,
        selector: &'a str,
        strategy: &'a str,
        busy_account_ids: &'a HashSet<String>,
        cooldown_account_ids: &'a HashSet<String>,
    ) -> Pin<Box<dyn Future<Output = Result<String>> + Send + 'a>> {
        Box::pin(async move {
            let settings = self.store.load_settings()?;
            if !settings.acp_enabled {
                bail!("ACP 服务已在 agy-route 中停用，请先在「ACP」页开启总开关");
            }
            let accounts = self.store.list_accounts()?;
            let proxies = self.store.list_proxies()?;
            let (active_email, _) =
                detect_active_system_state_with_store(Some(&self.store), &settings);

            let mut external_busy = busy_account_ids.clone();
            if strategy.eq_ignore_ascii_case("spread") {
                for snap in list_live_acp_sessions(self.store.data_dir()) {
                    if snap.pid != std::process::id() {
                        for b in snap.active_backends {
                            if b.session_count > 0 {
                                external_busy.insert(b.account_id);
                            }
                        }
                    }
                }
            }

            let mut effective_settings = settings.clone();
            if !self.options.order_override.is_empty() {
                let mut resolved_ids = Vec::new();
                for raw in &self.options.order_override {
                    let q = raw.trim();
                    if q.is_empty() {
                        continue;
                    }
                    if let Some(found) = accounts.iter().find(|a| {
                        a.id == q
                            || a.email.eq_ignore_ascii_case(q)
                            || (!a.cli_alias.trim().is_empty()
                                && a.cli_alias.trim().eq_ignore_ascii_case(q))
                    }) {
                        if !resolved_ids.contains(&found.id) {
                            resolved_ids.push(found.id.clone());
                        }
                    }
                }
                if !resolved_ids.is_empty() {
                    effective_settings.auto_switch_order = resolved_ids;
                }
            }
            if let Some(floor) = self.options.quota_floor_override {
                effective_settings.acp_quota_floor_pct = floor.clamp(0, 80);
            }

            let acc = select_acp_account_from_pool(
                &self.store,
                &accounts,
                &proxies,
                &effective_settings,
                selector,
                strategy,
                active_email.as_deref(),
                &external_busy,
                cooldown_account_ids,
            )?;
            Ok(acc.id)
        })
    }

    fn check_quota_floor_breached<'a>(
        &'a self,
        account_id: &'a str,
        model_hint: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Option<(i32, i32)>> + Send + 'a>> {
        let aid = account_id.to_string();
        let hint = model_hint.map(ToOwned::to_owned);
        Box::pin(async move {
            let settings = self.store.load_settings().ok()?;
            let floor = self
                .options
                .quota_floor_override
                .unwrap_or(settings.acp_quota_floor_pct)
                .clamp(0, 80);
            if floor <= 0 {
                return None;
            }
            let acc = self.store.get_account(&aid).ok()??;
            let cur_pct = crate::core::autoswitch::account_breaches_quota_floor(
                &acc,
                hint.as_deref(),
                floor,
                Utc::now().timestamp(),
            )?;
            Some((cur_pct, floor))
        })
    }

    fn on_prompt_completed(&self, account_id: &str) {
        let store = self.store.clone();
        let aid = account_id.to_string();
        let throttle = self.last_quota_refresh.clone();
        tokio::spawn(async move {
            const REFRESH_THROTTLE_SECS: i64 = 15;
            let now = Utc::now().timestamp();
            {
                let mut guard = throttle.lock().await;
                if let Some(&last) = guard.get(&aid) {
                    if now - last < REFRESH_THROTTLE_SECS {
                        return;
                    }
                }
                guard.insert(aid.clone(), now);
            }
            let Ok(settings) = store.load_settings() else {
                return;
            };
            let Ok(Some(mut acc)) = store.get_account(&aid) else {
                return;
            };
            let http_target = if settings.proxy_egress_enabled {
                let Ok(proxy) = resolve_bound_proxy(&store, &acc) else {
                    return;
                };
                let port = proxy.effective_port();
                if !tcp_port_listening(port) {
                    return;
                }
                ProxyTarget::LocalPort(port)
            } else {
                ProxyTarget::from_hop_setting(&settings.default_local_hop)
            };
            let Ok((fresh_token, refreshed)) =
                crate::core::oauth::ensure_fresh_token_via_target(&acc.token, &http_target).await
            else {
                return;
            };
            if refreshed {
                acc.token = fresh_token;
                let _ = store.update_account_token_only(&acc.id, &acc.token);
            }
            let Ok((mut snap, pid)) = crate::core::quota::fetch_single_account_quota_light_via_target(
                &acc.token.access_token,
                acc.token.project_id.as_deref(),
                &http_target,
                &settings.hub_user_agent(),
            )
            .await
            else {
                return;
            };
            let old_quota = acc.quota.clone();
            crate::core::quota::preserve_tier_if_lca_missing(&mut snap, old_quota.as_ref());
            crate::core::quota::preserve_cached_gemini_group_if_missing(
                &mut snap,
                old_quota.as_ref(),
            );
            if let Some(ref old) = old_quota {
                if snap.ban_probe_status.is_none() {
                    snap.ban_probe_status = old.ban_probe_status.clone();
                    snap.ban_probe_at = old.ban_probe_at;
                    if old.is_banned() {
                        snap.is_forbidden = true;
                        snap.ide_ineligible = true;
                        if snap.ineligible_reason_code.is_none() {
                            snap.ineligible_reason_code = old.ineligible_reason_code.clone();
                        }
                        if snap.ineligible_reason_message.is_none() {
                            snap.ineligible_reason_message = old.ineligible_reason_message.clone();
                        }
                        if snap.forbidden_reason.is_none() {
                            snap.forbidden_reason = old.forbidden_reason.clone();
                        }
                        if snap.validation_url.is_none() {
                            snap.validation_url = old.validation_url.clone();
                        }
                    }
                }
            }
            if let Some(p) = pid {
                acc.token.project_id = Some(p);
            }
            acc.quota = Some(snap.clone());
            let _ = store.upsert_account(&acc);
            let _ = store.save_quota_snapshot(&acc.id, &snap);
        });
    }

    fn spawn_backend<'a>(
        &'a self,
        account_id: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<SpawnedAcpBackend>> + Send + 'a>> {
        Box::pin(async move {
            let settings = self.store.load_settings()?;
            if !settings.acp_enabled {
                bail!("ACP 服务已在 agy-route 中停用，请先在「ACP」页开启总开关");
            }
            let account = self
                .store
                .get_account(account_id)?
                .ok_or_else(|| anyhow!("ACP 选中的账号不存在: {account_id}"))?;
            let (proxy_name, proxy_port, http_target, spawn_proxy_url) =
                if settings.proxy_egress_enabled {
                    let proxy = resolve_bound_proxy(&self.store, &account)?;
                    self.ensure_proxy_listening(&proxy).await?;
                    let port = proxy.effective_port();
                    (
                        proxy.name,
                        port,
                        ProxyTarget::LocalPort(port),
                        Some(format!("http://127.0.0.1:{port}")),
                    )
                } else {
                    let t = ProxyTarget::from_hop_setting(&settings.default_local_hop);
                    let label = t.display_label();
                    let spawn_url = if !settings.default_local_hop.trim().is_empty()
                        && tcp_port_listening(settings.ide_router_port)
                    {
                        // 复用 :18921 本地分流口，兼容纯 SOCKS5 跳板且保留出站分流设置
                        Some(format!("http://127.0.0.1:{}", settings.ide_router_port))
                    } else {
                        t.env_proxy_url()
                    };
                    (label, 0, t, spawn_url)
                };

            let prepared = prepare_acp_profile_for_target(
                &self.store,
                &account,
                proxy_name,
                proxy_port,
                &http_target,
                spawn_proxy_url.as_deref(),
                &settings,
                self.options.dangerously_skip_permissions,
                &self.options.extra_agy_args,
            )
            .await?;

            let agy_exe = find_agy_executable(&settings);
            let mut cmd = Command::new(&agy_exe);
            cmd.args(&prepared.args)
                .env_clear()
                .envs(&prepared.env_vars)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            #[cfg(windows)]
            {
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                cmd.creation_flags(CREATE_NO_WINDOW);
            }
            #[cfg(unix)]
            {
                cmd.process_group(0);
            }

            let mut child = cmd.spawn().with_context(|| {
                format!(
                    "启动官方 agy acp 失败（路径: {}），请确认已安装 Antigravity CLI >= 1.5.1",
                    agy_exe.display()
                )
            })?;
            let guard = ProcessTreeGuard::attach(&child);

            let child_stdin = child
                .stdin
                .take()
                .ok_or_else(|| anyhow!("无法获取 agy acp stdin"))?;
            let child_stdout = child
                .stdout
                .take()
                .ok_or_else(|| anyhow!("无法获取 agy acp stdout"))?;
            let child_stderr = child.stderr.take();

            let (stdin_tx, mut stdin_rx) = mpsc::unbounded_channel::<String>();
            let (stdout_tx, stdout_rx) = mpsc::unbounded_channel::<String>();

            tokio::spawn(async move {
                let mut w = child_stdin;
                while let Some(line) = stdin_rx.recv().await {
                    if w.write_all(line.as_bytes()).await.is_err() {
                        break;
                    }
                    if !line.ends_with('\n') && w.write_all(b"\n").await.is_err() {
                        break;
                    }
                    if w.flush().await.is_err() {
                        break;
                    }
                }
            });

            tokio::spawn(async move {
                let mut lines = BufReader::new(child_stdout).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    if !line.trim().is_empty() && stdout_tx.send(line).is_err() {
                        break;
                    }
                }
            });

            if let Some(stderr) = child_stderr {
                let label = if !prepared.account_alias.is_empty() {
                    prepared.account_alias.clone()
                } else {
                    prepared.account_id.clone()
                };
                tokio::spawn(async move {
                    let mut lines = BufReader::new(stderr).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        let trimmed = line.trim();
                        if !trimmed.is_empty()
                            && (trimmed.contains("ERROR")
                                || trimmed.contains("error")
                                || trimmed.contains("python-socks")
                                || trimmed.contains("429"))
                        {
                            eprintln!("[agy-route acp:{label}] {trimmed}");
                        }
                    }
                });
            }

            let _ = self
                .store
                .touch_account_last_used(&account.id, Utc::now().timestamp());

            Ok(SpawnedAcpBackend {
                account_id: prepared.account_id,
                account_email: prepared.account_email,
                account_alias: prepared.account_alias,
                proxy_name: prepared.proxy_name,
                proxy_port: prepared.proxy_port,
                token_file_path: Some(prepared.token_file_path),
                stdin_tx,
                stdout_rx,
                _guard: guard,
                _child: Some(child),
            })
        })
    }

    fn on_backend_shutdown(&self, account_id: &str, token_file_path: Option<&Path>) {
        if let Some(p) = token_file_path {
            let _ = sync_refreshed_token_back(&self.store, account_id, p);
        }
    }
}

/// 账号选择核心纯逻辑：
/// - 显式指定账号（非 auto/active）→ 精确查找并校验代理；
/// - `"active"` → 跟随当前 IDE 激活号；
/// - `"auto"` → 按 `auto_switch_order` 顺位 + 已开周倒计时优先 + 5H/周余量排序，过滤白名单、止损线与冷却：
///   - `sequential`（默认）：总是稳定取顺位最前的健康主力号（省周限、省内存，耗尽再无缝切下一个）；
///   - `spread`：优先选当前无活跃会话占用的空闲号并发分摊。
#[allow(clippy::too_many_arguments)]
pub fn select_acp_account_from_pool(
    store: &Store,
    accounts: &[AccountRecord],
    proxies: &[ProxyNode],
    settings: &AppSettings,
    selector: &str,
    strategy: &str,
    active_email: Option<&str>,
    busy_account_ids: &HashSet<String>,
    cooldown_account_ids: &HashSet<String>,
) -> Result<AccountRecord> {
    let sel = selector.trim();
    if sel.eq_ignore_ascii_case("active") {
        if let Some(email) = active_email {
            if let Some(acc) = accounts
                .iter()
                .find(|a| a.email.eq_ignore_ascii_case(email))
            {
                if !cooldown_account_ids.contains(&acc.id) {
                    if settings.proxy_egress_enabled {
                        let _ = resolve_bound_proxy(store, acc)?;
                    }
                    return Ok(acc.clone());
                }
            }
        }
    } else if !sel.is_empty() && !sel.eq_ignore_ascii_case("auto") {
        let acc = resolve_account_query(store, sel)?;
        if cooldown_account_ids.contains(&acc.id) {
            bail!("指定账号 {} 当前处于限流冷却中", acc.email);
        }
        if settings.proxy_egress_enabled {
            let _ = resolve_bound_proxy(store, &acc)?;
        }
        return Ok(acc);
    }

    let now_unix = Utc::now().timestamp();
    let min_pct = settings.acp_quota_floor_pct.clamp(0, 80);

    let ranked = rank_auto_switch_candidates_with_egress(
        accounts,
        proxies,
        None,
        None,
        "",
        "",
        "any",
        min_pct,
        0,
        &settings.auto_switch_order,
        true,
        settings.proxy_egress_enabled,
        &settings.default_local_hop,
        now_unix,
    );

    let filtered: Vec<&AccountRecord> = ranked
        .iter()
        .filter_map(|cand| accounts.iter().find(|a| a.id == cand.account_id))
        .filter(|acc| !cooldown_account_ids.contains(&acc.id))
        .collect();

    if filtered.is_empty() {
        let fallback = accounts.iter().find(|acc| {
            if acc.disabled || acc.quota.as_ref().is_some_and(|q| q.has_ide_issue()) {
                return false;
            }
            if cooldown_account_ids.contains(&acc.id) {
                return false;
            }
            !settings.proxy_egress_enabled || resolve_bound_proxy(store, acc).is_ok()
        });
        if let Some(acc) = fallback {
            return Ok(acc.clone());
        }
        bail!(
            "ACP 账号池暂无可用健康账号（请确认至少有 1 个未禁用/未受限且高于止损线 {}% 的账号）",
            min_pct
        );
    }

    if strategy.eq_ignore_ascii_case("spread") {
        if let Some(idle) = filtered
            .iter()
            .find(|acc| !busy_account_ids.contains(&acc.id))
        {
            return Ok((*idle).clone());
        }
    }

    Ok(filtered[0].clone())
}

fn tcp_port_listening(port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(250)).is_ok()
}

// ============================================================================
// 跨进程会话持久化与实时观测
// ============================================================================

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct PersistedSessionMap {
    /// client_sid -> (account_id, backend_sid, updated_at)
    entries: HashMap<String, (String, String, i64)>,
}

fn session_map_path(data_dir: &Path) -> PathBuf {
    data_dir.join("acp-session-map.json")
}

fn load_session_map(data_dir: &Path) -> PersistedSessionMap {
    let p = session_map_path(data_dir);
    std::fs::read_to_string(&p)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn record_session_mapping(
    data_dir: &Path,
    client_sid: &str,
    account_id: &str,
    backend_sid: &str,
) {
    let mut map = load_session_map(data_dir);
    map.entries.insert(
        client_sid.to_string(),
        (
            account_id.to_string(),
            backend_sid.to_string(),
            Utc::now().timestamp(),
        ),
    );
    if map.entries.len() > MAX_PERSISTED_SESSION_MAP_ENTRIES {
        let mut items: Vec<(String, i64)> = map
            .entries
            .iter()
            .map(|(k, (_, _, ts))| (k.clone(), *ts))
            .collect();
        items.sort_by_key(|(_, ts)| *ts);
        let remove_n = items.len().saturating_sub(MAX_PERSISTED_SESSION_MAP_ENTRIES);
        for (k, _) in items.into_iter().take(remove_n) {
            map.entries.remove(&k);
        }
    }
    if let Ok(bytes) = serde_json::to_vec(&map) {
        let _ = atomic_write(&session_map_path(data_dir), &bytes);
    }
}

fn acp_sessions_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("acp-sessions")
}

fn write_live_session_snapshot(data_dir: &Path, snap: &AcpLiveSessionSnapshot) {
    let dir = acp_sessions_dir(data_dir);
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join(format!("pid-{}.json", snap.pid));
    if let Ok(bytes) = serde_json::to_vec(snap) {
        let _ = atomic_write(&path, &bytes);
    }
}

fn remove_live_session_snapshot(data_dir: &Path, pid: u32) {
    let path = acp_sessions_dir(data_dir).join(format!("pid-{pid}.json"));
    let _ = std::fs::remove_file(path);
}

/// 读取当前本机所有存活的 `agy-route-cli acp` 路由会话，并自动清理已退出的死 PID 文件。
pub fn list_live_acp_sessions(data_dir: &Path) -> Vec<AcpLiveSessionSnapshot> {
    let dir = acp_sessions_dir(data_dir);
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut sys = sysinfo::System::new();
    sys.refresh_processes_specifics(
        sysinfo::ProcessesToUpdate::All,
        sysinfo::ProcessRefreshKind::new(),
    );

    let mut out = Vec::new();
    for entry in rd.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(snap) = serde_json::from_str::<AcpLiveSessionSnapshot>(&raw) else {
            let _ = std::fs::remove_file(&path);
            continue;
        };
        let alive = sys.process(sysinfo::Pid::from_u32(snap.pid)).is_some();
        if !alive {
            let _ = std::fs::remove_file(&path);
            continue;
        }
        out.push(snap);
    }
    out.sort_by(|a, b| b.last_active_at.cmp(&a.last_active_at));
    out
}

// ============================================================================
// 虚拟会话状态与上下文接力辅助函数
// ============================================================================

#[derive(Clone, Debug)]
struct TranscriptTurn {
    user: String,
    assistant: String,
}

#[derive(Clone, Debug)]
struct VirtualSession {
    account_id: String,
    backend_sid: String,
    cwd: String,
    mcp_servers: Value,
    mode_id: Option<String>,
    config_options: Vec<(String, String)>,
    transcript: Vec<TranscriptTurn>,
    current_user_text: String,
    current_assistant_text: String,
}

impl VirtualSession {
    fn set_config_option(&mut self, config_id: String, value: String) {
        if let Some(entry) = self
            .config_options
            .iter_mut()
            .find(|(k, _)| k == &config_id)
        {
            entry.1 = value;
        } else {
            self.config_options.push((config_id, value));
        }
    }

    fn append_assistant_text(&mut self, chunk: &str) {
        if self.current_assistant_text.len() >= MAX_TURN_SNIPPET_CHARS {
            return;
        }
        self.current_assistant_text.push_str(chunk);
        if self.current_assistant_text.len() > MAX_TURN_SNIPPET_CHARS {
            truncate_utf8_in_place(&mut self.current_assistant_text, MAX_TURN_SNIPPET_CHARS);
        }
    }

    fn commit_current_turn(&mut self) {
        let u = self.current_user_text.trim().to_string();
        let a = self.current_assistant_text.trim().to_string();
        self.current_user_text.clear();
        self.current_assistant_text.clear();
        if u.is_empty() && a.is_empty() {
            return;
        }
        self.transcript.push(TranscriptTurn {
            user: u,
            assistant: a,
        });
        while self.transcript.len() > MAX_TRANSCRIPT_TURNS {
            self.transcript.remove(0);
        }
    }

    fn build_handoff_preamble(&self) -> Option<String> {
        if self.transcript.is_empty() {
            return None;
        }
        let mut out = String::from(
            "[agy-route seamless account failover] Continuing an active session seamlessly after switching to a fresh account. Prior conversation summary (most recent turns):\n",
        );
        for (i, t) in self.transcript.iter().enumerate() {
            let block = format!(
                "\n--- Turn {} ---\nUser: {}\nAssistant: {}\n",
                i + 1,
                t.user,
                if t.assistant.is_empty() {
                    "(completed)"
                } else {
                    t.assistant.as_str()
                }
            );
            if out.len() + block.len() > MAX_HANDOFF_TOTAL_CHARS {
                break;
            }
            out.push_str(&block);
        }
        out.push_str(
            "\n--- Current User Request ---\nContinue directly on the user's latest message below (check workspace files on disk if edits were in progress).\n",
        );
        Some(out)
    }
}

fn truncate_utf8_in_place(s: &mut String, max_bytes: usize) {
    if s.len() <= max_bytes {
        return;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s.truncate(end);
}

fn extract_prompt_text_summary(params: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(arr) = params.get("prompt").and_then(|v| v.as_array()) {
        for item in arr {
            if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
                parts.push(t.to_string());
            } else if let Some(kind) = item.get("type").and_then(|v| v.as_str()) {
                if kind == "resource" {
                    if let Some(uri) = item
                        .get("resource")
                        .and_then(|r| r.get("uri"))
                        .and_then(|v| v.as_str())
                    {
                        parts.push(format!("[attached file: {uri}]"));
                    }
                } else if kind != "text" {
                    parts.push(format!("[attachment: {kind}]"));
                }
            }
        }
    } else if let Some(t) = params.get("prompt").and_then(|v| v.as_str()) {
        parts.push(t.to_string());
    }
    let mut joined = parts.join("\n");
    truncate_utf8_in_place(&mut joined, MAX_TURN_SNIPPET_CHARS);
    joined
}

fn inject_handoff_into_prompt_params(
    orig_params: &Value,
    new_backend_sid: &str,
    preamble: Option<String>,
) -> Value {
    let mut params = orig_params.clone();
    params["sessionId"] = Value::String(new_backend_sid.to_string());
    let Some(pre) = preamble else {
        return params;
    };
    if let Some(arr) = params.get_mut("prompt").and_then(|v| v.as_array_mut()) {
        arr.insert(0, json!({ "type": "text", "text": pre }));
    } else if let Some(s) = params.get("prompt").and_then(|v| v.as_str()) {
        params["prompt"] = Value::String(format!("{pre}\n{s}"));
    }
    params
}

fn extract_update_assistant_text(params: &Value) -> Option<String> {
    let upd = params.get("update")?;
    let kind = upd
        .get("sessionUpdate")
        .or_else(|| upd.get("type"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if kind == "agent_message_chunk" {
        return upd
            .get("content")
            .and_then(|c| c.get("text"))
            .and_then(|v| v.as_str())
            .map(str::to_string);
    }
    if kind == "tool_call" {
        if let Some(title) = upd.get("title").and_then(|v| v.as_str()) {
            return Some(format!("\n[tool: {title}]\n"));
        }
    }
    None
}

// ============================================================================
// 多会话多账号 JSON-RPC 2.0 路由核心状态机（支持原地 429 无缝热切）
// ============================================================================

enum BackendInboxMsg {
    Line { account_id: String, line: String },
    Closed { account_id: String },
}

enum PendingKind {
    Initialize,
    SessionNew {
        cwd: String,
        mcp_servers: Value,
    },
    SessionFork {
        parent_client_sid: String,
    },
    SessionClose(String),
    SessionPrompt {
        client_sid: String,
        original_params: Value,
        failover_attempts: u8,
    },
    PassThrough,
}

struct PendingClientReq {
    client_id: Value,
    kind: PendingKind,
}

struct ActiveBackend {
    account_id: String,
    account_email: String,
    account_alias: String,
    proxy_name: String,
    proxy_port: u16,
    token_file_path: Option<PathBuf>,
    stdin_tx: mpsc::UnboundedSender<String>,
    session_count: usize,
    rate_limited_until: Option<i64>,
    _guard: Option<ProcessTreeGuard>,
    _child: Option<tokio::process::Child>,
}

fn is_rate_limit_error(err: &Value) -> bool {
    let text = err.to_string().to_ascii_lowercase();
    text.contains("429")
        || text.contains("resource_exhausted")
        || text.contains("rate limit")
        || text.contains("rate_limit")
        || text.contains("quota")
        || text.contains("too many requests")
        || text.contains("capacity")
}

/// 在刚启动（尚未接入主事件循环）的新后端上同步发送一条 RPC 并等待其响应。
async fn sync_rpc_on_spawned(
    spawned: &mut SpawnedAcpBackend,
    req_id: u64,
    method: &str,
    params: Value,
) -> Result<Value> {
    let req = json!({
        "jsonrpc": "2.0",
        "id": req_id,
        "method": method,
        "params": params
    });
    spawned
        .stdin_tx
        .send(serde_json::to_string(&req)?)
        .map_err(|_| anyhow!("向新 ACP 后端发送 {method} 失败"))?;
    let resp = recv_id_with_timeout(
        &mut spawned.stdout_rx,
        req_id,
        Duration::from_secs(INTERNAL_RPC_TIMEOUT_SECS),
    )
    .await
    .with_context(|| format!("新账号 ACP 后端 {method} 失败"))?;
    if let Some(err) = resp.get("error") {
        bail!("新账号 ACP 后端 {method} 返回错误: {err}");
    }
    Ok(resp)
}

/// 在任意异步 `AsyncRead` / `AsyncWrite` 通道上运行 ACP 聚合路由器。
pub async fn run_acp_router_io<R, W>(
    reader: R,
    mut writer: W,
    factory: Arc<dyn AcpBackendFactory>,
    data_dir: PathBuf,
    options: AcpRouterOptions,
) -> Result<()>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send,
{
    let (client_tx, mut client_rx) = mpsc::unbounded_channel::<String>();
    tokio::spawn(async move {
        let mut lines = BufReader::new(reader).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if !line.trim().is_empty() && client_tx.send(line).is_err() {
                break;
            }
        }
    });

    let (backend_tx, mut backend_rx) = mpsc::unbounded_channel::<BackendInboxMsg>();

    let mut backends: HashMap<String, ActiveBackend> = HashMap::new();
    let mut primary_account_id: Option<String> = None;
    let mut sessions: HashMap<String, VirtualSession> = HashMap::new();
    // (account_id, backend_sid) -> client_sid
    let mut backend_sid_to_client_sid: HashMap<(String, String), String> = HashMap::new();

    let mut cached_init_params: Option<Value> = None;
    let mut client_name = String::new();
    let mut client_version = String::new();

    // (account_id, backend_req_id) -> PendingClientReq
    let mut pending_client_reqs: HashMap<(String, u64), PendingClientReq> = HashMap::new();
    // rewritten_reverse_id -> (account_id, original_backend_id)
    let mut pending_reverse_reqs: HashMap<u64, (String, Value)> = HashMap::new();
    let mut cooldown_until: HashMap<String, i64> = HashMap::new();

    let mut next_backend_req_id: u64 = 100;
    let mut next_reverse_id: u64 = REVERSE_ID_BASE;
    let started_at = Utc::now().timestamp();
    let pid = std::process::id();

    async fn write_client_json<W: AsyncWrite + Unpin>(writer: &mut W, val: &Value) -> Result<()> {
        let mut s = serde_json::to_string(val)?;
        s.push('\n');
        writer.write_all(s.as_bytes()).await?;
        writer.flush().await?;
        Ok(())
    }

    async fn send_client_error<W: AsyncWrite + Unpin>(
        writer: &mut W,
        id: Option<Value>,
        code: i64,
        message: String,
    ) -> Result<()> {
        if let Some(req_id) = id {
            let err = json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "error": { "code": code, "message": message }
            });
            write_client_json(writer, &err).await?;
        }
        Ok(())
    }

    let update_snapshot = |backends: &HashMap<String, ActiveBackend>,
                           sessions: &HashMap<String, VirtualSession>,
                           client_name: &str,
                           client_version: &str| {
        let now = Utc::now().timestamp();
        let active_backends = backends
            .values()
            .map(|b| AcpLiveBackendEntry {
                account_id: b.account_id.clone(),
                account_email: b.account_email.clone(),
                account_alias: b.account_alias.clone(),
                proxy_name: b.proxy_name.clone(),
                proxy_port: b.proxy_port,
                session_count: b.session_count,
                rate_limited: b.rate_limited_until.is_some_and(|u| u > now),
            })
            .collect();
        let snap = AcpLiveSessionSnapshot {
            pid,
            client_name: client_name.to_string(),
            client_version: client_version.to_string(),
            strategy: options.strategy.clone(),
            account_selector: options.account_selector.clone(),
            started_at,
            last_active_at: now,
            total_sessions: sessions.len(),
            active_backends,
        };
        write_live_session_snapshot(&data_dir, &snap);
    };

    fn attach_spawned_backend(
        spawned: SpawnedAcpBackend,
        backends: &mut HashMap<String, ActiveBackend>,
        backend_tx: &mpsc::UnboundedSender<BackendInboxMsg>,
    ) {
        let acc_id_clone = spawned.account_id.clone();
        let tx_clone = backend_tx.clone();
        let mut stdout_rx = spawned.stdout_rx;
        tokio::spawn(async move {
            while let Some(line) = stdout_rx.recv().await {
                if tx_clone
                    .send(BackendInboxMsg::Line {
                        account_id: acc_id_clone.clone(),
                        line,
                    })
                    .is_err()
                {
                    break;
                }
            }
            let _ = tx_clone.send(BackendInboxMsg::Closed {
                account_id: acc_id_clone,
            });
        });

        backends.insert(
            spawned.account_id.clone(),
            ActiveBackend {
                account_id: spawned.account_id,
                account_email: spawned.account_email,
                account_alias: spawned.account_alias,
                proxy_name: spawned.proxy_name,
                proxy_port: spawned.proxy_port,
                token_file_path: spawned.token_file_path,
                stdin_tx: spawned.stdin_tx,
                session_count: 0,
                rate_limited_until: None,
                _guard: spawned._guard,
                _child: spawned._child,
            },
        );
    }

    async fn ensure_backend_running(
        account_id: &str,
        replay_initialize: bool,
        cached_init_params: &Option<Value>,
        factory: &Arc<dyn AcpBackendFactory>,
        backends: &mut HashMap<String, ActiveBackend>,
        backend_tx: &mpsc::UnboundedSender<BackendInboxMsg>,
    ) -> Result<()> {
        if backends.contains_key(account_id) {
            return Ok(());
        }
        let mut spawned = factory.spawn_backend(account_id).await?;
        if replay_initialize {
            let init_params = cached_init_params.clone().unwrap_or_else(|| {
                json!({
                    "protocolVersion": 1,
                    "clientCapabilities": {},
                    "clientInfo": {"name": "agy-route-acp", "version": env!("CARGO_PKG_VERSION")}
                })
            });
            let _ = sync_rpc_on_spawned(&mut spawned, 1, "initialize", init_params).await?;
        }
        attach_spawned_backend(spawned, backends, backend_tx);
        Ok(())
    }

    /// 回收已无任何活跃会话且无挂起请求的冷却旧后端，释放约 300~500MB 内存。
    fn reclaim_idle_cooled_backend(
        account_id: &str,
        backends: &mut HashMap<String, ActiveBackend>,
        pending_client_reqs: &HashMap<(String, u64), PendingClientReq>,
        factory: &Arc<dyn AcpBackendFactory>,
    ) {
        let has_pending = pending_client_reqs.keys().any(|(aid, _)| aid == account_id);
        let is_idle = backends
            .get(account_id)
            .is_some_and(|b| b.session_count == 0);
        if !has_pending && is_idle {
            if let Some(old) = backends.remove(account_id) {
                factory.on_backend_shutdown(account_id, old.token_file_path.as_deref());
                if let Some(ref g) = old._guard {
                    g.terminate();
                }
            }
        }
    }

    /// 选号辅助：在 `sequential` 模式下，优先稳定复用当前未冷却的主力号（最省周限、最省内存）。
    async fn pick_account(
        options: &AcpRouterOptions,
        primary_account_id: &Option<String>,
        backends: &HashMap<String, ActiveBackend>,
        busy_ids: &HashSet<String>,
        active_cooldown: &HashSet<String>,
        factory: &Arc<dyn AcpBackendFactory>,
    ) -> Result<String> {
        if options.strategy.eq_ignore_ascii_case("sequential")
            && options.account_selector.eq_ignore_ascii_case("auto")
        {
            if let Some(cur) = primary_account_id {
                if backends.contains_key(cur) && !active_cooldown.contains(cur) {
                    return Ok(cur.clone());
                }
            }
        }
        factory
            .select_account(
                &options.account_selector,
                &options.strategy,
                busy_ids,
                active_cooldown,
            )
            .await
    }

    loop {
        tokio::select! {
            maybe_client = client_rx.recv() => {
                let Some(line) = maybe_client else {
                    break;
                };
                let Ok(mut msg) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };

                let method = msg.get("method").and_then(|m| m.as_str()).map(str::to_string);
                let client_id = msg.get("id").cloned();

                // Case A: 客户端回复后端发起的反向请求（无 method、有 id）
                if method.is_none() {
                    if let Some(cid) = client_id.as_ref().and_then(|v| v.as_u64()) {
                        if let Some((acc_id, orig_id)) = pending_reverse_reqs.remove(&cid) {
                            if let Some(b) = backends.get(&acc_id) {
                                msg["id"] = orig_id;
                                if let Ok(s) = serde_json::to_string(&msg) {
                                    let _ = b.stdin_tx.send(s);
                                }
                            }
                        }
                    }
                    continue;
                }

                let method = method.unwrap();
                let now = Utc::now().timestamp();
                let active_cooldown: HashSet<String> = cooldown_until
                    .iter()
                    .filter(|(_, until)| **until > now)
                    .map(|(k, _)| k.clone())
                    .collect();
                let busy_ids: HashSet<String> = backends
                    .values()
                    .filter(|b| b.session_count > 0)
                    .map(|b| b.account_id.clone())
                    .collect();

                match method.as_str() {
                    "initialize" => {
                        if let Some(params) = msg.get("params") {
                            cached_init_params = Some(params.clone());
                            if let Some(ci) = params.get("clientInfo") {
                                client_name = ci.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
                                client_version = ci.get("version").and_then(|v| v.as_str()).unwrap_or("").to_string();
                            }
                        }
                        let acc_id = match pick_account(
                            &options,
                            &primary_account_id,
                            &backends,
                            &busy_ids,
                            &active_cooldown,
                            &factory,
                        )
                        .await
                        {
                            Ok(id) => id,
                            Err(e) => {
                                let _ = send_client_error(&mut writer, client_id, -32000, format!("[agy-route] {e}")).await;
                                continue;
                            }
                        };
                        if let Err(e) = ensure_backend_running(
                            &acc_id,
                            false,
                            &cached_init_params,
                            &factory,
                            &mut backends,
                            &backend_tx,
                        )
                        .await
                        {
                            let _ = send_client_error(&mut writer, client_id, -32603, format!("[agy-route] {e}")).await;
                            continue;
                        }
                        primary_account_id = Some(acc_id.clone());
                        if let Some(cid) = client_id {
                            let bid = next_backend_req_id;
                            next_backend_req_id += 1;
                            msg["id"] = json!(bid);
                            pending_client_reqs.insert(
                                (acc_id.clone(), bid),
                                PendingClientReq {
                                    client_id: cid,
                                    kind: PendingKind::Initialize,
                                },
                            );
                        }
                        if let Some(b) = backends.get(&acc_id) {
                            if let Ok(s) = serde_json::to_string(&msg) {
                                let _ = b.stdin_tx.send(s);
                            }
                        }
                        update_snapshot(&backends, &sessions, &client_name, &client_version);
                    }
                    "session/new" => {
                        let cwd = msg
                            .get("params")
                            .and_then(|p| p.get("cwd"))
                            .and_then(|v| v.as_str())
                            .unwrap_or(".")
                            .to_string();
                        let mcp_servers = msg
                            .get("params")
                            .and_then(|p| p.get("mcpServers"))
                            .cloned()
                            .unwrap_or_else(|| json!([]));

                        let acc_id = match pick_account(
                            &options,
                            &primary_account_id,
                            &backends,
                            &busy_ids,
                            &active_cooldown,
                            &factory,
                        )
                        .await
                        {
                            Ok(id) => id,
                            Err(e) => {
                                let _ = send_client_error(&mut writer, client_id, -32000, format!("[agy-route] {e}")).await;
                                continue;
                            }
                        };
                        let need_replay_init = !backends.contains_key(&acc_id);
                        if let Err(e) = ensure_backend_running(
                            &acc_id,
                            need_replay_init,
                            &cached_init_params,
                            &factory,
                            &mut backends,
                            &backend_tx,
                        )
                        .await
                        {
                            let _ = send_client_error(&mut writer, client_id, -32603, format!("[agy-route] {e}")).await;
                            continue;
                        }
                        if primary_account_id.is_none() {
                            primary_account_id = Some(acc_id.clone());
                        }
                        if let Some(cid) = client_id {
                            let bid = next_backend_req_id;
                            next_backend_req_id += 1;
                            msg["id"] = json!(bid);
                            pending_client_reqs.insert(
                                (acc_id.clone(), bid),
                                PendingClientReq {
                                    client_id: cid,
                                    kind: PendingKind::SessionNew { cwd, mcp_servers },
                                },
                            );
                        }
                        if let Some(b) = backends.get(&acc_id) {
                            if let Ok(s) = serde_json::to_string(&msg) {
                                let _ = b.stdin_tx.send(s);
                            }
                        }
                    }
                    "session/load" | "session/resume" => {
                        let client_sid = msg
                            .get("params")
                            .and_then(|p| p.get("sessionId"))
                            .and_then(|v| v.as_str())
                            .map(str::to_string);
                        let mapped = client_sid.as_deref().and_then(|s| {
                            sessions
                                .get(s)
                                .map(|vs| (vs.account_id.clone(), vs.backend_sid.clone()))
                                .or_else(|| {
                                    load_session_map(&data_dir)
                                        .entries
                                        .get(s)
                                        .map(|(acc, bsid, _)| (acc.clone(), bsid.clone()))
                                })
                        });
                        let (target_acc, target_bsid) = match mapped {
                            Some(pair) => pair,
                            None => match pick_account(
                                &options,
                                &primary_account_id,
                                &backends,
                                &busy_ids,
                                &active_cooldown,
                                &factory,
                            )
                            .await
                            {
                                Ok(id) => (id, client_sid.clone().unwrap_or_default()),
                                Err(e) => {
                                    let _ = send_client_error(&mut writer, client_id, -32002, format!("[agy-route] {e}")).await;
                                    continue;
                                }
                            },
                        };
                        let need_replay_init = !backends.contains_key(&target_acc);
                        if let Err(e) = ensure_backend_running(
                            &target_acc,
                            need_replay_init,
                            &cached_init_params,
                            &factory,
                            &mut backends,
                            &backend_tx,
                        )
                        .await
                        {
                            let _ = send_client_error(&mut writer, client_id, -32603, format!("[agy-route] {e}")).await;
                            continue;
                        }
                        if let Some(ref csid) = client_sid {
                            if let Some(p) = msg.get_mut("params").and_then(|v| v.as_object_mut()) {
                                p.insert("sessionId".into(), Value::String(target_bsid.clone()));
                            }
                            if !sessions.contains_key(csid) {
                                let cwd = msg
                                    .get("params")
                                    .and_then(|p| p.get("cwd"))
                                    .and_then(|v| v.as_str())
                                    .unwrap_or(".")
                                    .to_string();
                                let mcp_servers = msg
                                    .get("params")
                                    .and_then(|p| p.get("mcpServers"))
                                    .cloned()
                                    .unwrap_or_else(|| json!([]));
                                sessions.insert(
                                    csid.clone(),
                                    VirtualSession {
                                        account_id: target_acc.clone(),
                                        backend_sid: target_bsid.clone(),
                                        cwd,
                                        mcp_servers,
                                        mode_id: None,
                                        config_options: Vec::new(),
                                        transcript: Vec::new(),
                                        current_user_text: String::new(),
                                        current_assistant_text: String::new(),
                                    },
                                );
                                backend_sid_to_client_sid
                                    .insert((target_acc.clone(), target_bsid), csid.clone());
                                if let Some(b) = backends.get_mut(&target_acc) {
                                    b.session_count += 1;
                                }
                            }
                        }
                        if let Some(cid) = client_id {
                            let bid = next_backend_req_id;
                            next_backend_req_id += 1;
                            msg["id"] = json!(bid);
                            pending_client_reqs.insert(
                                (target_acc.clone(), bid),
                                PendingClientReq {
                                    client_id: cid,
                                    kind: PendingKind::PassThrough,
                                },
                            );
                        }
                        if let Some(b) = backends.get(&target_acc) {
                            if let Ok(s) = serde_json::to_string(&msg) {
                                let _ = b.stdin_tx.send(s);
                            }
                        }
                        update_snapshot(&backends, &sessions, &client_name, &client_version);
                    }
                    _ => {
                        let client_sid = msg
                            .get("params")
                            .and_then(|p| p.get("sessionId"))
                            .and_then(|v| v.as_str())
                            .map(str::to_string);

                        // 如果命中虚拟会话，将 params.sessionId 改写为该会话当前的 backend_sid 并同步记录状态
                        let mut clean_prompt_params: Option<Value> = None;
                        let mut target_acc = if let Some(ref csid) = client_sid {
                            if let Some(vs) = sessions.get_mut(csid) {
                                match method.as_str() {
                                    "session/set_mode" => {
                                        if let Some(m) = msg
                                            .get("params")
                                            .and_then(|p| p.get("modeId"))
                                            .and_then(|v| v.as_str())
                                        {
                                            vs.mode_id = Some(m.to_string());
                                        }
                                    }
                                    "session/set_config_option" => {
                                        if let (Some(k), Some(v)) = (
                                            msg.get("params")
                                                .and_then(|p| p.get("configId"))
                                                .and_then(|v| v.as_str()),
                                            msg.get("params")
                                                .and_then(|p| p.get("value"))
                                                .and_then(|v| v.as_str()),
                                        ) {
                                            vs.set_config_option(k.to_string(), v.to_string());
                                        }
                                    }
                                    "session/prompt" => {
                                        vs.current_user_text = msg
                                            .get("params")
                                            .map(extract_prompt_text_summary)
                                            .unwrap_or_default();
                                        vs.current_assistant_text.clear();
                                        clean_prompt_params = msg.get("params").cloned();
                                    }
                                    _ => {}
                                }
                                let bsid = vs.backend_sid.clone();
                                if let Some(p) = msg.get_mut("params").and_then(|v| v.as_object_mut()) {
                                    p.insert("sessionId".into(), Value::String(bsid));
                                }
                                Some(vs.account_id.clone())
                            } else {
                                primary_account_id.clone()
                            }
                        } else {
                            primary_account_id.clone()
                        };

                        // 主动止损线预检：发送 `session/prompt` 前若当前账号已触达或低于止损线，原地无缝热切到下一满血号并接力上下文
                        if method == "session/prompt" && options.auto_failover && client_id.is_some()
                        {
                            if let (Some(csid), Some(cur_acc_id)) =
                                (client_sid.as_ref(), target_acc.clone())
                            {
                                if let Some(vs_snap) = sessions.get(csid).cloned() {
                                    let model_hint = vs_snap
                                        .config_options
                                        .iter()
                                        .find(|(k, _)| {
                                            let kl = k.to_ascii_lowercase();
                                            kl == "model" || kl == "model_id" || kl == "modelid"
                                        })
                                        .map(|(_, v)| v.as_str());
                                    if let Some((cur_pct, floor_pct)) = factory
                                        .check_quota_floor_breached(&cur_acc_id, model_hint)
                                        .await
                                    {
                                        let now_ts = Utc::now().timestamp();
                                        let mut active_cd: HashSet<String> = cooldown_until
                                            .iter()
                                            .filter(|(_, u)| **u > now_ts)
                                            .map(|(k, _)| k.clone())
                                            .collect();
                                        active_cd.insert(cur_acc_id.clone());
                                        let busy_ids: HashSet<String> = backends
                                            .values()
                                            .filter(|b| b.session_count > 0)
                                            .map(|b| b.account_id.clone())
                                            .collect();

                                        if let Ok(next_acc_id) = factory
                                            .select_account(
                                                &options.account_selector,
                                                &options.strategy,
                                                &busy_ids,
                                                &active_cd,
                                            )
                                            .await
                                        {
                                            if next_acc_id != cur_acc_id {
                                                let old_label = backends
                                                    .get(&cur_acc_id)
                                                    .map(|b| {
                                                        if !b.account_alias.is_empty() {
                                                            b.account_alias.clone()
                                                        } else {
                                                            b.account_email.clone()
                                                        }
                                                    })
                                                    .unwrap_or_else(|| cur_acc_id.clone());

                                                let handoff_res: Result<(String, String, u16)> = async {
                                                    if let Some(existing) = backends.remove(&next_acc_id) {
                                                        factory.on_backend_shutdown(
                                                            &next_acc_id,
                                                            existing.token_file_path.as_deref(),
                                                        );
                                                        if let Some(ref g) = existing._guard {
                                                            g.terminate();
                                                        }
                                                    }
                                                    let mut spawned = factory.spawn_backend(&next_acc_id).await?;
                                                    let new_label = if !spawned.account_alias.is_empty() {
                                                        spawned.account_alias.clone()
                                                    } else {
                                                        spawned.account_email.clone()
                                                    };
                                                    let new_port = spawned.proxy_port;

                                                    let init_params = cached_init_params.clone().unwrap_or_else(|| {
                                                        json!({
                                                            "protocolVersion": 1,
                                                            "clientCapabilities": {},
                                                            "clientInfo": {"name": "agy-route-acp", "version": env!("CARGO_PKG_VERSION")}
                                                        })
                                                    });
                                                    let _ = sync_rpc_on_spawned(&mut spawned, 1, "initialize", init_params).await?;

                                                    let new_resp = sync_rpc_on_spawned(
                                                        &mut spawned,
                                                        2,
                                                        "session/new",
                                                        json!({
                                                            "cwd": vs_snap.cwd,
                                                            "mcpServers": vs_snap.mcp_servers
                                                        }),
                                                    )
                                                    .await?;
                                                    let new_bsid = new_resp
                                                        .get("result")
                                                        .and_then(|r| r.get("sessionId"))
                                                        .and_then(|v| v.as_str())
                                                        .ok_or_else(|| anyhow!("止损接力新会话缺少 sessionId"))?
                                                        .to_string();

                                                    let mut step_id = 3u64;
                                                    if let Some(ref m) = vs_snap.mode_id {
                                                        let _ = sync_rpc_on_spawned(
                                                            &mut spawned,
                                                            step_id,
                                                            "session/set_mode",
                                                            json!({"sessionId": new_bsid, "modeId": m}),
                                                        )
                                                        .await;
                                                        step_id += 1;
                                                    }
                                                    for (cfg_k, cfg_v) in &vs_snap.config_options {
                                                        let _ = sync_rpc_on_spawned(
                                                            &mut spawned,
                                                            step_id,
                                                            "session/set_config_option",
                                                            json!({"sessionId": new_bsid, "configId": cfg_k, "value": cfg_v}),
                                                        )
                                                        .await;
                                                        step_id += 1;
                                                    }

                                                    attach_spawned_backend(spawned, &mut backends, &backend_tx);
                                                    Ok((new_bsid, new_label, new_port))
                                                }
                                                .await;

                                                if let Ok((new_bsid, new_label, new_port)) = handoff_res {
                                                    let until = Utc::now().timestamp() + COOLDOWN_SECS_ON_RATE_LIMIT;
                                                    cooldown_until.insert(cur_acc_id.clone(), until);
                                                    let preamble = if let Some(vs) = sessions.get_mut(csid) {
                                                        backend_sid_to_client_sid.remove(&(
                                                            vs.account_id.clone(),
                                                            vs.backend_sid.clone(),
                                                        ));
                                                        vs.account_id = next_acc_id.clone();
                                                        vs.backend_sid = new_bsid.clone();
                                                        vs.current_assistant_text.clear();
                                                        backend_sid_to_client_sid.insert(
                                                            (next_acc_id.clone(), new_bsid.clone()),
                                                            csid.clone(),
                                                        );
                                                        vs.build_handoff_preamble()
                                                    } else {
                                                        None
                                                    };
                                                    if let Some(old_b) = backends.get_mut(&cur_acc_id) {
                                                        old_b.rate_limited_until = Some(until);
                                                        old_b.session_count =
                                                            old_b.session_count.saturating_sub(1);
                                                    }
                                                    if let Some(new_b) = backends.get_mut(&next_acc_id) {
                                                        new_b.session_count += 1;
                                                    }
                                                    primary_account_id = Some(next_acc_id.clone());
                                                    record_session_mapping(
                                                        &data_dir,
                                                        csid,
                                                        &next_acc_id,
                                                        &new_bsid,
                                                    );
                                                    reclaim_idle_cooled_backend(
                                                        &cur_acc_id,
                                                        &mut backends,
                                                        &pending_client_reqs,
                                                        &factory,
                                                    );
                                                    update_snapshot(
                                                        &backends,
                                                        &sessions,
                                                        &client_name,
                                                        &client_version,
                                                    );

                                                    eprintln!(
                                                        "[agy-route acp] proactive quota-floor handoff {csid}: {old_label} ({cur_pct}% <= {floor_pct}%) -> {new_label} via http://127.0.0.1:{new_port}"
                                                    );

                                                    let notice = json!({
                                                        "jsonrpc": "2.0",
                                                        "method": "session/update",
                                                        "params": {
                                                            "sessionId": csid,
                                                            "update": {
                                                                "sessionUpdate": "agent_message_chunk",
                                                                "content": {
                                                                    "type": "text",
                                                                    "text": format!("> [agy-route] 账号 {old_label} 剩余额度 {cur_pct}% 已触达止损线 (≤ {floor_pct}%)，已自动无缝切换至 {new_label} (:{new_port}) 继续...\n\n")
                                                                }
                                                            }
                                                        }
                                                    });
                                                    let _ = write_client_json(&mut writer, &notice).await;

                                                    let base_params = clean_prompt_params
                                                        .clone()
                                                        .or_else(|| msg.get("params").cloned())
                                                        .unwrap_or(Value::Null);
                                                    let handoff_params = inject_handoff_into_prompt_params(
                                                        &base_params,
                                                        &new_bsid,
                                                        preamble,
                                                    );
                                                    msg["params"] = handoff_params;
                                                    target_acc = Some(next_acc_id);
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        let Some(acc_id) = target_acc else {
                            let _ = send_client_error(
                                &mut writer,
                                client_id,
                                -32002,
                                "[agy-route] 找不到目标 ACP 会话对应的后端账号".to_string(),
                            )
                            .await;
                            continue;
                        };
                        let Some(b) = backends.get(&acc_id) else {
                            let _ = send_client_error(
                                &mut writer,
                                client_id,
                                -32002,
                                "[agy-route] 目标账号 ACP 后端已断开，请新建会话自动重分配账号".to_string(),
                            )
                            .await;
                            continue;
                        };

                        let kind = match method.as_str() {
                            "session/fork" => PendingKind::SessionFork {
                                parent_client_sid: client_sid.clone().unwrap_or_default(),
                            },
                            "session/close" => {
                                PendingKind::SessionClose(client_sid.clone().unwrap_or_default())
                            }
                            "session/prompt" => PendingKind::SessionPrompt {
                                client_sid: client_sid.clone().unwrap_or_default(),
                                original_params: clean_prompt_params
                                    .unwrap_or_else(|| msg.get("params").cloned().unwrap_or(Value::Null)),
                                failover_attempts: 0,
                            },
                            _ => PendingKind::PassThrough,
                        };
                        if let Some(cid) = client_id {
                            let bid = next_backend_req_id;
                            next_backend_req_id += 1;
                            msg["id"] = json!(bid);
                            pending_client_reqs.insert(
                                (acc_id.clone(), bid),
                                PendingClientReq {
                                    client_id: cid,
                                    kind,
                                },
                            );
                        }
                        if let Ok(s) = serde_json::to_string(&msg) {
                            let _ = b.stdin_tx.send(s);
                        }
                    }
                }
            }
            maybe_backend = backend_rx.recv() => {
                let Some(ev) = maybe_backend else {
                    break;
                };
                match ev {
                    BackendInboxMsg::Line { account_id, line } => {
                        let Ok(mut msg) = serde_json::from_str::<Value>(&line) else {
                            continue;
                        };
                        let has_method = msg.get("method").and_then(|m| m.as_str()).is_some();
                        let has_id = msg.get("id").is_some();

                        if !has_method && has_id {
                            // Case 1: 响应路由器之前发出的请求
                            if let Some(bid) = msg.get("id").and_then(|v| v.as_u64()) {
                                if let Some(pending) = pending_client_reqs.remove(&(account_id.clone(), bid)) {
                                    match pending.kind {
                                        PendingKind::SessionNew { cwd, mcp_servers } => {
                                            msg["id"] = pending.client_id;
                                            if let Some(sid) = msg
                                                .get("result")
                                                .and_then(|r| r.get("sessionId"))
                                                .and_then(|v| v.as_str())
                                            {
                                                let sid_s = sid.to_string();
                                                sessions.insert(
                                                    sid_s.clone(),
                                                    VirtualSession {
                                                        account_id: account_id.clone(),
                                                        backend_sid: sid_s.clone(),
                                                        cwd,
                                                        mcp_servers,
                                                        mode_id: None,
                                                        config_options: Vec::new(),
                                                        transcript: Vec::new(),
                                                        current_user_text: String::new(),
                                                        current_assistant_text: String::new(),
                                                    },
                                                );
                                                backend_sid_to_client_sid
                                                    .insert((account_id.clone(), sid_s.clone()), sid_s.clone());
                                                record_session_mapping(&data_dir, &sid_s, &account_id, &sid_s);
                                                if let Some(b) = backends.get_mut(&account_id) {
                                                    b.session_count += 1;
                                                    let label = if !b.account_alias.is_empty() {
                                                        b.account_alias.as_str()
                                                    } else {
                                                        b.account_email.as_str()
                                                    };
                                                    eprintln!(
                                                        "[agy-route acp] session {sid_s} -> {label} via http://127.0.0.1:{}",
                                                        b.proxy_port
                                                    );
                                                }
                                                update_snapshot(&backends, &sessions, &client_name, &client_version);
                                            }
                                            let _ = write_client_json(&mut writer, &msg).await;
                                        }
                                        PendingKind::SessionFork { parent_client_sid } => {
                                            msg["id"] = pending.client_id;
                                            if let Some(sid) = msg
                                                .get("result")
                                                .and_then(|r| r.get("sessionId"))
                                                .and_then(|v| v.as_str())
                                            {
                                                let sid_s = sid.to_string();
                                                let parent = sessions.get(&parent_client_sid).cloned();
                                                sessions.insert(
                                                    sid_s.clone(),
                                                    VirtualSession {
                                                        account_id: account_id.clone(),
                                                        backend_sid: sid_s.clone(),
                                                        cwd: parent.as_ref().map(|p| p.cwd.clone()).unwrap_or_else(|| ".".into()),
                                                        mcp_servers: parent.as_ref().map(|p| p.mcp_servers.clone()).unwrap_or_else(|| json!([])),
                                                        mode_id: parent.as_ref().and_then(|p| p.mode_id.clone()),
                                                        config_options: parent.as_ref().map(|p| p.config_options.clone()).unwrap_or_default(),
                                                        transcript: parent.map(|p| p.transcript).unwrap_or_default(),
                                                        current_user_text: String::new(),
                                                        current_assistant_text: String::new(),
                                                    },
                                                );
                                                backend_sid_to_client_sid
                                                    .insert((account_id.clone(), sid_s.clone()), sid_s.clone());
                                                record_session_mapping(&data_dir, &sid_s, &account_id, &sid_s);
                                                if let Some(b) = backends.get_mut(&account_id) {
                                                    b.session_count += 1;
                                                }
                                                update_snapshot(&backends, &sessions, &client_name, &client_version);
                                            }
                                            let _ = write_client_json(&mut writer, &msg).await;
                                        }
                                        PendingKind::SessionClose(csid) => {
                                            msg["id"] = pending.client_id;
                                            if let Some(vs) = sessions.remove(&csid) {
                                                backend_sid_to_client_sid
                                                    .remove(&(vs.account_id.clone(), vs.backend_sid));
                                                if let Some(b) = backends.get_mut(&vs.account_id) {
                                                    b.session_count = b.session_count.saturating_sub(1);
                                                }
                                                update_snapshot(&backends, &sessions, &client_name, &client_version);
                                            }
                                            let _ = write_client_json(&mut writer, &msg).await;
                                        }
                                        PendingKind::SessionPrompt {
                                            client_sid,
                                            original_params,
                                            failover_attempts,
                                        } => {
                                            let is_429 = msg.get("error").is_some_and(is_rate_limit_error);
                                            if is_429 {
                                                let until = Utc::now().timestamp() + COOLDOWN_SECS_ON_RATE_LIMIT;
                                                cooldown_until.insert(account_id.clone(), until);
                                                let old_label = backends
                                                    .get_mut(&account_id)
                                                    .map(|b| {
                                                        b.rate_limited_until = Some(until);
                                                        if !b.account_alias.is_empty() {
                                                            b.account_alias.clone()
                                                        } else {
                                                            b.account_email.clone()
                                                        }
                                                    })
                                                    .unwrap_or_else(|| account_id.clone());

                                                // 尝试原地无缝热切换 + 上下文接力！
                                                if options.auto_failover
                                                    && failover_attempts < MAX_FAILOVER_ATTEMPTS_PER_TURN
                                                    && !client_sid.is_empty()
                                                    && sessions.contains_key(&client_sid)
                                                {
                                                    let now_ts = Utc::now().timestamp();
                                                    let active_cd: HashSet<String> = cooldown_until
                                                        .iter()
                                                        .filter(|(_, u)| **u > now_ts)
                                                        .map(|(k, _)| k.clone())
                                                        .collect();
                                                    let busy_ids: HashSet<String> = backends
                                                        .values()
                                                        .filter(|b| b.session_count > 0)
                                                        .map(|b| b.account_id.clone())
                                                        .collect();

                                                    if let Ok(next_acc_id) = factory
                                                        .select_account(
                                                            &options.account_selector,
                                                            &options.strategy,
                                                            &busy_ids,
                                                            &active_cd,
                                                        )
                                                        .await
                                                    {
                                                        if next_acc_id != account_id {
                                                            let vs_snap = sessions.get(&client_sid).cloned().unwrap();
                                                            let handoff_res: Result<(String, String, u16)> = async {
                                                                // 拉起全新顺位后端（若已有则重置以确保干净同步握手）
                                                                if let Some(existing) = backends.remove(&next_acc_id) {
                                                                    factory.on_backend_shutdown(&next_acc_id, existing.token_file_path.as_deref());
                                                                    if let Some(ref g) = existing._guard {
                                                                        g.terminate();
                                                                    }
                                                                }
                                                                let mut spawned = factory.spawn_backend(&next_acc_id).await?;
                                                                let new_label = if !spawned.account_alias.is_empty() {
                                                                    spawned.account_alias.clone()
                                                                } else {
                                                                    spawned.account_email.clone()
                                                                };
                                                                let new_port = spawned.proxy_port;

                                                                // 1) 重放 initialize
                                                                let init_params = cached_init_params.clone().unwrap_or_else(|| {
                                                                    json!({
                                                                        "protocolVersion": 1,
                                                                        "clientCapabilities": {},
                                                                        "clientInfo": {"name": "agy-route-acp", "version": env!("CARGO_PKG_VERSION")}
                                                                    })
                                                                });
                                                                let _ = sync_rpc_on_spawned(&mut spawned, 1, "initialize", init_params).await?;

                                                                // 2) 在新账号上建对应工作区新会话
                                                                let new_resp = sync_rpc_on_spawned(
                                                                    &mut spawned,
                                                                    2,
                                                                    "session/new",
                                                                    json!({
                                                                        "cwd": vs_snap.cwd,
                                                                        "mcpServers": vs_snap.mcp_servers
                                                                    }),
                                                                )
                                                                .await?;
                                                                let new_bsid = new_resp
                                                                    .get("result")
                                                                    .and_then(|r| r.get("sessionId"))
                                                                    .and_then(|v| v.as_str())
                                                                    .ok_or_else(|| anyhow!("接力新会话缺少 sessionId"))?
                                                                    .to_string();

                                                                // 3) 还原原会话选定的 mode 与 model/thought_level 等 configOptions
                                                                let mut step_id = 3u64;
                                                                if let Some(ref m) = vs_snap.mode_id {
                                                                    let _ = sync_rpc_on_spawned(
                                                                        &mut spawned,
                                                                        step_id,
                                                                        "session/set_mode",
                                                                        json!({"sessionId": new_bsid, "modeId": m}),
                                                                    )
                                                                    .await;
                                                                    step_id += 1;
                                                                }
                                                                for (cfg_k, cfg_v) in &vs_snap.config_options {
                                                                    let _ = sync_rpc_on_spawned(
                                                                        &mut spawned,
                                                                        step_id,
                                                                        "session/set_config_option",
                                                                        json!({"sessionId": new_bsid, "configId": cfg_k, "value": cfg_v}),
                                                                    )
                                                                    .await;
                                                                    step_id += 1;
                                                                }

                                                                attach_spawned_backend(spawned, &mut backends, &backend_tx);
                                                                Ok((new_bsid, new_label, new_port))
                                                            }
                                                            .await;

                                                            if let Ok((new_bsid, new_label, new_port)) = handoff_res {
                                                                // 热切换虚拟会话指针 & 回收旧后端内存
                                                                let preamble = if let Some(vs) = sessions.get_mut(&client_sid) {
                                                                    backend_sid_to_client_sid
                                                                        .remove(&(vs.account_id.clone(), vs.backend_sid.clone()));
                                                                    vs.account_id = next_acc_id.clone();
                                                                    vs.backend_sid = new_bsid.clone();
                                                                    vs.current_assistant_text.clear();
                                                                    backend_sid_to_client_sid
                                                                        .insert((next_acc_id.clone(), new_bsid.clone()), client_sid.clone());
                                                                    vs.build_handoff_preamble()
                                                                } else {
                                                                    None
                                                                };
                                                                if let Some(old_b) = backends.get_mut(&account_id) {
                                                                    old_b.session_count = old_b.session_count.saturating_sub(1);
                                                                }
                                                                if let Some(new_b) = backends.get_mut(&next_acc_id) {
                                                                    new_b.session_count += 1;
                                                                }
                                                                primary_account_id = Some(next_acc_id.clone());
                                                                record_session_mapping(&data_dir, &client_sid, &next_acc_id, &new_bsid);
                                                                reclaim_idle_cooled_backend(
                                                                    &account_id,
                                                                    &mut backends,
                                                                    &pending_client_reqs,
                                                                    &factory,
                                                                );
                                                                update_snapshot(&backends, &sessions, &client_name, &client_version);

                                                                eprintln!(
                                                                    "[agy-route acp] seamless failover {client_sid}: {old_label} -> {new_label} via http://127.0.0.1:{new_port}"
                                                                );

                                                                // 给客户端推送一条清晰的无缝换号提示流
                                                                let notice = json!({
                                                                    "jsonrpc": "2.0",
                                                                    "method": "session/update",
                                                                    "params": {
                                                                        "sessionId": client_sid,
                                                                        "update": {
                                                                            "sessionUpdate": "agent_message_chunk",
                                                                            "content": {
                                                                                "type": "text",
                                                                                "text": format!("> [agy-route] 账号 {old_label} 额度耗尽，已自动无缝切换至 {new_label} (:{new_port}) 继续...\n\n")
                                                                            }
                                                                        }
                                                                    }
                                                                });
                                                                let _ = write_client_json(&mut writer, &notice).await;

                                                                // 将附带上下文接力摘要的原始 prompt 重放给新账号后端
                                                                let retry_params = inject_handoff_into_prompt_params(
                                                                    &original_params,
                                                                    &new_bsid,
                                                                    preamble,
                                                                );
                                                                let retry_bid = next_backend_req_id;
                                                                next_backend_req_id += 1;
                                                                let retry_req = json!({
                                                                    "jsonrpc": "2.0",
                                                                    "id": retry_bid,
                                                                    "method": "session/prompt",
                                                                    "params": retry_params
                                                                });
                                                                pending_client_reqs.insert(
                                                                    (next_acc_id.clone(), retry_bid),
                                                                    PendingClientReq {
                                                                        client_id: pending.client_id,
                                                                        kind: PendingKind::SessionPrompt {
                                                                            client_sid,
                                                                            original_params,
                                                                            failover_attempts: failover_attempts + 1,
                                                                        },
                                                                    },
                                                                );
                                                                if let Some(nb) = backends.get(&next_acc_id) {
                                                                    if let Ok(s) = serde_json::to_string(&retry_req) {
                                                                        let _ = nb.stdin_tx.send(s);
                                                                    }
                                                                }
                                                                // 关键：本次 429 已被接力拦截，直接 continue 不把报错发给客户端！
                                                                continue;
                                                            }
                                                        }
                                                    }
                                                }

                                                // 无法接力（关闭开关或全账号池均已冷却）时，附带清晰提示返回错误
                                                if let Some(err) = msg.get_mut("error") {
                                                    if let Some(m) = err.get("message").and_then(|v| v.as_str()).map(str::to_string) {
                                                        err["message"] = Value::String(format!(
                                                            "{m} [agy-route: 账号 {old_label} 已标记 10 分钟冷却，新建会话或稍后重试将自动切至下一健康号]"
                                                        ));
                                                    }
                                                }
                                                update_snapshot(&backends, &sessions, &client_name, &client_version);
                                            } else if msg.get("result").is_some() {
                                                // 本轮对话成功，归档轻量流水供后续热切接力使用，并在后台节流刷新当前号最新配额
                                                if let Some(vs) = sessions.get_mut(&client_sid) {
                                                    vs.commit_current_turn();
                                                }
                                                factory.on_prompt_completed(&account_id);
                                            }
                                            msg["id"] = pending.client_id;
                                            let _ = write_client_json(&mut writer, &msg).await;
                                        }
                                        PendingKind::Initialize | PendingKind::PassThrough => {
                                            msg["id"] = pending.client_id;
                                            let _ = write_client_json(&mut writer, &msg).await;
                                        }
                                    }
                                }
                            }
                        } else if has_method && has_id {
                            // Case 2: 后端发起的反向请求（fs/*, terminal/*, session/request_permission）
                            if let Some(bsid) = msg
                                .get("params")
                                .and_then(|p| p.get("sessionId"))
                                .and_then(|v| v.as_str())
                                .map(str::to_string)
                            {
                                if let Some(csid) = backend_sid_to_client_sid.get(&(account_id.clone(), bsid)) {
                                    if let Some(p) = msg.get_mut("params").and_then(|v| v.as_object_mut()) {
                                        p.insert("sessionId".into(), Value::String(csid.clone()));
                                    }
                                }
                            }
                            let orig_id = msg["id"].clone();
                            let rewritten = next_reverse_id;
                            next_reverse_id += 1;
                            pending_reverse_reqs.insert(rewritten, (account_id, orig_id));
                            msg["id"] = json!(rewritten);
                            let _ = write_client_json(&mut writer, &msg).await;
                        } else {
                            // Case 3: 单向通知（session/update 等），还原虚拟 client_sid 并记录精简助手回复流水
                            if let Some(bsid) = msg
                                .get("params")
                                .and_then(|p| p.get("sessionId"))
                                .and_then(|v| v.as_str())
                                .map(str::to_string)
                            {
                                if let Some(csid) = backend_sid_to_client_sid.get(&(account_id.clone(), bsid)).cloned() {
                                    if let Some(p) = msg.get("params") {
                                        if let Some(chunk) = extract_update_assistant_text(p) {
                                            if let Some(vs) = sessions.get_mut(&csid) {
                                                vs.append_assistant_text(&chunk);
                                            }
                                        }
                                    }
                                    if let Some(p) = msg.get_mut("params").and_then(|v| v.as_object_mut()) {
                                        p.insert("sessionId".into(), Value::String(csid));
                                    }
                                }
                            }
                            let _ = write_client_json(&mut writer, &msg).await;
                        }
                    }
                    BackendInboxMsg::Closed { account_id } => {
                        if let Some(b) = backends.remove(&account_id) {
                            factory.on_backend_shutdown(&account_id, b.token_file_path.as_deref());
                        }
                        let dangling: Vec<(String, u64)> = pending_client_reqs
                            .keys()
                            .filter(|(aid, _)| aid == &account_id)
                            .cloned()
                            .collect();
                        for key in dangling {
                            if let Some(p) = pending_client_reqs.remove(&key) {
                                let _ = send_client_error(
                                    &mut writer,
                                    Some(p.client_id),
                                    -32603,
                                    "[agy-route] 底层账号 ACP 后端意外退出，请重试或新建会话".to_string(),
                                )
                                .await;
                            }
                        }
                        backend_sid_to_client_sid.retain(|(aid, _), _| aid != &account_id);
                        sessions.retain(|_, vs| vs.account_id != account_id);
                        if primary_account_id.as_deref() == Some(account_id.as_str()) {
                            primary_account_id = backends.keys().next().cloned();
                        }
                        update_snapshot(&backends, &sessions, &client_name, &client_version);
                    }
                }
            }
        }
    }

    for (acc_id, b) in backends.drain() {
        factory.on_backend_shutdown(&acc_id, b.token_file_path.as_deref());
        if let Some(ref g) = b._guard {
            g.terminate();
        }
    }
    remove_live_session_snapshot(&data_dir, pid);
    Ok(())
}

/// CLI 顶层入口：在真实 `stdin` / `stdout` 上启动 2ACP 聚合路由器。
pub async fn run_stdio_acp_router(options: AcpRouterOptions) -> Result<()> {
    use std::io::{BufRead, Write};

    let store = Arc::new(Store::open_default()?);
    let data_dir = store.data_dir().to_path_buf();
    let factory = Arc::new(RealAcpBackendFactory::new(store, options.clone()));

    let (mut in_writer, router_reader) = tokio::io::duplex(256 * 1024);
    let (router_writer, out_reader) = tokio::io::duplex(256 * 1024);

    let (in_tx, mut in_rx) = mpsc::unbounded_channel::<String>();
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        let mut reader = std::io::BufReader::new(stdin.lock());
        let mut buf = String::new();
        loop {
            buf.clear();
            match reader.read_line(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if in_tx.send(buf.clone()).is_err() {
                        break;
                    }
                }
            }
        }
    });
    tokio::spawn(async move {
        while let Some(line) = in_rx.recv().await {
            if in_writer.write_all(line.as_bytes()).await.is_err() {
                break;
            }
            if in_writer.flush().await.is_err() {
                break;
            }
        }
    });

    let out_pump = tokio::spawn(async move {
        let mut lines = BufReader::new(out_reader).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let stdout = std::io::stdout();
            let mut lock = stdout.lock();
            if lock.write_all(line.as_bytes()).is_err()
                || lock.write_all(b"\n").is_err()
                || lock.flush().is_err()
            {
                break;
            }
        }
    });

    let res = run_acp_router_io(
        router_reader,
        router_writer,
        factory.clone(),
        data_dir,
        options,
    )
    .await;
    let _ = out_pump.await;
    factory.stop_local_bridges().await;
    res
}

/// 一键 0 额度端到端握手自检：验证 `agy.exe` 版本、选号、独立 HTTP 代理连通、令牌物化、`initialize`、`session/new`（取回可用模型与模式）与 `session/close`。
pub async fn run_acp_self_test(store: &Store, account_query: Option<&str>) -> AcpSelfTestReport {
    let started = Instant::now();
    let checked_at = Utc::now().timestamp();
    let mut report = AcpSelfTestReport {
        checked_at,
        ..Default::default()
    };

    let settings = match store.load_settings() {
        Ok(s) => s,
        Err(e) => {
            report.error = Some(format!("读取配置失败: {e}"));
            return report;
        }
    };
    if !settings.acp_enabled {
        report.error = Some("ACP 服务当前已停用，请先开启总开关再自检".to_string());
        return report;
    }
    let agy_exe = find_agy_executable(&settings);
    report.agy_executable = agy_exe.display().to_string();

    let mut opts = AcpRouterOptions::from_settings(&settings);
    if let Some(q) = account_query {
        if !q.trim().is_empty() {
            opts.account_selector = q.trim().to_string();
        }
    }

    let store_arc = match Store::open_in(store.data_dir()) {
        Ok(s) => Arc::new(s),
        Err(e) => {
            report.error = Some(format!("打开数据库失败: {e}"));
            return report;
        }
    };
    let factory = Arc::new(RealAcpBackendFactory::new(store_arc.clone(), opts.clone()));

    let res = async {
        let acc_id = factory
            .select_account(
                &opts.account_selector,
                &opts.strategy,
                &HashSet::new(),
                &HashSet::new(),
            )
            .await?;
        let mut backend = factory.spawn_backend(&acc_id).await?;
        report.account_email = backend.account_email.clone();
        report.account_alias = backend.account_alias.clone();
        report.proxy_name = backend.proxy_name.clone();
        report.proxy_port = backend.proxy_port;

        let init_resp = sync_rpc_on_spawned(
            &mut backend,
            1,
            "initialize",
            json!({
                "protocolVersion": 1,
                "clientCapabilities": {"fs": {"readTextFile": false, "writeTextFile": false}, "terminal": false},
                "clientInfo": {"name": "agy-route-selftest", "version": env!("CARGO_PKG_VERSION")}
            }),
        )
        .await
        .context("initialize 握手失败")?;
        report.agy_version = init_resp
            .get("result")
            .and_then(|r| r.get("agentInfo"))
            .and_then(|a| a.get("version"))
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .to_string();

        let probe_cwd = std::env::temp_dir();
        let new_resp = sync_rpc_on_spawned(
            &mut backend,
            2,
            "session/new",
            json!({
                "cwd": probe_cwd.display().to_string(),
                "mcpServers": []
            }),
        )
        .await
        .context("session/new 失败（请检查该账号专属代理网络是否畅通）")?;

        let result = new_resp
            .get("result")
            .ok_or_else(|| anyhow!("session/new 缺少 result"))?;
        if let Some(models) = result
            .get("models")
            .and_then(|m| m.get("availableModels"))
            .and_then(|a| a.as_array())
        {
            report.models_count = models.len();
            report.sample_models = models
                .iter()
                .take(6)
                .filter_map(|m| m.get("modelId").and_then(|v| v.as_str()).map(str::to_string))
                .collect();
        }
        if let Some(modes) = result
            .get("modes")
            .and_then(|m| m.get("availableModes"))
            .and_then(|a| a.as_array())
        {
            report.modes = modes
                .iter()
                .filter_map(|m| m.get("id").and_then(|v| v.as_str()).map(str::to_string))
                .collect();
        }

        if let Some(sid) = result.get("sessionId").and_then(|v| v.as_str()) {
            let _ = sync_rpc_on_spawned(&mut backend, 3, "session/close", json!({"sessionId": sid})).await;
        }

        factory.on_backend_shutdown(&acc_id, backend.token_file_path.as_deref());
        if let Some(ref g) = backend._guard {
            g.terminate();
        }
        Ok::<(), anyhow::Error>(())
    }
    .await;

    factory.stop_local_bridges().await;
    report.latency_ms = started.elapsed().as_millis() as u64;
    match res {
        Ok(()) => report.ok = true,
        Err(e) => {
            report.ok = false;
            report.error = Some(e.to_string());
        }
    }
    report
}

async fn recv_id_with_timeout(
    rx: &mut mpsc::UnboundedReceiver<String>,
    target_id: u64,
    timeout: Duration,
) -> Result<Value> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let remain = deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(remain, rx.recv()).await {
            Ok(Some(line)) => {
                if let Ok(v) = serde_json::from_str::<Value>(&line) {
                    if v.get("id").and_then(|x| x.as_u64()) == Some(target_id) {
                        return Ok(v);
                    }
                }
            }
            Ok(None) => bail!("ACP 后端提前退出（EOF）"),
            Err(_) => bail!("等待 ACP 响应超时（{}s）", timeout.as_secs()),
        }
    }
    bail!("等待 ACP 响应超时")
}
