use anyhow::{Context, Result, anyhow, bail};

use crate::bridge::BridgeManager;
use crate::bridge::probe::{
    DEFAULT_PREFLIGHT_TIMEOUT_SECS, ProxyTarget, preflight_google_api_for_target,
};
use crate::bridge::split::IdeSplitPolicy;
use crate::core::fingerprint::{
    clean_electron_tracking_state, clear_credential_user_scope, ensure_baseline_backup,
    sync_app_storage_onboarding, write_agy_installation_id, write_desktop_device_profile,
};
use crate::core::keyring_win::{sync_file_credentials, write_and_verify_system_keyring};
use crate::core::models::{AccountRecord, AppSettings, ProxyNode, SwitchTarget};
use crate::core::oauth::{ensure_fresh_token_via_target, is_gcp_enterprise_client};
use crate::core::process::{
    close_desktop_processes, launch_agy_terminal_window_with_proxy,
    launch_desktop_with_optional_proxy_args, list_running_agy_pids, list_running_desktop_pids,
};
use crate::core::quota::check_ide_eligibility_via_target;
use crate::core::storage::Store;
use crate::core::vscdb::inject_vscdb_for_target;

#[derive(Clone, Debug)]
pub struct SwitchOptions {
    pub target: SwitchTarget,
    /// 切换后是否立即带代理拉起客户端（对 `agy` 弹出独立代理终端；对桌面端经 IDE 动态路由口拉起进程）
    pub launch_after_switch: bool,
    /// 仅对 `agy` 生效：拉起终端后是否附加 `--continue`
    pub agy_continue: bool,
    /// 忽略正在运行的 `agy.exe` 冲突警告继续写入
    pub force_if_agy_running: bool,
}

#[derive(Clone, Debug)]
pub struct SwitchOutcome {
    pub account_id: String,
    pub email: String,
    pub target: SwitchTarget,
    pub proxy_name: String,
    /// 该账号自身出口节点对应的端口（用于 `agy` CLI）
    pub local_port: u16,
    /// 桌面端/IDE 实际使用的免 TUN 动态路由端口（如 `18921`）
    pub ide_router_port: Option<u16>,
    pub token_refreshed: bool,
    pub vscdb_updated: bool,
    pub scope_cleared: bool,
    pub app_storage_synced: bool,
    pub launched: bool,
    pub warning: Option<String>,
}

