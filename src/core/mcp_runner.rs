//! 多账号并发隔离 `agy` CLI 执行引擎（供 MCP Server 使用）：
//!
//! 核心隔离机制：
//! 1. **专属单号端口强制隔离**：每个 worker 严格绑定目标账号的 `:109XX` 专属桥接端口，
//!    绝不走 `:18921` IDE 共享动态口（防止 IDE 切号瞬断或串流），也绝不回退直连；
//! 2. **预刷新 60 分钟满血 Token**：启动前检查目标账号剩余有效期，若不足 50 分钟则先经其专属
//!    `:109XX` 端口强制刷新并落盘，确保单次任务（硬上限 45 分钟）全程无需刷新、绝不回写污染 Keyring；
//! 3. **2 秒串行原子暂借并立即还原 Keyring（RAII Drop 守卫）**：
//!    因 `agy.exe` 仅在启动前 ~1.5 秒读一次全局 Windows Credential Manager 与 `cli installation_id`，
//!    执行器持有短互斥锁写入目标账号凭据 → 拉起子进程并盯住独立 `--log-file` 确认
//!    `OAuth: authenticated successfully as <target_email>` → 立刻将系统 Keyring 与 `installation_id`
//!    原样还原回 IDE 当前账号 → 释放短锁！若认证邮箱不匹配则立即强杀进程（Fail-Closed）。

use std::collections::HashMap;
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::{Mutex, RwLock, watch};

use crate::bridge::probe::ProxyTarget;
use crate::core::autoswitch::rank_auto_switch_candidates_with_egress;
use crate::core::fingerprint::{read_current_agy_installation_id, write_agy_installation_id};
use crate::core::keyring_win::{
    read_system_keyring_raw, write_and_verify_system_keyring, write_system_keyring_raw,
};
use crate::core::models::{AccountRecord, AppSettings};
use crate::core::oauth::refresh_access_token_via_target;
use crate::core::process::{ProcessTreeGuard as WorkerProcessTreeGuard, find_agy_executable};
use crate::core::storage::Store;
use crate::core::switcher::{
    detect_active_system_state_with_store, resolve_account_query, resolve_bound_proxy,
};

/// 单任务硬上限（45 分钟），严格低于 60 分钟 OAuth access_token 有效期，防止 worker 自行刷新回写 Keyring。
pub const MAX_WORKER_TIMEOUT_SECS: u64 = 2700;
/// 默认单任务超时（5 分钟）。
pub const DEFAULT_WORKER_TIMEOUT_SECS: u64 = 300;
/// 启动前要求 access_token 至少剩余 50 分钟，否则先经专属端口预刷新为满血 60 分钟。
pub const FRESH_TOKEN_MIN_REMAINING_SECS: i64 = 3000;
/// 等待 `agy.exe` 启动完成 OAuth 认证握手的超时时间（实测正常约 1.5s）。
const AUTH_HANDSHAKE_TIMEOUT_MS: u64 = 14_000;

/// MCP 调用方传入的 `agy` 执行请求。
#[derive(Clone, Debug, Deserialize)]
pub struct AgyExecRequest {
    /// 目标账号：支持短别名（如 `a`）、邮箱前缀、完整邮箱、列表序号，或 `"next"`（按编排顺位挑下一个健康号）；留空则使用当前 Keyring 账号。
    #[serde(default)]
    pub account: Option<String>,
    /// 要交给 `agy` 执行的提示词。
    pub prompt: String,
    /// 工作目录（可选，默认当前进程目录）。
    #[serde(default)]
    pub cwd: Option<String>,
    /// 指定模型（可选，透传 `--model`）。
    #[serde(default)]
    pub model: Option<String>,
    /// 推理力度（可选：`low|medium|high|xhigh|max`，透传 `--effort`）。
    #[serde(default)]
    pub effort: Option<String>,
    /// 执行模式（可选：`plan` | `accept-edits` | `auto`；默认 `plan` 只读安全模式）。
    #[serde(default)]
    pub mode: Option<String>,
    /// 是否显式跳过工具权限确认（默认 `false`，仅当调用方明确授权改文件/跑命令时传 `true`）。
    #[serde(default)]
    pub dangerously_skip_permissions: bool,
    /// 续聊已有会话 ID（可选，透传 `--conversation`）。
    #[serde(default)]
    pub conversation_id: Option<String>,
    /// 额外工作区目录列表（可选，重复透传 `--add-dir`）。
    #[serde(default)]
    pub add_dirs: Vec<String>,
    /// 超时秒数（默认 300s，硬上限 2700s = 45 分钟）。
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

/// `agy.exe --print --output-format json` 的标准结构化响应。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AgyJsonOutput {
    #[serde(default)]
    pub conversation_id: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub response: Option<String>,
    #[serde(default)]
    pub duration_seconds: Option<f64>,
    #[serde(default)]
    pub num_turns: Option<u64>,
    #[serde(default)]
    pub usage: Option<Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct McpJobSnapshot {
    pub job_id: String,
    /// `"running"` | `"completed"` | `"failed"` | `"killed"` | `"timeout"`
    pub status: String,
    pub account_email: String,
    pub account_alias: String,
    pub proxy_name: String,
    pub proxy_port: u16,
    pub cwd: String,
    pub mode: String,
    pub started_at: i64,
    pub finished_at: Option<i64>,
    pub elapsed_secs: u64,
    pub conversation_id: Option<String>,
    pub response: Option<String>,
    pub usage: Option<Value>,
    pub exit_code: Option<i32>,
    pub error: Option<String>,
}

struct ActiveJobEntry {
    snapshot: McpJobSnapshot,
    kill_tx: Option<watch::Sender<bool>>,
    done_tx: watch::Sender<bool>,
}

/// RAII 凭据租约守卫：确保暂借系统 Keyring 与 `cli installation_id` 后无论成功/失败/panic 均原样还原，
/// 并通过 DPAPI 加密租约日志支持进程被强杀/崩溃后的自动恢复。
pub struct KeyringLeaseGuard {
    active: bool,
    data_dir: Option<PathBuf>,
    prev_keyring_raw: Option<String>,
    prev_cli_inst_id: Option<String>,
}

impl KeyringLeaseGuard {
    /// 若目标账号与当前系统 Keyring 不一致，暂借并写入目标账号凭据；一致则返回无操作守卫。
    pub fn acquire_if_needed(
        account: &AccountRecord,
        active_email: Option<&str>,
        active_cli_inst: Option<&str>,
        data_dir: Option<&std::path::Path>,
    ) -> Result<Self> {
        let same_email = active_email.is_some_and(|e| e.eq_ignore_ascii_case(&account.email));
        let same_inst = active_cli_inst == Some(account.device_profile.agy_installation_id.as_str());
        if same_email && same_inst {
            return Ok(Self {
                active: false,
                data_dir: None,
                prev_keyring_raw: None,
                prev_cli_inst_id: None,
            });
        }

        let prev_keyring_raw = read_system_keyring_raw()?;
        let prev_cli_inst_id = read_current_agy_installation_id();

        if let Some(dir) = data_dir {
            crate::core::keyring_win::write_keyring_lease_journal(
                dir,
                prev_keyring_raw.as_deref(),
                prev_cli_inst_id.as_deref(),
            )
            .context("写入 Keyring 暂借崩溃自愈日志失败")?;
        }

        if let Err(e) = write_and_verify_system_keyring(account) {
            if let Some(ref raw) = prev_keyring_raw {
                let _ = write_system_keyring_raw(raw);
            }
            if let Some(dir) = data_dir {
                crate::core::keyring_win::clear_keyring_lease_journal(dir);
            }
            return Err(e).context("暂借写入目标账号系统 Keyring 失败");
        }
        if let Err(e) = write_agy_installation_id(&account.device_profile.agy_installation_id) {
            if let Some(ref raw) = prev_keyring_raw {
                let _ = write_system_keyring_raw(raw);
            }
            if let Some(dir) = data_dir {
                crate::core::keyring_win::clear_keyring_lease_journal(dir);
            }
            return Err(e).context("暂借写入目标账号 cli installation_id 失败");
        }

        Ok(Self {
            active: true,
            data_dir: data_dir.map(ToOwned::to_owned),
            prev_keyring_raw,
            prev_cli_inst_id,
        })
    }

    /// 立即将系统 Keyring 与 `cli installation_id` 原样还原并清理崩溃自愈日志（幂等）。
    pub fn restore(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        if let Some(ref raw) = self.prev_keyring_raw {
            let _ = write_system_keyring_raw(raw);
        }
        if let Some(ref inst) = self.prev_cli_inst_id {
            let _ = write_agy_installation_id(inst);
        }
        if let Some(ref dir) = self.data_dir {
            crate::core::keyring_win::clear_keyring_lease_journal(dir);
        }
    }
}

impl Drop for KeyringLeaseGuard {
    fn drop(&mut self) {
        self.restore();
    }
}

/// 从 `agy.exe --log-file` 日志文本中解析 `OAuth: authenticated successfully as <email>`。
pub fn parse_authenticated_email_from_log(log_text: &str) -> Option<String> {
    for line in log_text.lines() {
        if let Some((_, rest)) = line.split_once("OAuth: authenticated successfully as ") {
            let email = rest.trim().split_whitespace().next().unwrap_or("").trim();
            if !email.is_empty() {
                return Some(email.to_string());
            }
        }
        if let Some((_, rest)) = line.split_once("applyAuthResult: email=") {
            let email = rest.split(',').next().unwrap_or("").trim();
            if !email.is_empty() {
                return Some(email.to_string());
            }
        }
    }
    None
}

/// 从 `agy.exe --output-format json` 的 stdout 文本中稳健提取最后一个合法 JSON 响应对象。
pub fn parse_agy_json_output(stdout: &str) -> Option<AgyJsonOutput> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(parsed) = serde_json::from_str::<AgyJsonOutput>(trimmed) {
        if parsed.response.is_some() || parsed.conversation_id.is_some() || parsed.status.is_some()
        {
            return Some(parsed);
        }
    }
    // 兼容 stdout 混杂前导非 JSON 提示行：从末尾逐行尝试解析
    for line in trimmed.lines().rev() {
        let l = line.trim();
        if l.starts_with('{') && l.ends_with('}') {
            if let Ok(parsed) = serde_json::from_str::<AgyJsonOutput>(l) {
                if parsed.response.is_some()
                    || parsed.conversation_id.is_some()
                    || parsed.status.is_some()
                {
                    return Some(parsed);
                }
            }
        }
    }
    None
}

fn is_local_port_open(port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_ok()
}

/// 判断账号是否被用户允许暴露给 MCP Server 调度。
pub fn is_account_exposed_to_mcp(acc: &AccountRecord, settings: &AppSettings) -> bool {
    if settings.mcp_expose_mode.eq_ignore_ascii_case("selected") {
        settings.mcp_allowed_accounts.iter().any(|id| id == &acc.id)
    } else {
        true
    }
}