/// 严格按门禁顺序执行单账号切换事务：
/// 1. 校验账号已绑定有效出口节点且节点启用、未送中
/// 2. 确保出口端口在线；桌面端同时确保 IDE 动态路由口（默认 18921）常驻监听
/// 3. 如令牌临近过期，经该专属桥接刷新 `access_token`
/// 4. 首次接管自动留存原机基线备份（含增量补备 2.x 指纹与 app_storage）
/// 5. Fail-Closed 关停旧客户端与 `language_server*.exe`（及检测冲突 `agy.exe`）
/// 6. 原子切换 `18921` IDE 动态路由口指向目标账号出口并瞬断旧连接
/// 7. 原子写入 Windows Credential Manager（含回读断言）+ 清理 `credential-user-scope` + 同步 `app_storage.json` + 全套设备指纹与 vscdb
/// 8. 记录审计日志并按需以进程级专属免 TUN 代理拉起目标客户端
pub async fn perform_account_switch(
    store: &Store,
    bridge: &BridgeManager,
    account_id: &str,
    opts: SwitchOptions,
) -> Result<SwitchOutcome> {
    let settings = store.load_settings()?;
    let mut account = store
        .get_account(account_id)?
        .ok_or_else(|| anyhow!("账号不存在: {account_id}"))?;

    if account.disabled {
        bail!(
            "账号 {} 已被禁用（{}），请先解除禁用后再切换",
            account.email,
            account.disabled_reason.as_deref().unwrap_or("无说明")
        );
    }

    // 解析出站路径：开启代理出口时强制绑定并确保节点端口在线；关闭代理出口时清理账号代理层，改走前置代理或本机直连
    let (bound_proxy, http_target, local_port, proxy_name, proxy_id_opt): (
        Option<ProxyNode>,
        ProxyTarget,
        u16,
        String,
        Option<String>,
    ) = if settings.proxy_egress_enabled {
        let proxy = resolve_bound_proxy(store, &account)?;
        let port = if crate::bridge::check_local_port_open("127.0.0.1", proxy.effective_port(), 150)
            .await
            .is_some()
        {
            proxy.effective_port()
        } else {
            bridge.ensure_node_running(&proxy).await?
        };
        let pname = proxy.name.clone();
        let pid = proxy.id.clone();
        (
            Some(proxy),
            ProxyTarget::LocalPort(port),
            port,
            pname,
            Some(pid),
        )
    } else {
        let target = ProxyTarget::from_hop_setting(&settings.default_local_hop);
        let label = target.display_label();
        (None, target, 0, label, None)
    };
    let logged_port = (local_port > 0).then_some(local_port);

    // 门禁：若存在运行中的 agy.exe 进程，防止旧 CLI 退出时回写覆盖 Keyring
    let mut warning = None;
    let running_agy = list_running_agy_pids();
    if !running_agy.is_empty() {
        if opts.target == SwitchTarget::Agy && !opts.force_if_agy_running {
            bail!(
                "检测到运行中的 agy.exe 进程 (PID {:?})，为防止旧会话退出时回写覆盖系统凭据，请先关闭旧终端或确认强制切换",
                running_agy
            );
        }
        warning = Some(format!(
            "切换时存在运行中的 agy.exe (PID {:?})，请勿让旧终端覆盖凭据",
            running_agy
        ));
    }

    // 桌面端 / Antigravity IDE 切号前先执行轻量出口预检（Fail-Closed）：
    // 在不动当前 :18921 动态路由与运行窗口的前提下，验证目标出站路径可完成到 Google API 的真实 TLS 握手，
    // 防止旧 Token 尚未过期且 check_ide_eligibility 网络超时被静默跳过时，把正常窗口切入故障出口。
    let app_label = if opts.target == SwitchTarget::Ide {
        "Antigravity IDE"
    } else {
        "Antigravity"
    };
    if matches!(opts.target, SwitchTarget::Classic | SwitchTarget::Ide) && !opts.force_if_agy_running
    {
        let checked_at = chrono::Utc::now().timestamp();
        match preflight_google_api_for_target(&http_target, DEFAULT_PREFLIGHT_TIMEOUT_SECS).await {
            Ok(latency_ms) => {
                if let Some(ref proxy) = bound_proxy {
                    let _ = store.update_proxy_preflight_status(
                        &proxy.id,
                        Some(latency_ms),
                        None,
                        checked_at,
                    );
                }
            }
            Err(e) => {
                if let Some(ref proxy) = bound_proxy {
                    let node_err = format!("Google API 预检失败: {e}");
                    let _ = store.update_proxy_preflight_status(
                        &proxy.id,
                        None,
                        Some(&node_err),
                        checked_at,
                    );
                }
                let err_msg = if let Some(ref proxy) = bound_proxy {
                    format!(
                        "已拦截切 {app_label}（保留当前窗口与凭据未改动）：{} 绑定的出口「{}」(:{local_port}) 无法连通 Google API（{e}）。请在代理工具切换可用节点或在「代理桥」改绑健康出口后重试",
                        account.email, proxy.name
                    )
                } else {
                    format!(
                        "已拦截切 {app_label}（保留当前窗口与凭据未改动）：经 {} 无法连通 Google API（{e}）。请检查前置代理或网络连通性后重试",
                        proxy_name
                    )
                };
                let _ = store.record_switch_event(
                    &account.id,
                    &account.email,
                    opts.target.as_str(),
                    proxy_id_opt.as_deref(),
                    logged_port,
                    false,
                    &err_msg,
                );
                bail!("{err_msg}");
            }
        }
    }

    // 经当前出站路径确保 access_token 有效
    let (fresh_token, token_refreshed) =
        match ensure_fresh_token_via_target(&account.token, &http_target).await {
            Ok(v) => v,
            Err(e) => {
                let _ = store.record_switch_event(
                    &account.id,
                    &account.email,
                    opts.target.as_str(),
                    proxy_id_opt.as_deref(),
                    logged_port,
                    false,
                    &format!("令牌刷新失败: {e}"),
                );
                return Err(e);
            }
        };

    if token_refreshed {
        account.token = fresh_token;
        store.upsert_account(&account)?;
    }

    // 切号前实时做一次 loadCodeAssist 资格门禁（在关闭旧 IDE 之前拦截，避免切入被封禁或卡登录页的账号）
    if !opts.force_if_agy_running {
        if let Ok(elig) = check_ide_eligibility_via_target(
            &account.token.access_token,
            &http_target,
            &settings.hub_user_agent(),
        )
        .await
        {
            if elig.fetched {
                let mut snap = account.quota.clone().unwrap_or_default();
                if elig.subscription_tier.is_some() {
                    snap.subscription_tier = elig.subscription_tier.clone();
                }
                if elig.raw_tier.is_some() {
                    snap.raw_tier = elig.raw_tier.clone();
                }
                if let Some(ref pid) = elig.project_id {
                    account.token.project_id = Some(pid.clone());
                }
                if elig.ban_probe_status.is_some() {
                    snap.ban_probe_status = elig.ban_probe_status.clone();
                    snap.ban_probe_at = elig.ban_probe_at;
                }
                let is_ban = elig.ban_probe_status.as_deref() == Some("banned");
                // 对 CLI (agy) 仅在数据面确认 TOS 封禁时拦截；对 Classic/IDE 在任何 ide_ineligible (含 TOS 封禁 / 需验证 / 地区受限) 时拦截
                let should_block = if matches!(opts.target, SwitchTarget::Classic | SwitchTarget::Ide) {
                    elig.ide_ineligible
                } else {
                    is_ban
                };
                if elig.ide_ineligible {
                    snap.ide_ineligible = true;
                    if is_ban {
                        snap.is_forbidden = true;
                        snap.validation_required = false;
                    } else {
                        snap.validation_required = snap.validation_required || elig.validation_required;
                    }
                    if elig.reason_code.is_some() {
                        snap.ineligible_reason_code = elig.reason_code.clone();
                    }
                    if elig.reason_message.is_some() {
                        snap.ineligible_reason_message = elig.reason_message.clone();
                    }
                    if elig.validation_url.is_some() {
                        snap.validation_url = elig.validation_url.clone();
                    }
                    if elig.forbidden_body.is_some() {
                        snap.is_forbidden = true;
                        snap.forbidden_reason = elig.forbidden_body.clone();
                    }
                    account.quota = Some(snap.clone());
                    let _ = store.upsert_account(&account);
                    let _ = store.save_quota_snapshot(&account.id, &snap);

                    if should_block {
                        let code = elig
                            .reason_code
                            .as_deref()
                            .unwrap_or("INELIGIBLE");
                        let detail = elig
                            .reason_message
                            .as_deref()
                            .unwrap_or("账号被 Google 判为不可用或封禁");
                        let url_hint = elig
                            .validation_url
                            .as_deref()
                            .map(|u| {
                                if is_ban {
                                    format!(" | 申诉链接: {u}")
                                } else {
                                    format!(" | 验证链接: {u}")
                                }
                            })
                            .unwrap_or_default();
                        let err_msg = if is_ban {
                            format!(
                                "已拦截切号：{} 被 Google 反重力封禁 {code}（{detail}），已标记为「TOS封禁」并保留当前环境未改动{url_hint}",
                                account.email
                            )
                        } else {
                            format!(
                                "已拦截切 {app_label}：{} 被 Google 判为 {code}（{detail}），切过去会卡登录页，已保留当前 {app_label} 与凭据未改动{url_hint}",
                                account.email
                            )
                        };
                        let _ = store.record_switch_event(
                            &account.id,
                            &account.email,
                            opts.target.as_str(),
                            proxy_id_opt.as_deref(),
                            logged_port,
                            false,
                            &err_msg,
                        );
                        bail!("{err_msg}");
                    }
                } else if (snap.ide_ineligible || snap.is_forbidden)
                    && (!snap.is_banned() || elig.ban_probe_status.as_deref() == Some("ok"))
                {
                    // 之前因出口地区或封禁标记受限，现控制面与数据面探针均已恢复正常，清除旧标记
                    snap.ide_ineligible = false;
                    snap.validation_required = false;
                    snap.is_forbidden = false;
                    snap.ineligible_reason_code = None;
                    snap.ineligible_reason_message = None;
                    snap.forbidden_reason = None;
                    account.quota = Some(snap.clone());
                    let _ = store.upsert_account(&account);
                    let _ = store.save_quota_snapshot(&account.id, &snap);
                } else if elig.ban_probe_status.is_some() {
                    account.quota = Some(snap.clone());
                    let _ = store.upsert_account(&account);
                    let _ = store.save_quota_snapshot(&account.id, &snap);
                }
            }
        }
    }

    // 首次接管留存原机基线
    ensure_baseline_backup(store)?;

    // 桌面端/IDE 切号前先 Fail-Closed 关闭 Antigravity.exe + language_server*.exe
    if matches!(opts.target, SwitchTarget::Classic | SwitchTarget::Ide) {
        if let Err(e) = close_desktop_processes(opts.target, 15) {
            let _ = store.record_switch_event(
                &account.id,
                &account.email,
                opts.target.as_str(),
                proxy_id_opt.as_deref(),
                logged_port,
                false,
                &format!("关闭旧桌面进程失败: {e}"),
            );
            return Err(e);
        }
    }

    // 原子更新 IDE 动态路由端口指向：
    // - 开启代理出口：确保 :18921 绑定至当前账号出口节点并瞬断旧连接；
    // - 关闭代理出口：清空账号节点绑定；若配置了前置代理（如 Clash 127.0.0.1:7890），保持 :18921 走现存前置/直连分流设置；若前置为空则无代理直连启动。
    let mut ide_router_port = None;
    if let Some(ref proxy) = bound_proxy {
        if matches!(opts.target, SwitchTarget::Classic | SwitchTarget::Ide) {
            let router_port = if bridge.has_local_ide_router(settings.ide_router_port).await {
                bridge
                    .set_ide_route(&account.id, &account.email, proxy.clone())
                    .await?;
                settings.ide_router_port
            } else if crate::bridge::check_local_port_open(
                "127.0.0.1",
                settings.ide_router_port,
                120,
            )
            .await
            .is_some()
            {
                // :18921 正由外部托盘守护托管：必须同步通知守护切换并核对返回邮箱，失败则 Fail-Closed 中止防串号
                let body = serde_json::json!({ "account_id": account.id }).to_string();
                let ctrl_port = settings.control_port;
                let (status, resp_body) = tokio::task::spawn_blocking(move || {
                    crate::cli::daemon_http_request(ctrl_port, "POST", "/api/ide/route", Some(&body), 8)
                })
                .await
                .context("同步外部守护 IDE 路由任务异常")??;
                let parsed: serde_json::Value =
                    serde_json::from_str(&resp_body).unwrap_or_else(|_| serde_json::json!({}));
                let matched = status == 200
                    && parsed["ok"].as_bool() == Some(true)
                    && parsed["account_email"]
                        .as_str()
                        .is_some_and(|em| em.eq_ignore_ascii_case(&account.email));
                if !matched {
                    let err_msg = parsed["error"]
                        .as_str()
                        .unwrap_or("外部守护未能确认更新 IDE 动态路由");
                    bail!(
                        "Fail-Closed 阻断切号：外部守护托管的 127.0.0.1:{} 路由同步失败 (HTTP {status}: {err_msg})，已阻止新号走旧号出口",
                        settings.ide_router_port
                    );
                }
                settings.ide_router_port
            } else {
                let actual = bridge
                    .ensure_ide_router_running(settings.ide_router_port)
                    .await?;
                bridge
                    .set_ide_route(&account.id, &account.email, proxy.clone())
                    .await?;
                actual
            };
            ide_router_port = Some(router_port);
        } else if list_running_desktop_pids(SwitchTarget::Classic).is_empty()
            && bridge.has_local_ide_router(settings.ide_router_port).await
        {
            let _ = bridge
                .set_ide_route(&account.id, &account.email, proxy.clone())
                .await;
        }
    } else {
        bridge
            .set_ide_split_policy(IdeSplitPolicy::from_settings(&settings))
            .await;
        bridge.clear_ide_route().await;
        if matches!(opts.target, SwitchTarget::Classic | SwitchTarget::Ide)
            && !settings.default_local_hop.trim().is_empty()
        {
            let router_port = if bridge.has_local_ide_router(settings.ide_router_port).await
                || crate::bridge::check_local_port_open(
                    "127.0.0.1",
                    settings.ide_router_port,
                    120,
                )
                .await
                .is_some()
            {
                settings.ide_router_port
            } else {
                bridge
                    .ensure_ide_router_running(settings.ide_router_port)
                    .await?
            };
            ide_router_port = Some(router_port);
        }
    }

    // 跨进程互斥保护 Keyring 与 cli installation_id 写入，防止与并发 MCP 握手互相覆盖
    let cross_keyring_lock = tokio::task::spawn_blocking(|| {
        crate::core::keyring_win::CrossProcessKeyringLock::acquire(25_000)
    })
    .await
    .context("等待跨进程 Keyring 锁任务异常")??;
    crate::core::keyring_win::recover_stale_keyring_lease_if_any(
        store.data_dir(),
        cross_keyring_lock.was_abandoned(),
    );

    // 写入 Windows Credential Manager 并回读断言
    if let Err(e) = write_and_verify_system_keyring(&account) {
        drop(cross_keyring_lock);
        let _ = store.record_switch_event(
            &account.id,
            &account.email,
            opts.target.as_str(),
            proxy_id_opt.as_deref(),
            logged_port,
            false,
            &format!("写入系统凭据失败: {e}"),
        );
        return Err(e);
    }

    let is_gcp_tos = is_gcp_enterprise_client(account.token.oauth_client_key.as_deref());

    // 按目标端隔离写文件凭据、清理 credential-user-scope、轻隔离清理 Electron 跨号追踪态、同步 app_storage.json、vscdb 与全套设备指纹
    let (vscdb_updated, scope_cleared, app_storage_synced, cleaned_tracking_items) = match opts.target {
        SwitchTarget::Agy => {
            if settings.sync_agy_file_fallback {
                sync_file_credentials(&account, false, true)?;
            }
            write_agy_installation_id(&account.device_profile.agy_installation_id)?;
            // 静默切号时，若桌面端当前未运行，顺手同步桌面端状态并轻清理跨号追踪态，避免后续直接打开桌面端串号
            if !opts.launch_after_switch
                && list_running_desktop_pids(SwitchTarget::Classic).is_empty()
            {
                let _ = sync_file_credentials(&account, true, false);
                let cleared = clear_credential_user_scope(SwitchTarget::Classic).unwrap_or(false);
                let cleaned = clean_electron_tracking_state(SwitchTarget::Classic);
                let app_synced = sync_app_storage_onboarding(
                    SwitchTarget::Classic,
                    &account.email,
                    is_gcp_tos,
                )
                .unwrap_or(false);
                let _ = write_desktop_device_profile(SwitchTarget::Classic, &account.device_profile);
                let vscdb = inject_vscdb_for_target(SwitchTarget::Classic, &account).unwrap_or(false);
                (vscdb, cleared, app_synced, cleaned)
            } else {
                (false, false, false, 0)
            }
        }
        SwitchTarget::Classic | SwitchTarget::Ide => {
            sync_file_credentials(&account, true, false)?;
            write_agy_installation_id(&account.device_profile.agy_installation_id)?;
            let cleared = clear_credential_user_scope(opts.target)?;
            let cleaned = clean_electron_tracking_state(opts.target);
            let app_synced =
                sync_app_storage_onboarding(opts.target, &account.email, is_gcp_tos)?;
            write_desktop_device_profile(opts.target, &account.device_profile)?;
            let vscdb = inject_vscdb_for_target(opts.target, &account)?;
            (vscdb, cleared, app_synced, cleaned)
        }
    };
    drop(cross_keyring_lock);

    // 局部更新最后使用时间（避免整行覆盖并发刷新的配额/备注/别名）
    let now_ts = chrono::Utc::now().timestamp();
    account.last_used_at = Some(now_ts);
    store.touch_account_last_used(&account.id, now_ts)?;

    let mut launched = false;
    if opts.launch_after_switch {
        match opts.target {
            SwitchTarget::Agy => {
                let agy_proxy_url = http_target.env_proxy_url();
                launch_agy_terminal_window_with_proxy(
                    &account.email,
                    agy_proxy_url.as_deref(),
                    opts.agy_continue,
                    &settings,
                )?;
                launched = true;
            }
            SwitchTarget::Classic | SwitchTarget::Ide => {
                let launch_port = if bound_proxy.is_some() {
                    Some(ide_router_port.unwrap_or(settings.ide_router_port))
                } else {
                    ide_router_port
                };
                launch_desktop_with_optional_proxy_args(opts.target, launch_port, &settings, &[])?;
                launched = true;
            }
        }
    }

    let msg = if let Some(rp) = ide_router_port {
        let route_desc = if local_port > 0 {
            format!("动态路由 127.0.0.1:{rp} -> :{local_port}")
        } else {
            format!("分流路由 127.0.0.1:{rp} -> {proxy_name}")
        };
        format!(
            "切换至 {} ({} · {route_desc}){}{}{}",
            opts.target.as_str(),
            proxy_name,
            if scope_cleared { " · 已清 scope" } else { "" },
            if cleaned_tracking_items > 0 {
                format!(" · 已清追踪态 {cleaned_tracking_items} 项")
            } else {
                String::new()
            },
            if launched { " · 已独立路由重启" } else { "" }
        )
    } else if local_port > 0 {
        format!(
            "切换至 {} ({})，本地桥接 127.0.0.1:{}{}",
            opts.target.as_str(),
            proxy_name,
            local_port,
            if launched { "，已带代理启动" } else { "" }
        )
    } else {
        format!(
            "切换至 {}（代理出口已关闭 · {}）{}",
            opts.target.as_str(),
            proxy_name,
            if launched { "，已启动" } else { "" }
        )
    };
    let _ = store.record_switch_event(
        &account.id,
        &account.email,
        opts.target.as_str(),
        proxy_id_opt.as_deref(),
        ide_router_port.or(logged_port),
        true,
        &msg,
    );

    Ok(SwitchOutcome {
        account_id: account.id,
        email: account.email,
        target: opts.target,
        proxy_name,
        local_port,
        ide_router_port,
        token_refreshed,
        vscdb_updated,
        scope_cleared,
        app_storage_synced,
        launched,
        warning,
    })
}