/// 计算账号当前有效的最低剩余配额百分比（自动识别已过 reset_time 的自然重置桶为 100%）。
pub fn account_min_effective_quota_pct(acc: &AccountRecord, now_unix: i64) -> Option<i32> {
    let q = acc.quota.as_ref()?;
    if !q.quota_groups.is_empty() {
        let mut min_frac: Option<f64> = None;
        for g in &q.quota_groups {
            for b in &g.buckets {
                let raw = b.remaining_fraction.clamp(0.0, 1.0);
                let is_reset = chrono::DateTime::parse_from_rfc3339(b.reset_time.trim())
                    .ok()
                    .map(|dt| dt.timestamp())
                    .is_some_and(|rt| q.fetched_at < rt && now_unix >= rt && raw < 1.0);
                let eff = if is_reset { 1.0 } else { raw };
                min_frac = Some(min_frac.map_or(eff, |cur| cur.min(eff)));
            }
        }
        return min_frac.map(|f| (f * 100.0).round().clamp(0.0, 100.0) as i32);
    }
    if !q.models.is_empty() {
        return q.models.iter().map(|m| m.percentage.clamp(0, 100)).min();
    }
    None
}

/// 校验账号是否同时满足 MCP 暴露白名单与额度保护止损线。
pub fn check_mcp_account_policy(
    acc: &AccountRecord,
    settings: &AppSettings,
    now_unix: i64,
) -> Result<()> {
    if !is_account_exposed_to_mcp(acc, settings) {
        bail!(
            "账号 {} 未加入 MCP 暴露白名单（当前模式：仅暴露勾选账号），请在 agy-route「MCP」页面勾选后重试",
            acc.email
        );
    }
    let floor = settings.mcp_quota_floor_pct.clamp(0, 80);
    if floor > 0 {
        if let Some(min_pct) = account_min_effective_quota_pct(acc, now_unix) {
            if min_pct <= floor {
                bail!(
                    "账号 {} 已触发 MCP 额度保护（当前最低剩余 {}% ≤ 保护线 {}%），已停止派发；请改用其他账号或传 account=\"next\"",
                    acc.email,
                    min_pct,
                    floor
                );
            }
        }
    }
    Ok(())
}

/// 全局 MCP 并发工作池管理器（管理多个不同账号的隔离 `agy.exe` worker）。
#[derive(Clone)]
pub struct McpJobManager {
    handshake_lock: Arc<Mutex<()>>,
    jobs: Arc<RwLock<HashMap<String, ActiveJobEntry>>>,
}

impl Default for McpJobManager {
    fn default() -> Self {
        Self::new()
    }
}

impl McpJobManager {
    pub fn new() -> Self {
        Self {
            handshake_lock: Arc::new(Mutex::new(())),
            jobs: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// 列出全部已暴露给 MCP 的健康账号（带别名、顺位、5H/周余量、额度保护状态与专属隔离端口）。
    pub fn list_dispatchable_accounts(&self) -> Result<Value> {
        let store = Store::open_default()?;
        let settings = store.load_settings()?;
        let accounts = store.list_accounts()?;
        let proxies = store.list_proxies()?;
        let (active_email, _) = detect_active_system_state_with_store(Some(&store), &settings);

        let now = Utc::now().timestamp();
        let floor = settings.mcp_quota_floor_pct.clamp(0, 80);
        let ranked = rank_auto_switch_candidates_with_egress(
            &accounts,
            &proxies,
            None,
            None,
            "",
            "",
            &settings.auto_switch_quota_group,
            0,
            0,
            &settings.auto_switch_order,
            true,
            settings.proxy_egress_enabled,
            &settings.default_local_hop,
            now,
        );

        let hop_target = ProxyTarget::from_hop_setting(&settings.default_local_hop);
        let mut rows = Vec::new();
        for (idx, acc) in accounts.iter().enumerate() {
            if acc.disabled {
                continue;
            }
            if !is_account_exposed_to_mcp(acc, &settings) {
                continue;
            }
            if acc.quota.as_ref().is_some_and(|q| q.has_ide_issue()) {
                continue;
            }
            let (proxy_name, port, port_online) = if settings.proxy_egress_enabled {
                let Some(ref pid) = acc.bound_proxy_id else {
                    continue;
                };
                let Some(proxy) = proxies.iter().find(|p| p.id == *pid) else {
                    continue;
                };
                if !proxy.enabled || proxy.hk_redirected == Some(true) {
                    continue;
                }
                let p = proxy.effective_port();
                (proxy.name.clone(), p, is_local_port_open(p))
            } else {
                (hop_target.display_label(), 0, true)
            };
            let queue_pos = settings
                .auto_switch_order
                .iter()
                .position(|id| id == &acc.id)
                .map(|i| i + 1);
            let is_active = active_email
                .as_deref()
                .is_some_and(|e| e.eq_ignore_ascii_case(&acc.email));
            let cand = ranked.iter().find(|c| c.account_id == acc.id);
            let min_pct = account_min_effective_quota_pct(acc, now);
            let quota_protected = floor > 0 && min_pct.is_some_and(|p| p <= floor);
            rows.push(serde_json::json!({
                "index": idx + 1,
                "email": acc.email,
                "alias": acc.cli_alias,
                "tier": acc.tier_label(),
                "is_current_ide_account": is_active,
                "queue_position": queue_pos,
                "proxy_name": proxy_name,
                "proxy_port": port,
                "proxy_online": port_online,
                "quota_5h_pct": cand.map(|c| (c.score_5h * 100.0).round() as i32),
                "quota_weekly_pct": cand.map(|c| (c.score_weekly * 100.0).round() as i32),
                "min_quota_pct": min_pct,
                "quota_protected": quota_protected,
                "available_for_dispatch": port_online && !quota_protected,
            }));
        }

        // 排好序：可派发优先 -> 编排顺位靠前 -> 当前激活号
        rows.sort_by(|a, b| {
            let ava = a["available_for_dispatch"].as_bool().unwrap_or(false);
            let avb = b["available_for_dispatch"].as_bool().unwrap_or(false);
            let qa = a["queue_position"].as_u64().unwrap_or(u64::MAX);
            let qb = b["queue_position"].as_u64().unwrap_or(u64::MAX);
            let ca = a["is_current_ide_account"].as_bool().unwrap_or(false);
            let cb = b["is_current_ide_account"].as_bool().unwrap_or(false);
            avb.cmp(&ava).then_with(|| qa.cmp(&qb)).then_with(|| cb.cmp(&ca))
        });

        let dispatchable_count = rows
            .iter()
            .filter(|r| r["available_for_dispatch"].as_bool().unwrap_or(false))
            .count();

        Ok(serde_json::json!({
            "active_keyring_email": active_email,
            "expose_mode": settings.mcp_expose_mode,
            "quota_floor_pct": floor,
            "allow_write_mode": settings.mcp_allow_write_mode,
            "total_exposed": rows.len(),
            "total_dispatchable": dispatchable_count,
            "accounts": rows,
        }))
    }

    /// 异步拉起一个隔离 `agy.exe` worker：完成预刷新与 2 秒认证握手并还原 Keyring 后立即返回 `McpJobSnapshot`。
    pub async fn spawn_job(&self, req: AgyExecRequest) -> Result<McpJobSnapshot> {
        let prompt = req.prompt.trim().to_string();
        if prompt.is_empty() {
            bail!("prompt 不能为空");
        }

        let store = Store::open_default()?;
        let settings = store.load_settings()?;
        let (active_email, active_inst) =
            detect_active_system_state_with_store(Some(&store), &settings);

        // 1. 解析目标账号（支持短别名 / 邮箱前缀 / 完整邮箱 / 序号 / "next" / 省略用当前号）
        let now = Utc::now().timestamp();
        let mut account = resolve_mcp_target_account(&store, &settings, req.account.as_deref(), active_email.as_deref())?;
        if account.disabled {
            bail!("目标账号 {} 已禁用，已阻断派发", account.email);
        }
        if account.quota.as_ref().is_some_and(|q| q.has_ide_issue()) {
            bail!("目标账号 {} 当前存在封禁/受限/待验证状态，已阻断派发", account.email);
        }
        // 1.5 MCP 暴露白名单 + 额度保护止损线硬门禁
        check_mcp_account_policy(&account, &settings, now)?;

        // 2. 解析出站路径：开启代理出口时 Fail-Closed 校验专属 :109XX 端口在线；关闭时走前置代理 / 本机直连
        let (http_target, proxy_name, single_port): (ProxyTarget, String, u16) =
            if settings.proxy_egress_enabled {
                let proxy = resolve_bound_proxy(&store, &account)?;
                let port = proxy.effective_port();
                if !is_local_port_open(port) {
                    // 尝试唤醒守护重载一次桥接端口
                    let _ = crate::cli::ensure_daemon_running(settings.control_port);
                    let deadline = Instant::now() + Duration::from_secs(4);
                    while Instant::now() < deadline && !is_local_port_open(port) {
                        tokio::time::sleep(Duration::from_millis(150)).await;
                    }
                }
                if !is_local_port_open(port) {
                    bail!(
                        "账号 {} 的专属隔离桥接端口 127.0.0.1:{port} ({}) 未监听，已 Fail-Closed 阻断启动（请确认 agy-route 托盘守护在线）",
                        account.email,
                        proxy.name
                    );
                }
                (ProxyTarget::LocalPort(port), proxy.name, port)
            } else {
                let t = ProxyTarget::from_hop_setting(&settings.default_local_hop);
                let label = t.display_label();
                (t, label, 0)
            };

        // 3. 预刷新满血 60 分钟 Token（经当前出站路径，统一归一化秒/毫秒时间戳，确保任务期内不触发 refresh 回写 Keyring）
        let exp_secs = crate::core::oauth::normalize_expiry_secs(account.token.expiry_timestamp);
        let remaining_secs = exp_secs.saturating_sub(now);
        if remaining_secs < FRESH_TOKEN_MIN_REMAINING_SECS
            || account.token.access_token.trim().is_empty()
        {
            let fresh = refresh_access_token_via_target(&account.token, &http_target)
                .await
                .with_context(|| {
                    format!(
                        "经 {} 预刷新 {} 的满血令牌失败",
                        http_target.display_label(),
                        account.email
                    )
                })?;
            account.token = fresh;
            let _ = store.update_account_token_only(&account.id, &account.token);
        }

        // 4. 校验工作目录与安全权限参数
        let cwd_path = match req.cwd.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(c) => {
                let p = PathBuf::from(c);
                if !p.is_dir() {
                    bail!("工作目录不存在或不是目录: {c}");
                }
                p
            }
            None => std::env::current_dir().context("无法获取当前工作目录")?,
        };
        let cwd_str = cwd_path.display().to_string();

        let timeout_secs = req
            .timeout_secs
            .unwrap_or(DEFAULT_WORKER_TIMEOUT_SECS)
            .clamp(15, MAX_WORKER_TIMEOUT_SECS);

        // 默认只读审查安全模式（plan），仅当显式指定 mode 或 dangerously_skip_permissions 才放开；若全局锁死只读则强制拦截写入
        let effective_mode = match req.mode.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(m) => {
                let low = m.to_ascii_lowercase();
                if !matches!(low.as_str(), "plan" | "accept-edits" | "auto") {
                    bail!("不支持的 mode '{m}'，仅支持 plan / accept-edits / auto");
                }
                low
            }
            None => {
                if req.dangerously_skip_permissions {
                    "auto".to_string()
                } else {
                    "plan".to_string()
                }
            }
        };
        if !settings.mcp_allow_write_mode
            && (effective_mode != "plan" || req.dangerously_skip_permissions)
        {
            bail!("已在 agy-route「MCP」页面锁定全局只读模式，拒绝写入/自动执行请求（mode={effective_mode}）");
        }

        let job_id = format!("agy-{}", &uuid::Uuid::new_v4().to_string()[..8]);
        let log_file = std::env::temp_dir().join(format!("agy-mcp-{job_id}.log"));
        let _ = std::fs::remove_file(&log_file);

        let agy_exe = find_agy_executable(&settings);
        let worker_proxy_url = if settings.proxy_egress_enabled {
            Some(format!("http://127.0.0.1:{single_port}"))
        } else if !settings.default_local_hop.trim().is_empty()
            && is_local_port_open(settings.ide_router_port)
        {
            // 优先复用 :18921 本地分流口（兼容纯 SOCKS5/混合跳板并保留直连例外规则）
            Some(format!("http://127.0.0.1:{}", settings.ide_router_port))
        } else {
            http_target.env_proxy_url()
        };

        let mut cmd = Command::new(&agy_exe);
        cmd.current_dir(&cwd_path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .arg("--log-file")
            .arg(&log_file)
            .arg("--output-format")
            .arg("json")
            .arg("--print-timeout")
            .arg(format!("{timeout_secs}s"))
            .arg("--mode")
            .arg(&effective_mode);
        if let Some(ref proxy_url) = worker_proxy_url {
            cmd.env("HTTP_PROXY", proxy_url)
                .env("HTTPS_PROXY", proxy_url)
                .env("ALL_PROXY", proxy_url)
                .env("http_proxy", proxy_url)
                .env("https_proxy", proxy_url)
                .env("all_proxy", proxy_url)
                .env("NO_PROXY", "127.0.0.1,localhost,::1")
                .env("no_proxy", "127.0.0.1,localhost,::1")
                .env("NODE_USE_ENV_PROXY", "1");
        } else {
            for k in [
                "HTTP_PROXY",
                "HTTPS_PROXY",
                "ALL_PROXY",
                "http_proxy",
                "https_proxy",
                "all_proxy",
                "NODE_USE_ENV_PROXY",
            ] {
                cmd.env_remove(k);
            }
        }

        if settings.ide_force_http1 {
            cmd.env("GODEBUG", "http2client=0");
        }
        if req.dangerously_skip_permissions {
            cmd.arg("--dangerously-skip-permissions");
        }
        if let Some(ref model) = req.model {
            let m = model.trim();
            if !m.is_empty() {
                cmd.arg("--model").arg(m);
            }
        }
        if let Some(ref effort) = req.effort {
            let e = effort.trim().to_ascii_lowercase();
            if !e.is_empty() {
                if !matches!(e.as_str(), "low" | "medium" | "high" | "xhigh" | "max") {
                    bail!("不支持的 effort '{effort}'，仅支持 low / medium / high / xhigh / max");
                }
                cmd.arg("--effort").arg(e);
            }
        }
        if let Some(ref cid) = req.conversation_id {
            let c = cid.trim();
            if !c.is_empty() {
                cmd.arg("--conversation").arg(c);
            }
        }
        for dir in &req.add_dirs {
            let d = dir.trim();
            if !d.is_empty() {
                cmd.arg("--add-dir").arg(d);
            }
        }
        cmd.arg("--print").arg(&prompt);

        #[cfg(windows)]
        {
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        #[cfg(unix)]
        {
            cmd.process_group(0);
        }

        // 5. 跨进程 + 进程内串行原子握手锁：写入目标 Keyring -> 启动 agy -> 日志确认目标邮箱认证成功 -> 立刻还原原 Keyring！
        let (mut child, job_guard) = {
            let _inproc_lock = self.handshake_lock.lock().await;
            let cross_lock = tokio::task::spawn_blocking(|| {
                crate::core::keyring_win::CrossProcessKeyringLock::acquire(25_000)
            })
            .await
            .context("等待跨进程 Keyring 锁任务异常")??;
            crate::core::keyring_win::recover_stale_keyring_lease_if_any(
                store.data_dir(),
                cross_lock.was_abandoned(),
            );

            // 在跨进程锁内重新读一次最新系统 Keyring，确保精准还原
            let (cur_em, cur_inst) =
                detect_active_system_state_with_store(Some(&store), &settings);
            let mut lease = KeyringLeaseGuard::acquire_if_needed(
                &account,
                cur_em.as_deref().or(active_email.as_deref()),
                cur_inst.as_deref().or(active_inst.as_deref()),
                Some(store.data_dir()),
            )?;

            let mut spawned = cmd.spawn().with_context(|| {
                format!("启动 agy CLI 失败（路径：{}）", agy_exe.display())
            })?;
            let tree_guard = WorkerProcessTreeGuard::attach(&spawned);

            // 无论是否发生暂借，均在跨进程锁保护下等待日志明确确认以目标账号完成认证（防止外部串号）
            let auth_res = wait_for_target_auth_handshake(
                &mut spawned,
                &log_file,
                &account.email,
                Duration::from_millis(AUTH_HANDSHAKE_TIMEOUT_MS),
            )
            .await;
            lease.restore();
            drop(cross_lock);
            if let Err(e) = auth_res {
                if let Some(ref g) = tree_guard {
                    g.terminate();
                }
                let _ = spawned.kill().await;
                let _ = std::fs::remove_file(&log_file);
                return Err(e);
            }
            (spawned, tree_guard)
        };

        let started_at = Utc::now().timestamp();
        let initial_snap = McpJobSnapshot {
            job_id: job_id.clone(),
            status: "running".into(),
            account_email: account.email.clone(),
            account_alias: account.cli_alias.clone(),
            proxy_name,
            proxy_port: single_port,
            cwd: cwd_str,
            mode: if req.dangerously_skip_permissions {
                format!("{effective_mode} (skip-permissions)")
            } else {
                effective_mode
            },
            started_at,
            finished_at: None,
            elapsed_secs: 0,
            conversation_id: req.conversation_id.clone(),
            response: None,
            usage: None,
            exit_code: None,
            error: None,
        };

        let (kill_tx, mut kill_rx) = watch::channel(false);
        let (done_tx, _done_rx) = watch::channel(false);

        {
            let mut guard = self.jobs.write().await;
            if guard.len() >= 64 {
                let mut completed_ids: Vec<(i64, String)> = guard
                    .iter()
                    .filter(|(_, e)| e.snapshot.finished_at.is_some())
                    .map(|(id, e)| (e.snapshot.finished_at.unwrap_or(0), id.clone()))
                    .collect();
                completed_ids.sort_by_key(|(ts, _)| *ts);
                for (_, old_id) in completed_ids.into_iter().take(16) {
                    guard.remove(&old_id);
                }
            }
            guard.insert(
                job_id.clone(),
                ActiveJobEntry {
                    snapshot: initial_snap.clone(),
                    kill_tx: Some(kill_tx),
                    done_tx: done_tx.clone(),
                },
            );
        }

        // 6. 移交后台任务：收集 stdout/stderr + 45 分钟硬超时保底 + Job Object 整树回收 + 自动清理临时日志
        let jobs_ref = self.jobs.clone();
        let jid_bg = job_id.clone();
        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        let hard_limit = Duration::from_secs((timeout_secs + 15).min(MAX_WORKER_TIMEOUT_SECS + 15));

        tokio::spawn(async move {
            let stdout_task = tokio::spawn(async move {
                let mut buf = Vec::new();
                if let Some(mut s) = stdout_pipe {
                    let _ = s.read_to_end(&mut buf).await;
                }
                String::from_utf8_lossy(&buf).to_string()
            });
            let stderr_task = tokio::spawn(async move {
                let mut buf = Vec::new();
                if let Some(mut s) = stderr_pipe {
                    let _ = s.read_to_end(&mut buf).await;
                }
                String::from_utf8_lossy(&buf).to_string()
            });

            let mut final_status = "completed".to_string();
            let mut exit_code = None;
            let mut error_msg: Option<String> = None;
            let mut terminated_early = false;

            tokio::select! {
                _ = kill_rx.changed() => {
                    terminated_early = true;
                    if let Some(ref g) = job_guard {
                        g.terminate();
                    }
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    final_status = "killed".into();
                    error_msg = Some("任务已被调用方主动终止".into());
                }
                _ = tokio::time::sleep(hard_limit) => {
                    terminated_early = true;
                    if let Some(ref g) = job_guard {
                        g.terminate();
                    }
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    final_status = "timeout".into();
                    error_msg = Some(format!("任务超过硬上限 {}s，已自动终止以防止 Token 过期回写", hard_limit.as_secs()));
                }
                wait_res = child.wait() => {
                    if let Some(ref g) = job_guard {
                        g.terminate();
                    }
                    match wait_res {
                        Ok(st) => {
                            exit_code = st.code();
                            if !st.success() {
                                final_status = "failed".into();
                            }
                        }
                        Err(e) => {
                            final_status = "failed".into();
                            error_msg = Some(format!("等待子进程异常: {e}"));
                        }
                    }
                }
            }
            drop(job_guard);

            let pipe_wait = if terminated_early {
                Duration::from_secs(2)
            } else {
                Duration::from_secs(5)
            };
            let stdout_text = tokio::time::timeout(pipe_wait, stdout_task)
                .await
                .ok()
                .and_then(|r| r.ok())
                .unwrap_or_default();
            let stderr_text = tokio::time::timeout(pipe_wait, stderr_task)
                .await
                .ok()
                .and_then(|r| r.ok())
                .unwrap_or_default();
            let _ = std::fs::remove_file(&log_file);

            let parsed = parse_agy_json_output(&stdout_text);
            let finished_at = Utc::now().timestamp();

            let mut guard = jobs_ref.write().await;
            if let Some(entry) = guard.get_mut(&jid_bg) {
                entry.kill_tx = None;
                entry.snapshot.finished_at = Some(finished_at);
                entry.snapshot.elapsed_secs = finished_at.saturating_sub(started_at) as u64;
                entry.snapshot.exit_code = exit_code;

                if let Some(p) = parsed {
                    if p.conversation_id.is_some() {
                        entry.snapshot.conversation_id = p.conversation_id;
                    }
                    entry.snapshot.response = p.response;
                    entry.snapshot.usage = p.usage;
                    if final_status == "completed"
                        && p.status
                            .as_deref()
                            .is_some_and(|s| !s.eq_ignore_ascii_case("SUCCESS"))
                    {
                        final_status = "failed".into();
                    }
                } else if !stdout_text.trim().is_empty() {
                    entry.snapshot.response = Some(stdout_text.trim().to_string());
                }

                if final_status == "failed" && error_msg.is_none() {
                    let tail = stderr_text.trim();
                    error_msg = Some(if !tail.is_empty() {
                        tail.chars().take(600).collect()
                    } else {
                        format!("agy.exe 退出码 {:?}", exit_code)
                    });
                }
                entry.snapshot.status = final_status;
                entry.snapshot.error = error_msg;
            }
            let _ = done_tx.send(true);
        });

        Ok(initial_snap)
    }

    /// 同步执行单个任务：完成启动握手并等待结束返回完整结果。
    pub async fn run_sync(&self, req: AgyExecRequest) -> Result<McpJobSnapshot> {
        let wait_limit = req
            .timeout_secs
            .unwrap_or(DEFAULT_WORKER_TIMEOUT_SECS)
            .clamp(15, MAX_WORKER_TIMEOUT_SECS)
            + 20;
        let started = self.spawn_job(req).await?;
        let snaps = self.wait_jobs(&[started.job_id.clone()], wait_limit).await;
        snaps
            .into_iter()
            .next()
            .ok_or_else(|| anyhow!("任务状态丢失: {}", started.job_id))
    }

    /// 查询单个或全部任务实时状态。
    pub async fn get_status(&self, job_id: Option<&str>) -> Vec<McpJobSnapshot> {
        let now = Utc::now().timestamp();
        let guard = self.jobs.read().await;
        let mut out: Vec<McpJobSnapshot> = match job_id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(id) => guard
                .get(id)
                .map(|e| {
                    let mut s = e.snapshot.clone();
                    if s.finished_at.is_none() {
                        s.elapsed_secs = now.saturating_sub(s.started_at) as u64;
                    }
                    s
                })
                .into_iter()
                .collect(),
            None => guard
                .values()
                .map(|e| {
                    let mut s = e.snapshot.clone();
                    if s.finished_at.is_none() {
                        s.elapsed_secs = now.saturating_sub(s.started_at) as u64;
                    }
                    s
                })
                .collect(),
        };
        out.sort_by(|a, b| b.started_at.cmp(&a.started_at));
        out
    }

    /// 等待指定的一批 `job_id` 全部完成（或超时返回当前最新快照）。
    pub async fn wait_jobs(&self, job_ids: &[String], timeout_secs: u64) -> Vec<McpJobSnapshot> {
        let deadline = Instant::now() + Duration::from_secs(timeout_secs.clamp(1, MAX_WORKER_TIMEOUT_SECS + 30));
        let mut receivers: Vec<watch::Receiver<bool>> = {
            let guard = self.jobs.read().await;
            job_ids
                .iter()
                .filter_map(|id| guard.get(id.trim()).map(|e| e.done_tx.subscribe()))
                .collect()
        };

        for rx in &mut receivers {
            while !*rx.borrow() {
                let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                    break;
                };
                if tokio::time::timeout(rem, rx.changed()).await.is_err() {
                    break;
                }
            }
        }

        let now = Utc::now().timestamp();
        let guard = self.jobs.read().await;
        job_ids
            .iter()
            .filter_map(|id| {
                guard.get(id.trim()).map(|e| {
                    let mut s = e.snapshot.clone();
                    if s.finished_at.is_none() {
                        s.elapsed_secs = now.saturating_sub(s.started_at) as u64;
                    }
                    s
                })
            })
            .collect()
    }