/// 运行中热重载对齐 `:18921` 时的护栏结果。
#[derive(Clone, Debug)]
pub enum HotReloadIdeRouteOutcome {
    /// 已正常同步至目标活跃账号与出口（IDE 未运行，或账号/出口未发生跳变）。
    Synced(Option<(AccountRecord, ProxyNode, u16)>),
    /// 检测到 Antigravity IDE 正在运行，且此次变更会导致运行中 IDE 切换账号或跳变出口 IP，已延迟生效并保持原出口不断流。
    DeferredWhileIdeRunning {
        current_email: String,
        current_proxy: String,
        pending_email: String,
        pending_proxy: String,
    },
}

/// 带运行中 IDE 防跳 IP 护栏的 `:18921` 对齐函数（供 `/api/reload` 与 `BindAccountProxy` 等热更新入口调用）。
///
/// 策略：
/// - 若 Antigravity 桌面端当前未运行，直接执行完整对齐；
/// - 若 Antigravity 正在运行且 `:18921` 已有活跃路由：
///   - 若原出口节点已被删除/禁用/标记送中，仍立即 Fail-Closed 清空路由；
///   - 若只是切换到了其他账号或为当前号换绑了不同代理节点，则拒绝静默热切（避免运行中会话瞬间跳 IP），
///     留待用户执行受控冷切（切 IDE / 托管重启）后生效。
pub async fn sync_ide_route_guarded_for_hot_reload(
    store: &Store,
    bridge: &BridgeManager,
) -> Result<HotReloadIdeRouteOutcome> {
    let settings = store.load_settings()?;
    if !settings.proxy_egress_enabled {
        bridge
            .set_ide_split_policy(IdeSplitPolicy::from_settings(&settings))
            .await;
        bridge.clear_ide_route().await;
        if !settings.default_local_hop.trim().is_empty() {
            let _ = bridge
                .ensure_ide_router_running(settings.ide_router_port)
                .await?;
        }
        return Ok(HotReloadIdeRouteOutcome::Synced(None));
    }
    let router_port = bridge
        .ensure_ide_router_running(settings.ide_router_port)
        .await?;
    let ide_running = !list_running_desktop_pids(SwitchTarget::Classic).is_empty();
    if !ide_running {
        return Ok(HotReloadIdeRouteOutcome::Synced(
            sync_ide_route_to_active_account(store, bridge).await?,
        ));
    }

    let snap = bridge.ide_router_snapshot(router_port).await;
    let (Some(cur_acc_id), Some(cur_proxy_id)) = (snap.account_id.clone(), snap.proxy_id.clone())
    else {
        return Ok(HotReloadIdeRouteOutcome::Synced(
            sync_ide_route_to_active_account(store, bridge).await?,
        ));
    };

    // 若当前运行中 IDE 使用的出口节点本身已不可用（禁用 / 送中 / 删除），立即 Fail-Closed 熔断，绝不继续放行。
    let cur_proxy_ok = store
        .get_proxy(&cur_proxy_id)
        .ok()
        .flatten()
        .is_some_and(|p| p.enabled && p.hk_redirected != Some(true));
    if !cur_proxy_ok {
        bridge.clear_ide_route().await;
        return Ok(HotReloadIdeRouteOutcome::Synced(None));
    }

    // 检查即将对齐的目标账号与出口是否会导致运行中 IDE 串号或瞬跳 IP
    let (active_email, _) = detect_active_system_state_with_store(Some(store), &settings);
    let target_pair = match active_email {
        Some(ref em) => match store.find_account_by_email(em)? {
            Some(acc) if !acc.disabled => match resolve_bound_proxy(store, &acc) {
                Ok(proxy) => Some((acc, proxy)),
                Err(_) => None,
            },
            _ => None,
        },
        None => None,
    };

    match target_pair {
        Some((acc, proxy)) if acc.id == cur_acc_id && proxy.id == cur_proxy_id => {
            // 同号同出口节点（仅元数据更新或无变化），安全同步
            Ok(HotReloadIdeRouteOutcome::Synced(
                sync_ide_route_to_active_account(store, bridge).await?,
            ))
        }
        Some((acc, proxy)) => Ok(HotReloadIdeRouteOutcome::DeferredWhileIdeRunning {
            current_email: snap.account_email.unwrap_or(cur_acc_id),
            current_proxy: snap.proxy_name.unwrap_or(cur_proxy_id),
            pending_email: acc.email,
            pending_proxy: proxy.name,
        }),
        None => {
            // 目标账号被停用/解绑/删除且与当前运行中 IDE 属于同一账号时，必须 Fail-Closed 清空
            let cur_acc_still_valid = store
                .get_account(&cur_acc_id)
                .ok()
                .flatten()
                .is_some_and(|a| !a.disabled && a.bound_proxy_id.is_some());
            if !cur_acc_still_valid {
                bridge.clear_ide_route().await;
                return Ok(HotReloadIdeRouteOutcome::Synced(None));
            }
            Ok(HotReloadIdeRouteOutcome::DeferredWhileIdeRunning {
                current_email: snap.account_email.unwrap_or(cur_acc_id),
                current_proxy: snap.proxy_name.unwrap_or(cur_proxy_id),
                pending_email: active_email.unwrap_or_else(|| "未登录".into()),
                pending_proxy: "未绑定".into(),
            })
        }
    }
}

/// 根据当前 Windows Keyring 中的激活账号自动对齐 `18921` IDE 动态路由口（启动守护与直启 IDE 时调用）。
pub async fn sync_ide_route_to_active_account(
    store: &Store,
    bridge: &BridgeManager,
) -> Result<Option<(AccountRecord, ProxyNode, u16)>> {
    let settings = store.load_settings()?;
    if !settings.proxy_egress_enabled {
        bridge
            .set_ide_split_policy(IdeSplitPolicy::from_settings(&settings))
            .await;
        bridge.clear_ide_route().await;
        if !settings.default_local_hop.trim().is_empty() {
            let _ = bridge
                .ensure_ide_router_running(settings.ide_router_port)
                .await?;
        }
        return Ok(None);
    }
    let router_port = bridge
        .ensure_ide_router_running(settings.ide_router_port)
        .await?;
    let (active_email, _) = detect_active_system_state_with_store(Some(store), &settings);
    let Some(email) = active_email else {
        bridge.clear_ide_route().await;
        return Ok(None);
    };
    let Some(acc) = store.find_account_by_email(&email)? else {
        bridge.clear_ide_route().await;
        return Ok(None);
    };
    if acc.disabled {
        bridge.clear_ide_route().await;
        return Ok(None);
    }
    match resolve_bound_proxy(store, &acc) {
        Ok(proxy) => {
            bridge
                .set_ide_route(&acc.id, &acc.email, proxy.clone())
                .await?;
            Ok(Some((acc, proxy, router_port)))
        }
        Err(_) => {
            bridge.clear_ide_route().await;
            Ok(None)
        }
    }
}