    /// 主动终止指定后台任务。
    pub async fn kill_job(&self, job_id: &str) -> Result<McpJobSnapshot> {
        let trimmed = job_id.trim();
        let done_rx = {
            let guard = self.jobs.read().await;
            let entry = guard
                .get(trimmed)
                .ok_or_else(|| anyhow!("未找到任务 ID: {trimmed}"))?;
            if let Some(ref tx) = entry.kill_tx {
                let _ = tx.send(true);
            }
            entry.done_tx.subscribe()
        };

        let mut rx = done_rx;
        let _ = tokio::time::timeout(Duration::from_secs(5), async {
            while !*rx.borrow() {
                if rx.changed().await.is_err() {
                    break;
                }
            }
        })
        .await;

        self.get_status(Some(trimmed))
            .await
            .into_iter()
            .next()
            .ok_or_else(|| anyhow!("任务状态丢失: {trimmed}"))
    }

    /// MCP Server 退出时清理全部仍在运行的后台 worker，杜绝孤儿进程。
    pub async fn kill_all_running(&self) {
        let running_ids: Vec<String> = {
            let guard = self.jobs.read().await;
            guard
                .iter()
                .filter(|(_, e)| e.snapshot.status == "running")
                .map(|(k, _)| k.clone())
                .collect()
        };
        for id in running_ids {
            let _ = self.kill_job(&id).await;
        }
    }
}