/// 根据全局 `proxy_egress_enabled` 解析账号应使用的出站 HTTP 目标与可选绑定节点。
pub async fn resolve_account_http_target(
    store: &Store,
    bridge: &BridgeManager,
    settings: &AppSettings,
    account: &AccountRecord,
) -> Result<(ProxyTarget, Option<ProxyNode>)> {
    if !settings.proxy_egress_enabled {
        return Ok((ProxyTarget::from_hop_setting(&settings.default_local_hop), None));
    }
    let proxy = resolve_bound_proxy(store, account)?;
    let port = if crate::bridge::check_local_port_open("127.0.0.1", proxy.effective_port(), 150)
        .await
        .is_some()
    {
        proxy.effective_port()
    } else {
        bridge.ensure_node_running(&proxy).await?
    };
    Ok((ProxyTarget::LocalPort(port), Some(proxy)))
}

pub fn resolve_bound_proxy(store: &Store, account: &AccountRecord) -> Result<ProxyNode> {
    let proxy_id = account
        .bound_proxy_id
        .as_deref()
        .ok_or_else(|| anyhow!("账号 {} 尚未绑定专属出口代理，禁止在无隔离出口状态下操作", account.email))?;
    let proxy = store
        .get_proxy(proxy_id)?
        .ok_or_else(|| anyhow!("账号 {} 绑定的出口代理 ({proxy_id}) 不存在", account.email))?;
    if !proxy.enabled {
        bail!("账号 {} 绑定的出口代理 {} 已被禁用", account.email, proxy.name);
    }
    if proxy.hk_redirected == Some(true) {
        bail!(
            "出口代理 {} 已被标记为 Google 送中节点，已拦截操作以保护账号安全",
            proxy.name
        );
    }
    Ok(proxy)
}