fn resolve_mcp_target_account(
    store: &Store,
    settings: &AppSettings,
    requested: Option<&str>,
    active_email: Option<&str>,
) -> Result<AccountRecord> {
    let q = requested.map(str::trim).unwrap_or("");
    if q.is_empty() {
        let em = active_email
            .ok_or_else(|| anyhow!("未指定 account 且当前系统 Keyring 未登录账号"))?;
        return store
            .find_account_by_email(em)?
            .ok_or_else(|| anyhow!("当前 Keyring 账号 {em} 未纳入 agy-route 管理"));
    }
    if q.eq_ignore_ascii_case("next") {
        let now = Utc::now().timestamp();
        let all_accounts = store.list_accounts()?;
        let exposed_accounts: Vec<AccountRecord> = all_accounts
            .into_iter()
            .filter(|a| is_account_exposed_to_mcp(a, settings))
            .collect();
        let proxies = store.list_proxies()?;
        let effective_floor = settings
            .auto_switch_min_pct
            .max(settings.mcp_quota_floor_pct.clamp(0, 80));
        let candidates = rank_auto_switch_candidates_with_egress(
            &exposed_accounts,
            &proxies,
            None,
            active_email,
            "",
            "",
            &settings.auto_switch_quota_group,
            effective_floor,
            settings.mcp_quota_floor_pct.clamp(0, 80),
            &settings.auto_switch_order,
            settings.auto_switch_fallback_pool,
            settings.proxy_egress_enabled,
            &settings.default_local_hop,
            now,
        );
        let best = candidates
            .into_iter()
            .next()
            .ok_or_else(|| {
                anyhow!(
                    "没有符合 MCP 白名单且高于额度保护线（>{}%）的可用健康账号",
                    settings.mcp_quota_floor_pct.clamp(0, 80)
                )
            })?;
        return store
            .get_account(&best.account_id)?
            .ok_or_else(|| anyhow!("候选账号不存在: {}", best.account_id));
    }
    resolve_account_query(store, q)
}