/// 辅助函数：按序号（1-based）、完整邮箱或邮箱前缀解析目标账号。
pub fn resolve_account_query(store: &Store, query: &str) -> Result<AccountRecord> {
    let q = query.trim();
    if q.is_empty() {
        bail!("请指定账号邮箱、前缀或序号");
    }
    let accounts = store.list_accounts()?;
    if accounts.is_empty() {
        bail!("当前账号库为空，请先通过 OAuth 授权或导入添加账号");
    }
    let lower = q.to_ascii_lowercase();
    // 1. 优先精确匹配用户设置的终端短别名（如 a / 1 / work），避免别名 "1" 被 1-based 序号抢占
    if let Some(by_alias) = accounts
        .iter()
        .find(|a| !a.cli_alias.is_empty() && a.cli_alias.eq_ignore_ascii_case(&lower))
    {
        return Ok(by_alias.clone());
    }
    // 2. 精确匹配完整邮箱或内部 ID
    if let Some(exact) = accounts
        .iter()
        .find(|a| a.email.to_ascii_lowercase() == lower || a.id == q)
    {
        return Ok(exact.clone());
    }
    // 3. 按 1-based 列表序号匹配
    if let Ok(idx) = q.parse::<usize>() {
        if idx >= 1 && idx <= accounts.len() {
            return Ok(accounts[idx - 1].clone());
        }
        bail!("序号 {idx} 超出范围 (1..={})", accounts.len());
    }
    let matches: Vec<&AccountRecord> = accounts
        .iter()
        .filter(|a| a.email.to_ascii_lowercase().starts_with(&lower))
        .collect();
    match matches.len() {
        1 => Ok(matches[0].clone()),
        0 => bail!("未找到匹配账号: {q}"),
        _ => bail!(
            "前缀 '{q}' 命中多个账号：{}",
            matches
                .iter()
                .map(|a| a.email.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// 读取当前系统生效的 `agy` / Antigravity 账号邮箱与 `installation_id`：
/// 1. 优先读 Keyring `id_token_email`；
/// 2. 次选解码 Keyring `id_token` (JWT payload 中的 `email`)；
/// 3. 再次用 Keyring `refresh_token` 在本地账号库中精确匹配反查；
/// 4. 最后回退 `%APPDATA%\Antigravity\app_storage.json` 中的 `lastLoginUsername`。
pub fn detect_active_system_state(settings: &AppSettings) -> (Option<String>, Option<String>) {
    let store = Store::open_default().ok();
    detect_active_system_state_with_store(store.as_ref(), settings)
}

pub fn detect_active_system_state_with_store(
    store: Option<&Store>,
    _settings: &AppSettings,
) -> (Option<String>, Option<String>) {
    let payload = crate::core::keyring_win::read_system_keyring().ok().flatten();
    let mut keyring_email = payload.as_ref().and_then(|p| p.resolve_email());

    if keyring_email.is_none() {
        if let (Some(p), Some(st)) = (payload.as_ref(), store) {
            let rt = p.token.refresh_token.trim();
            if !rt.is_empty() {
                if let Ok(accounts) = st.list_accounts() {
                    if let Some(matched) = accounts
                        .into_iter()
                        .find(|a| a.token.refresh_token.trim() == rt)
                    {
                        keyring_email = Some(matched.email);
                    }
                }
            }
        }
    }

    let agy_inst = crate::core::fingerprint::read_current_agy_installation_id();
    (keyring_email, agy_inst)
}