async fn wait_for_target_auth_handshake(
    child: &mut tokio::process::Child,
    log_path: &Path,
    expected_email: &str,
    max_wait: Duration,
) -> Result<()> {
    let deadline = Instant::now() + max_wait;
    while Instant::now() < deadline {
        if let Ok(content) = std::fs::read_to_string(log_path) {
            if let Some(authed_email) = parse_authenticated_email_from_log(&content) {
                if authed_email.eq_ignore_ascii_case(expected_email) {
                    return Ok(());
                }
                bail!(
                    "安全拦截（Fail-Closed）：目标账号为 {expected_email}，但 agy.exe 实际认证为 {authed_email}，已立即终止进程并还原系统 Keyring"
                );
            }
        }
        if let Ok(Some(exit_st)) = child.try_wait() {
            bail!(
                "agy.exe 在认证握手完成前提前退出（退出码 {:?}），已自动还原系统 Keyring",
                exit_st.code()
            );
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    bail!(
        "等待 agy.exe 完成 {} 认证握手超时（>{}s），已强杀进程并还原系统 Keyring",
        expected_email,
        max_wait.as_secs()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_authenticated_email_handles_both_log_formats() {
        let log1 = "I1207 09:36:31.773915 1 server_oauth.go:226] OAuth: authenticated successfully as worker1@example.com\n";
        assert_eq!(
            parse_authenticated_email_from_log(log1).as_deref(),
            Some("worker1@example.com")
        );

        let log2 = "I1207 09:36:31.773915 1 server_oauth.go:221] applyAuthResult: email=worker2@example.com, authMethod=consumer, quotaProject=\n";
        assert_eq!(
            parse_authenticated_email_from_log(log2).as_deref(),
            Some("worker2@example.com")
        );

        assert_eq!(parse_authenticated_email_from_log("no auth line yet"), None);
    }

    #[test]
    fn parse_agy_json_output_extracts_clean_and_prefixed_payload() {
        let raw = r#"{"conversation_id":"358b74e3-b74b-4aa5-9b88-b63f6af3ecd8","status":"SUCCESS","response":"PONG\n","duration_seconds":3.95,"num_turns":1,"usage":{"total_tokens":2111}}"#;
        let parsed = parse_agy_json_output(raw).unwrap();
        assert_eq!(
            parsed.conversation_id.as_deref(),
            Some("358b74e3-b74b-4aa5-9b88-b63f6af3ecd8")
        );
        assert_eq!(parsed.status.as_deref(), Some("SUCCESS"));
        assert_eq!(parsed.response.as_deref(), Some("PONG\n"));

        let prefixed = format!("some warning line\n{raw}\n");
        let parsed2 = parse_agy_json_output(&prefixed).unwrap();
        assert_eq!(parsed2.response.as_deref(), Some("PONG\n"));
    }

    #[test]
    fn mcp_whitelist_and_quota_floor_policy_blocks_and_recovers() {
        use crate::core::models::{DeviceProfile, OAuthToken, QuotaBucket, QuotaGroup, QuotaSnapshot};

        let now = 1_800_000_000i64;
        let mut acc = AccountRecord {
            id: "acc-1".into(),
            email: "worker@example.com".into(),
            name: None,
            token: OAuthToken {
                access_token: "t".into(),
                refresh_token: "r".into(),
                expiry_timestamp: now + 3600,
                project_id: None,
                id_token: None,
                oauth_client_key: None,
            },
            device_profile: DeviceProfile::generate(),
            bound_proxy_id: Some("p1".into()),
            browser_profile_dir: None,
            quota: Some(QuotaSnapshot {
                subscription_tier: Some("PRO".into()),
                quota_groups: vec![QuotaGroup {
                    display_name: "Gemini Models".into(),
                    description: None,
                    buckets: vec![QuotaBucket {
                        bucket_id: "g-5h".into(),
                        window: "5h".into(),
                        remaining_fraction: 0.18,
                        reset_time: chrono::DateTime::from_timestamp(now + 3600, 0)
                            .unwrap()
                            .to_rfc3339(),
                        display_name: None,
                    }],
                }],
                fetched_at: now - 60,
                ..Default::default()
            }),
            disabled: false,
            disabled_reason: None,
            created_at: now - 1000,
            last_used_at: None,
            notes: String::new(),
            cli_alias: "w1".into(),
            starred: false,
        };

        let mut settings = AppSettings::default();
        settings.mcp_expose_mode = "selected".into();
        settings.mcp_allowed_accounts = vec!["other-acc".into()];
        settings.mcp_quota_floor_pct = 20;

        // 1. 不在白名单 -> 拒绝
        assert!(check_mcp_account_policy(&acc, &settings, now).is_err());

        // 2. 加入白名单，但剩余 18% <= 保护线 20% -> 触发额度保护拒绝
        settings.mcp_allowed_accounts.push("acc-1".into());
        assert!(check_mcp_account_policy(&acc, &settings, now).is_err());

        // 3. 保护线调至 15%（18% > 15%）-> 放行
        settings.mcp_quota_floor_pct = 15;
        assert!(check_mcp_account_policy(&acc, &settings, now).is_ok());

        // 4. 保护线 20%，但 reset_time 已过（自然重置为 100%）-> 放行
        settings.mcp_quota_floor_pct = 20;
        acc.quota.as_mut().unwrap().quota_groups[0].buckets[0].reset_time =
            chrono::DateTime::from_timestamp(now - 10, 0)
                .unwrap()
                .to_rfc3339();
        assert!(check_mcp_account_policy(&acc, &settings, now).is_ok());
    }
}
