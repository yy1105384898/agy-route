//! 纯 Rust 长驻 CDP Binding 宿主 (`PowertoolsHost`)：
//! 彻底取代外部 Node.js 进程，将原版 MIT 16 个完整纯浏览器前端模块编译内嵌进单 EXE，
//! 通过本地回环 `DevToolsActivePort` 长连接与 `Runtime.addBinding` 实现 100% 原汁原味 Antigravity 前端体验。

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Result, anyhow};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Value, json};
use tokio::sync::{Mutex, watch};

use crate::bridge::BridgeManager;
use crate::core::autoswitch::{
    AutoSwitchCandidate, cdp_evaluate_once, rank_auto_switch_candidates_with_egress,
};
use crate::core::cdp_client::CdpClient;
use crate::core::fingerprint::desktop_user_data_dir;
use crate::core::ide_scope_bridge::{export_closed_bundle_scope, install_closed_bundle_hooks};
use crate::core::models::{
    AccountRecord, AppSettings, ProxyNode, QuotaBucket, QuotaGroup, QuotaSnapshot, SwitchTarget,
};
use crate::core::powertools_bundle::{
    HOST_BINDING_NAME, PASTE_BINDING_NAME, PLUGIN_VERSION, build_native_source,
    declared_native_names, default_fx_rates_json, default_powertools_settings, load_custom_css,
    load_powertools_settings, native_bundle_hash, powertools_data_dir, save_custom_css,
    save_powertools_settings_patch,
};
use crate::core::process::{ide_shortcut_path, is_ide_shortcut_installed};
use crate::core::session_telemetry::{
    DashboardAttributionContext, build_powertools_dashboard_with_context,
    build_powertools_session_state, default_pricing_rates_json, search_local_sessions,
};
use crate::core::storage::Store;
use crate::core::switcher::{SwitchOptions, SwitchOutcome, detect_active_system_state, perform_account_switch};

/// 宿主与 `daemon` 交互的回调接口（切号、刷配额、唤醒主窗口、广播状态）。
#[derive(Clone)]
pub struct HostCallbacks {
    pub store: Store,
    pub bridge: BridgeManager,
    pub switch_lock: Arc<Mutex<()>>,
    pub last_auto_switch_at: Arc<Mutex<i64>>,
    pub on_show_window: Arc<dyn Fn() + Send + Sync>,
    pub on_state_changed: Arc<dyn Fn() + Send + Sync>,
    pub on_toast: Arc<dyn Fn(bool, String) + Send + Sync>,
    pub on_switch_done: Arc<dyn Fn(Result<SwitchOutcome, String>) + Send + Sync>,
}

/// 纯 Rust 长驻 CDP 宿主句柄（用于查询连接态、热刷新开关与退出清理）。
#[derive(Clone)]
pub struct PowertoolsHostHandle {
    connected: Arc<AtomicBool>,
    enabled: Arc<AtomicBool>,
    stop_tx: watch::Sender<bool>,
    active_targets: Arc<Mutex<HashMap<String, CdpClient>>>,
}

impl PowertoolsHostHandle {
    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::SeqCst);
    }

    pub fn stop(&self) {
        let _ = self.stop_tx.send(true);
    }

    /// 将最新配置（自动换号开关、触发阈值、执行模式、分组等）实时推送给所有已注入的 Antigravity 页面。
    pub async fn broadcast_settings(
        &self,
        data_dir: &Path,
        app_settings: &crate::core::models::AppSettings,
    ) {
        let pt_settings = load_powertools_settings(data_dir, app_settings);
        let payload = serde_json::to_string(&pt_settings).unwrap_or_else(|_| "{}".into());
        let expr = format!("globalThis.__agyPowertoolsSyncSettings?.({payload});");
        let clients: Vec<CdpClient> = self.active_targets.lock().await.values().cloned().collect();
        for c in clients {
            c.eval_fire_and_forget(&expr, None).await;
        }
    }
}

#[derive(Clone, Debug)]
struct HubPageTarget {
    id: String,
    url: String,
    origin: String,
    ws_url: String,
}

async fn list_hub_page_targets() -> Result<Vec<HubPageTarget>> {
    let user_dir = desktop_user_data_dir(SwitchTarget::Classic)?;
    let raw = fs::read_to_string(user_dir.join("DevToolsActivePort"))?;
    let port: u16 = raw
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .parse()
        .map_err(|_| anyhow!("DevToolsActivePort 解析失败"))?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(1200))
        .build()?;
    let targets: Vec<Value> = client
        .get(format!("http://127.0.0.1:{port}/json/list"))
        .send()
        .await?
        .json()
        .await?;

    let mut out = Vec::new();
    for t in targets {
        if t.get("type").and_then(|v| v.as_str()) != Some("page") {
            continue;
        }
        let url = t.get("url").and_then(|v| v.as_str()).unwrap_or("");
        let Some(ws_url) = t.get("webSocketDebuggerUrl").and_then(|v| v.as_str()) else {
            continue;
        };
        let is_hub = (url.starts_with("https://127.0.0.1:")
            || url.starts_with("http://127.0.0.1:")
            || url.starts_with("https://localhost:")
            || url.starts_with("http://localhost:"))
            && !url.contains("devtools");
        if !is_hub {
            continue;
        }
        let Ok(parsed) = url::Url::parse(url) else {
            continue;
        };
        let origin = parsed.origin().ascii_serialization();
        let id = t
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or(ws_url)
            .to_string();
        out.push(HubPageTarget {
            id,
            url: url.to_string(),
            origin,
            ws_url: ws_url.to_string(),
        });
    }
    Ok(out)
}

/// 读取并缓存 Antigravity `main.js` 顶层声明名（供 `native-bindings.js` 解析官方 React UI 组件）。
async fn discover_declared_names(
    origin: &str,
    client: &CdpClient,
    data_dir: &Path,
) -> Result<Vec<String>> {
    let pt_dir = powertools_data_dir(data_dir);
    let _ = fs::create_dir_all(&pt_dir);

    // 读取页面 UA 中的 Antigravity 版本号作为缓存键
    let ua_val = client
        .send(
            "Runtime.evaluate",
            json!({ "expression": "navigator.userAgent || ''", "returnByValue": true }),
            Duration::from_secs(3),
        )
        .await
        .ok()
        .and_then(|v| v["result"]["value"].as_str().map(ToOwned::to_owned))
        .unwrap_or_default();

    let ag_ver = ua_val
        .split("Antigravity/")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .unwrap_or("unknown")
        .replace(|c: char| !c.is_ascii_alphanumeric() && c != '.', "_");

    let cache_path = pt_dir.join(format!("declared-names-v2-{ag_ver}.json"));
    if let Ok(raw) = fs::read_to_string(&cache_path) {
        if let Ok(names) = serde_json::from_str::<Vec<String>>(&raw) {
            if names.len() > 200 {
                return Ok(names);
            }
        }
    }

    // 优先通过 Rust 本地回环直拉 `{origin}/main.js`（忽略本地自签证书）
    let mut main_js_src: Option<String> = None;
    if let Ok(http) = reqwest::Client::builder()
        .no_proxy()
        .danger_accept_invalid_certs(true)
        .timeout(Duration::from_secs(5))
        .build()
    {
        if let Ok(resp) = http.get(format!("{origin}/main.js")).send().await {
            if resp.status().is_success() {
                if let Ok(text) = resp.text().await {
                    if text.len() > 10_000 {
                        main_js_src = Some(text);
                    }
                }
            }
        }
    }

    // 回退：经页面上下文 fetch('/main.js')
    if main_js_src.is_none() {
        let fetched = client
            .send(
                "Runtime.evaluate",
                json!({
                    "expression": "fetch('/main.js').then(r => r.ok ? r.text() : '')",
                    "awaitPromise": true,
                    "returnByValue": true,
                }),
                Duration::from_secs(8),
            )
            .await?;
        if let Some(txt) = fetched["result"]["value"].as_str() {
            if txt.len() > 10_000 {
                main_js_src = Some(txt.to_string());
            }
        }
    }

    let source = main_js_src.ok_or_else(|| anyhow!("无法读取 Antigravity /main.js 原生组件声明"))?;
    let names = tokio::task::spawn_blocking(move || declared_native_names(&source))
        .await
        .map_err(|e| anyhow!("解析 declaredNames 失败: {e}"))?;
    if names.len() < 100 {
        anyhow::bail!("解析出的 Antigravity 声明数量异常 ({})", names.len());
    }
    if let Ok(serialized) = serde_json::to_string(&names) {
        let _ = fs::write(&cache_path, serialized);
    }
    Ok(names)
}

/// 启动纯 Rust 长驻 Powertools CDP 宿主（随 `agy-route` 后台生命周期运行，多窗口热感知、自动重连）。
pub fn spawn_powertools_host(callbacks: HostCallbacks) -> PowertoolsHostHandle {
    let initial_enabled = callbacks
        .store
        .load_settings()
        .map(|s| s.ide_enhance_enabled)
        .unwrap_or(true);
    let connected = Arc::new(AtomicBool::new(false));
    let enabled = Arc::new(AtomicBool::new(initial_enabled));
    let css_revision = Arc::new(AtomicU64::new(1));
    let state_rev = Arc::new(AtomicU64::new(1));
    let (stop_tx, mut stop_rx) = watch::channel(false);

    let active_targets: Arc<Mutex<HashMap<String, CdpClient>>> =
        Arc::new(Mutex::new(HashMap::new()));

    let handle = PowertoolsHostHandle {
        connected: connected.clone(),
        enabled: enabled.clone(),
        stop_tx,
        active_targets: active_targets.clone(),
    };

    tokio::spawn(async move {
        let mut was_enabled = enabled.load(Ordering::SeqCst);
        let mut interval = tokio::time::interval(Duration::from_secs(3));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // 按 target.id 维护失败退避 (failures, next_retry_at)，避免注入失败时每 3s 重连风暴
        let mut backoff: HashMap<String, (u32, std::time::Instant)> = HashMap::new();

        loop {
            tokio::select! {
                res = stop_rx.changed() => {
                    if res.is_err() || *stop_rx.borrow() {
                        break;
                    }
                }
                _ = interval.tick() => {
                    let cur_enabled = enabled.load(Ordering::SeqCst);
                    if !cur_enabled {
                        if was_enabled || !active_targets.lock().await.is_empty() {
                            let drained: Vec<CdpClient> = active_targets
                                .lock()
                                .await
                                .drain()
                                .map(|(_, c)| c)
                                .collect();
                            for c in drained {
                                c.eval_fire_and_forget(
                                    "(() => { try { globalThis.__agyPowertools?.dispose?.(); } catch {} try { globalThis.__agyLocalization?.dispose?.(); } catch {} })()",
                                    None,
                                )
                                .await;
                                c.close();
                            }
                            let _ = dispose_page_overlay_surfaces().await;
                        }
                        connected.store(false, Ordering::SeqCst);
                        was_enabled = false;
                        continue;
                    }
                    was_enabled = true;

                    // 清理已断开的连接
                    {
                        let mut map = active_targets.lock().await;
                        map.retain(|_, c| !c.is_closed());
                    }

                    let targets = match list_hub_page_targets().await {
                        Ok(list) => list,
                        Err(_) => {
                            connected.store(false, Ordering::SeqCst);
                            continue;
                        }
                    };

                    let live_ids: HashSet<String> = targets.iter().map(|t| t.id.clone()).collect();
                    {
                        let mut map = active_targets.lock().await;
                        let stale_keys: Vec<String> = map
                            .keys()
                            .filter(|k| !live_ids.contains(*k))
                            .cloned()
                            .collect();
                        for k in stale_keys {
                            if let Some(c) = map.remove(&k) {
                                c.close();
                            }
                        }
                    }

                    backoff.retain(|id, _| live_ids.contains(id));

                    for target in targets {
                        if active_targets.lock().await.contains_key(&target.id) {
                            backoff.remove(&target.id);
                            continue;
                        }
                        let now_inst = std::time::Instant::now();
                        if let Some((_, next_try)) = backoff.get(&target.id) {
                            if now_inst < *next_try {
                                continue;
                            }
                        }
                        match attach_target_session(
                            target.clone(),
                            callbacks.clone(),
                            css_revision.clone(),
                            state_rev.clone(),
                            active_targets.clone(),
                            connected.clone(),
                        )
                        .await
                        {
                            Ok(client) => {
                                backoff.remove(&target.id);
                                active_targets.lock().await.insert(target.id.clone(), client);
                                connected.store(true, Ordering::SeqCst);
                                tracing::info!(
                                    url = %target.url,
                                    bundle = native_bundle_hash(),
                                    "attached pure-Rust Powertools CDP host"
                                );
                            }
                            Err(err) => {
                                let fails = backoff
                                    .get(&target.id)
                                    .map(|(n, _)| n.saturating_add(1))
                                    .unwrap_or(1);
                                let delay_secs = match fails {
                                    1 => 6,
                                    2 => 15,
                                    3 => 30,
                                    _ => 60,
                                };
                                backoff.insert(
                                    target.id.clone(),
                                    (fails, std::time::Instant::now() + Duration::from_secs(delay_secs)),
                                );
                                tracing::debug!(
                                    error = %err,
                                    url = %target.url,
                                    retry_in_secs = delay_secs,
                                    "failed to attach pure-Rust Powertools CDP host"
                                );
                            }
                        }
                    }

                    let has_any = !active_targets.lock().await.is_empty();
                    connected.store(has_any, Ordering::SeqCst);
                }
            }
        }

        // 退出时温和断开（卸载脚本避免孤儿绑定）
        let drained: Vec<CdpClient> = active_targets
            .lock()
            .await
            .drain()
            .map(|(_, c)| c)
            .collect();
        for c in drained {
            c.eval_fire_and_forget(
                "(() => { try { globalThis.__agyPowertools?.dispose?.(); } catch {} })()",
                None,
            )
            .await;
            c.close();
        }
        connected.store(false, Ordering::SeqCst);
    });

    handle
}

async fn attach_target_session(
    target: HubPageTarget,
    callbacks: HostCallbacks,
    css_revision: Arc<AtomicU64>,
    state_rev: Arc<AtomicU64>,
    active_targets: Arc<Mutex<HashMap<String, CdpClient>>>,
    connected: Arc<AtomicBool>,
) -> Result<CdpClient> {
    let (client, evt_rx) = CdpClient::connect(&target.ws_url, Duration::from_secs(4)).await?;
    match attach_target_session_inner(
        &client,
        evt_rx,
        target,
        callbacks,
        css_revision,
        state_rev,
        active_targets,
        connected,
    )
    .await
    {
        Ok(()) => Ok(client),
        Err(e) => {
            // 任意注入步骤失败必须显式关闭 WebSocket，防止连接与后台读写协程泄漏
            client.close();
            Err(e)
        }
    }
}

/// 从 CDP `Runtime.evaluate` 返回结果中提取未捕获 JS 异常描述（`exceptionDetails`）。
fn extract_cdp_exception(eval_res: &Value) -> Option<String> {
    let details = eval_res.get("exceptionDetails").filter(|v| !v.is_null())?;
    let raw = details
        .get("exception")
        .and_then(|e| {
            e.get("description")
                .and_then(|v| v.as_str())
                .or_else(|| e.get("value").and_then(|v| v.as_str()))
        })
        .or_else(|| details.get("text").and_then(|v| v.as_str()))
        .unwrap_or("Uncaught JS exception");
    let first_line = raw.lines().next().unwrap_or(raw).trim();
    let msg = if first_line.is_empty() {
        "Uncaught JS exception"
    } else {
        first_line
    };
    let mut clipped = String::new();
    for ch in msg.chars().take(240) {
        clipped.push(ch);
    }
    Some(clipped)
}

/// 校验注入后探活表达式结果：捕获 CDP 异常或 `boot()` 写入的 `globalThis.__agyCompatibilityError`。
/// 返回 `Ok(true)` 表示仍在等待页面挂载（`__agyNativeBootPending`），`Ok(false)` 表示已完成初始化且无兼容报错。
fn check_injection_probe_state(probe_res: &Value) -> Result<bool> {
    if let Some(exc) = extract_cdp_exception(probe_res) {
        anyhow::bail!("Antigravity 前端注入状态探活异常: {exc}");
    }
    let val = &probe_res["result"]["value"];
    let compat_err = val
        .get("compatError")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    if !compat_err.is_empty() {
        anyhow::bail!("Antigravity 前端注入兼容报错: {compat_err}");
    }
    let pending = val
        .get("pending")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    Ok(pending)
}

async fn attach_target_session_inner(
    client: &CdpClient,
    mut evt_rx: tokio::sync::mpsc::UnboundedReceiver<crate::core::cdp_client::CdpEvent>,
    target: HubPageTarget,
    callbacks: HostCallbacks,
    css_revision: Arc<AtomicU64>,
    state_rev: Arc<AtomicU64>,
    active_targets: Arc<Mutex<HashMap<String, CdpClient>>>,
    connected: Arc<AtomicBool>,
) -> Result<()> {
    let _ = client
        .send("Runtime.enable", json!({}), Duration::from_secs(3))
        .await;
    let _ = client
        .send("Page.enable", json!({}), Duration::from_secs(3))
        .await;
    client
        .send(
            "Runtime.addBinding",
            json!({ "name": HOST_BINDING_NAME }),
            Duration::from_secs(3),
        )
        .await?;
    client
        .send(
            "Runtime.addBinding",
            json!({ "name": PASTE_BINDING_NAME }),
            Duration::from_secs(3),
        )
        .await?;

    let declared_names = Arc::new(
        discover_declared_names(&target.origin, client, callbacks.store.data_dir()).await?,
    );

    let app_settings = callbacks.store.load_settings().unwrap_or_default();
    let pt_settings = load_powertools_settings(callbacks.store.data_dir(), &app_settings);
    let custom_css = load_custom_css(callbacks.store.data_dir());
    let rev = css_revision.load(Ordering::SeqCst);
    let source = build_native_source(&target.origin, &declared_names, &pt_settings, &custom_css, rev);

    let eval_res = client
        .send(
            "Runtime.evaluate",
            json!({ "expression": source, "returnByValue": false }),
            Duration::from_secs(8),
        )
        .await?;
    if let Some(exc) = extract_cdp_exception(&eval_res) {
        anyhow::bail!("Antigravity 前端注入脚本执行异常: {exc}");
    }

    // 检查 boot() 同步/异步阶段是否写入 __agyCompatibilityError（如新版本 DOM/组件签名缺失）
    for attempt in 0..4 {
        let probe_res = client
            .send(
                "Runtime.evaluate",
                json!({
                    "expression": "({ pending: Boolean(globalThis.__agyNativeBootPending), compatError: String(globalThis.__agyCompatibilityError || '') })",
                    "returnByValue": true
                }),
                Duration::from_secs(3),
            )
            .await?;
        let still_pending = check_injection_probe_state(&probe_res)?;
        if !still_pending || attempt == 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    // 确认当前页面注入无异常后再注册 NewDocument 脚本，防止不兼容版本在重载时持续抛错
    let _ = client
        .send(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({ "source": source }),
            Duration::from_secs(5),
        )
        .await;

    // 先启动该窗口专属的 CDP 事件监听循环，确保注入脚本首帧发起的 `native.bridgeScope` / `native.installScopeHooks` 可立即得到响应
    let client_for_loop = client.clone();
    let target_id = target.id.clone();
    let declared_for_loop = declared_names.clone();
    let scope_bridge_lock = Arc::new(Mutex::new(()));
    tokio::spawn(async move {
        while let Some(evt) = evt_rx.recv().await {
            if evt.method != "Runtime.bindingCalled" {
                continue;
            }
            let binding_name = evt
                .params
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if binding_name != HOST_BINDING_NAME && binding_name != PASTE_BINDING_NAME {
                continue;
            }
            let context_id = evt
                .params
                .get("executionContextId")
                .and_then(|v| v.as_i64());
            let payload_str = evt
                .params
                .get("payload")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let Ok(req) = serde_json::from_str::<Value>(payload_str) else {
                continue;
            };
            let Some(req_id) = req.get("id").and_then(|v| v.as_i64()) else {
                continue;
            };

            let c_reply = client_for_loop.clone();
            let cb = callbacks.clone();
            let css_rev = css_revision.clone();
            let s_rev = state_rev.clone();
            let all_clients = active_targets.clone();
            let declared_names_rpc = declared_for_loop.clone();
            let bridge_lock = scope_bridge_lock.clone();
            tokio::spawn(async move {
                let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");
                let reply = if method == "native.bridgeScope" {
                    let _guard = bridge_lock.lock().await;
                    let res = export_closed_bundle_scope(&c_reply, context_id, &declared_names_rpc)
                        .await;
                    tracing::debug!(result = %res, "handled native.bridgeScope");
                    res
                } else if method == "native.installScopeHooks" {
                    let _guard = bridge_lock.lock().await;
                    let hook_names: Vec<String> = req
                        .get("names")
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|v| v.as_str().map(ToOwned::to_owned))
                                .collect()
                        })
                        .unwrap_or_default();
                    let res = install_closed_bundle_hooks(&c_reply, &hook_names, context_id).await;
                    tracing::debug!(result = %res, "handled native.installScopeHooks");
                    res
                } else {
                    match handle_rpc_request(&req, &cb, &css_rev, &s_rev, &all_clients).await {
                        Ok(v) => v,
                        Err(err) => json!({ "error": err.to_string() }),
                    }
                };
                let reply_json = serde_json::to_string(&reply).unwrap_or_else(|_| "{}".into());
                let expr = format!(
                    "globalThis.__agyPowertoolsReceive?.({req_id},{reply_json})"
                );
                c_reply.eval_fire_and_forget(&expr, context_id).await;
            });
        }

        let mut map = active_targets.lock().await;
        map.remove(&target_id);
        connected.store(!map.is_empty(), Ordering::SeqCst);
    });

    client
        .send(
            "Runtime.evaluate",
            json!({ "expression": source, "returnByValue": false }),
            Duration::from_secs(8),
        )
        .await?;

    Ok(())
}

/// 将 IDE 前端面板下发的设置补丁双向同步回 `agy-route` 主配置（供 `settings.set` / `reset` / `import` 统一复用）。
fn merge_powertools_patch_into_app_settings(
    current: &AppSettings,
    patch: &Value,
) -> Option<AppSettings> {
    let mut next_app = current.clone();
    let mut app_changed = false;
    if let Some(v) = patch.get("autoSwitchAccount").and_then(|v| v.as_bool()) {
        if next_app.auto_switch_enabled != v {
            next_app.auto_switch_enabled = v;
            app_changed = true;
        }
    }
    if let Some(g) = patch.get("autoSwitchQuotaGroup").and_then(|v| v.as_str()) {
        if matches!(g, "any" | "active" | "gemini" | "claude")
            && next_app.auto_switch_quota_group != g
        {
            next_app.auto_switch_quota_group = g.to_string();
            app_changed = true;
        }
    }
    if let Some(p) = patch.get("autoSwitchTriggerPct").and_then(|v| v.as_i64()) {
        let clamped = (p as i32).clamp(0, 50);
        if next_app.auto_switch_trigger_pct != clamped {
            next_app.auto_switch_trigger_pct = clamped;
            app_changed = true;
        }
    }
    if let Some(m) = patch.get("autoSwitchMode").and_then(|v| v.as_str()) {
        if matches!(m, "auto" | "notify") && next_app.auto_switch_mode != m {
            next_app.auto_switch_mode = m.to_string();
            app_changed = true;
        }
    }
    if let Some(g) = patch.get("autoSwitchIdleGraceSecs").and_then(|v| v.as_u64()) {
        let clamped = g.clamp(1, 60);
        if next_app.auto_switch_idle_grace_secs != clamped {
            next_app.auto_switch_idle_grace_secs = clamped;
            app_changed = true;
        }
    }
    if let Some(lang) = patch.get("language").and_then(|v| v.as_str()) {
        let want_zh = lang != "en";
        if next_app.ide_i18n_enabled != want_zh {
            next_app.ide_i18n_enabled = want_zh;
            app_changed = true;
        }
    }
    if let Some(c) = patch.get("compact").and_then(|v| v.as_bool()) {
        if next_app.ide_compact_enabled != c {
            next_app.ide_compact_enabled = c;
            app_changed = true;
        }
    }
    app_changed.then_some(next_app)
}

async fn handle_rpc_request(
    req: &Value,
    cb: &HostCallbacks,
    css_revision: &Arc<AtomicU64>,
    state_rev: &Arc<AtomicU64>,
    all_clients: &Arc<Mutex<HashMap<String, CdpClient>>>,
) -> Result<Value> {
    let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");
    let data_dir = cb.store.data_dir().to_path_buf();
    let app_settings = cb.store.load_settings().unwrap_or_default();
    let pt_settings = load_powertools_settings(&data_dir, &app_settings);
    let fx_rates = default_fx_rates_json();

    match method {
        "state" => {
            let cid = req
                .get("conversationId")
                .and_then(|v| v.as_str())
                .map(ToOwned::to_owned);
            let exec_hint = req.get("execution").cloned();
            let pt_s = pt_settings.clone();
            let fx = fx_rates.clone();
            let mut payload = tokio::task::spawn_blocking(move || {
                build_powertools_session_state(cid.as_deref(), exec_hint.as_ref(), &pt_s, &fx)
            })
            .await
            .map_err(|e| anyhow!("解析会话状态异常: {e}"))?;
            let rev = state_rev.fetch_add(1, Ordering::SeqCst);
            if let Some(obj) = payload.as_object_mut() {
                obj.insert("stateRev".into(), json!(rev));
            }
            Ok(payload)
        }
        "subagents.stats" => {
            let ids: Vec<String> = req
                .get("conversationIds")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(ToOwned::to_owned))
                        .take(32)
                        .collect()
                })
                .unwrap_or_default();
            let pt_s = pt_settings.clone();
            let fx = fx_rates.clone();
            let items = tokio::task::spawn_blocking(move || {
                let mut map = serde_json::Map::new();
                for id in ids {
                    let st = build_powertools_session_state(Some(&id), None, &pt_s, &fx);
                    let steps = st["telemetry"]["stepCount"].as_u64().unwrap_or(0);
                    let reqs = st["telemetry"]["requestCount"].as_u64().unwrap_or(0);
                    let used = st["contextWindow"]["usedTokens"].as_u64().unwrap_or(0);
                    if steps > 0 || reqs > 0 || used > 0 {
                        map.insert(id, st);
                    }
                }
                Value::Object(map)
            })
            .await
            .unwrap_or_else(|_| json!({}));
            Ok(json!({ "items": items }))
        }
        "dashboard" => {
            let pt_s = pt_settings.clone();
            let fx = fx_rates.clone();
            let store_clone = cb.store.clone();
            let settings_clone = app_settings.clone();
            let cache_path = powertools_data_dir(&data_dir).join("request-accounts.json");
            let dash = tokio::task::spawn_blocking(move || {
                let accounts = store_clone.list_accounts().unwrap_or_default();
                let known_emails: Vec<String> = accounts
                    .iter()
                    .map(|a| a.email.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty())
                    .collect();
                let (detected_email, _) = detect_active_system_state(&settings_clone);
                let active_email = detected_email
                    .or_else(|| {
                        accounts
                            .iter()
                            .filter(|a| a.last_used_at.is_some())
                            .max_by_key(|a| a.last_used_at.unwrap_or(0))
                            .map(|a| a.email.clone())
                    })
                    .unwrap_or_default()
                    .trim()
                    .to_ascii_lowercase();
                let mut switch_timeline: Vec<(i64, String)> = store_clone
                    .list_switch_events(2000)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|ev| {
                        if !ev.success || ev.email.trim().is_empty() {
                            return false;
                        }
                        let t = ev.target.trim().to_ascii_lowercase();
                        t.is_empty()
                            || t == "agy"
                            || t == "classic"
                            || t == "all"
                            || t == "desktop"
                            || t == "ide"
                            || t.contains("classic")
                            || t.contains("all")
                    })
                    .map(|ev| (ev.created_at, ev.email.trim().to_ascii_lowercase()))
                    .collect();
                switch_timeline.sort_by_key(|(ts, _)| *ts);
                let ctx = DashboardAttributionContext {
                    active_email,
                    known_emails,
                    switch_timeline,
                    cache_path: Some(cache_path),
                };
                build_powertools_dashboard_with_context(&pt_s, &fx, &ctx)
            })
            .await
            .map_err(|e| anyhow!("加载总览统计失败: {e}"))?;
            Ok(dash)
        }
        "sessions.search" => {
            let q = req
                .get("query")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let max_r = req
                .get("maxResults")
                .and_then(|v| v.as_u64())
                .unwrap_or(30) as usize;
            let res = tokio::task::spawn_blocking(move || search_local_sessions(&q, max_r))
                .await
                .unwrap_or_else(|_| json!({ "ok": true, "results": [], "totalMatches": 0 }));
            Ok(res)
        }
        "settings.get" => Ok(pt_settings),
        "settings.set" => {
            let patch = req
                .get("settings")
                .or_else(|| req.get("patch"))
                .unwrap_or(req);
            let updated = save_powertools_settings_patch(&data_dir, &app_settings, patch);

            // 双向同步关键开关回 agy-route 主配置
            if let Some(next_app) = merge_powertools_patch_into_app_settings(&app_settings, patch) {
                let _ = cb.store.save_settings(&next_app);
                (cb.on_state_changed)();
            }

            // 若开启/关闭了 customCssEnabled，立即广播应用自定义 CSS
            if patch.get("customCssEnabled").is_some() || patch.get("enabled").is_some() {
                let active = updated["enabled"].as_bool().unwrap_or(true)
                    && updated["customCssEnabled"].as_bool().unwrap_or(false);
                let css = if active { load_custom_css(&data_dir) } else { String::new() };
                let rev = css_revision.fetch_add(1, Ordering::SeqCst) + 1;
                broadcast_custom_css(all_clients, &css, active, rev).await;
            }

            Ok(updated)
        }
        "settings.reset" => {
            let def = default_powertools_settings();
            let updated = save_powertools_settings_patch(&data_dir, &app_settings, &def);
            if let Some(next_app) = merge_powertools_patch_into_app_settings(&app_settings, &def) {
                let _ = cb.store.save_settings(&next_app);
                (cb.on_state_changed)();
            }
            Ok(updated)
        }
        "settings.export" => Ok(json!({
            "ok": true,
            "format": "agy-route-ide-settings",
            "schemaVersion": 1,
            "pluginVersion": PLUGIN_VERSION,
            "exportedAt": Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
            "settings": pt_settings,
        })),
        "settings.import" => {
            let parsed_payload = match req.get("payload") {
                Some(Value::String(s)) => {
                    let trimmed = s.trim();
                    if trimmed.is_empty() {
                        return Err(anyhow!("配置文件内容为空"));
                    }
                    serde_json::from_str::<Value>(trimmed)
                        .map_err(|_| anyhow!("配置文件 JSON 格式无效"))?
                }
                Some(other) if other.is_object() => other.clone(),
                None => req
                    .get("settings")
                    .cloned()
                    .ok_or_else(|| anyhow!("配置文件缺少有效的设置项"))?,
                _ => return Err(anyhow!("配置数据格式无效")),
            };
            if let Some(fmt) = parsed_payload.get("format").and_then(|v| v.as_str()) {
                if fmt != "agy-route-ide-settings"
                    && fmt != "agy-switch-ide-settings"
                    && fmt != "agy-powertools-settings"
                {
                    return Err(anyhow!("不支持的配置文件格式: {fmt}"));
                }
            }
            let raw_patch = parsed_payload
                .get("settings")
                .cloned()
                .unwrap_or(parsed_payload);
            let Some(patch_map) = raw_patch.as_object() else {
                return Err(anyhow!("配置文件缺少有效的设置对象"));
            };
            let allowed_defaults = default_powertools_settings();
            let allowed_keys = allowed_defaults.as_object();
            let mut imported_keys: Vec<String> = Vec::new();
            let mut skipped_keys: Vec<String> = Vec::new();
            let mut filtered_patch = serde_json::Map::new();
            for (k, v) in patch_map {
                if allowed_keys.is_some_and(|m| m.contains_key(k)) {
                    imported_keys.push(k.clone());
                    filtered_patch.insert(k.clone(), v.clone());
                } else {
                    skipped_keys.push(k.clone());
                }
            }
            if imported_keys.is_empty() {
                return Err(anyhow!("未找到可应用的有效设置项"));
            }
            let filtered_val = Value::Object(filtered_patch);
            let updated = save_powertools_settings_patch(&data_dir, &app_settings, &filtered_val);
            if let Some(next_app) =
                merge_powertools_patch_into_app_settings(&app_settings, &filtered_val)
            {
                let _ = cb.store.save_settings(&next_app);
                (cb.on_state_changed)();
            }
            Ok(json!({
                "ok": true,
                "settings": updated,
                "appliedCount": imported_keys.len(),
                "importedKeys": imported_keys,
                "skippedKeys": skipped_keys,
            }))
        }
        "customCss.get" => {
            let css = load_custom_css(&data_dir);
            let path = powertools_data_dir(&data_dir).join("custom.css");
            Ok(json!({
                "ok": true,
                "css": css,
                "path": path.display().to_string(),
                "enabled": pt_settings["customCssEnabled"].as_bool().unwrap_or(false),
            }))
        }
        "customCss.set" => {
            let css = req.get("css").and_then(|v| v.as_str()).unwrap_or("");
            save_custom_css(&data_dir, css)?;
            let active = pt_settings["enabled"].as_bool().unwrap_or(true)
                && pt_settings["customCssEnabled"].as_bool().unwrap_or(false);
            let rev = css_revision.fetch_add(1, Ordering::SeqCst) + 1;
            broadcast_custom_css(all_clients, css, active, rev).await;
            Ok(json!({ "ok": true, "css": css, "revision": rev }))
        }
        "i18n.pack" => Ok(json!({ "pack": Value::Null, "custom": Value::Null })),
        "pricing.refresh" => Ok(json!({
            "ok": true,
            "rates": default_pricing_rates_json(),
            "fxRate": 7.2,
            "fxRates": fx_rates,
        })),
        "quota.observe" => Ok(json!({ "estimates": [], "ok": true })),
        "sync.status" => Ok(json!({ "enabled": false, "peers": [], "managedByAgSwitch": true })),
        "update.check" | "update.autoCheck" | "update.status" | "update.dismiss" => Ok(json!({
            "ok": true,
            "available": false,
            "upToDate": true,
            "currentVersion": PLUGIN_VERSION,
            "latestVersion": PLUGIN_VERSION,
            "managedByAgSwitch": true,
        })),
        "proxy.status" => {
            let accounts = cb.store.list_accounts().unwrap_or_default();
            let proxies = cb.store.list_proxies().unwrap_or_default();
            let (active_email, _) = detect_active_system_state(&app_settings);
            let active_acc = active_email.as_deref().and_then(|em| {
                accounts
                    .iter()
                    .find(|a| a.email.eq_ignore_ascii_case(em))
            });
            let bound_proxy = active_acc
                .and_then(|a| a.bound_proxy_id.as_deref())
                .and_then(|pid| proxies.iter().find(|p| p.id == pid));
            let router_port = app_settings.ide_router_port;
            let router_listening = cb.bridge.has_local_ide_router(router_port).await;
            let hop_label = if !app_settings.proxy_egress_enabled {
                Some(
                    crate::bridge::probe::ProxyTarget::from_hop_setting(
                        &app_settings.default_local_hop,
                    )
                    .display_label(),
                )
            } else {
                None
            };
            Ok(json!({
                "ok": true,
                "enabled": false,
                "mismatch": false,
                "canRelaunch": true,
                "agSwitchManaged": true,
                "managedByAgSwitch": true,
                "proxyEgressEnabled": app_settings.proxy_egress_enabled,
                "routerListening": router_listening,
                "routerPort": router_port,
                "ideRouterPort": router_port,
                "activeForceHttp1": app_settings.ide_force_http1,
                "activeEmail": active_email,
                "proxyName": hop_label.or_else(|| bound_proxy.map(|p| p.name.clone())),
                "egressIp": if app_settings.proxy_egress_enabled {
                    bound_proxy.and_then(|p| p.last_egress_ip.clone())
                } else {
                    None
                },
                "shortcutInstalled": is_ide_shortcut_installed(),
            }))
        }
        "proxy.relaunch" => {
            let force = req.get("force").and_then(|v| v.as_bool()).unwrap_or(false);
            if !force {
                let busy = crate::core::session_telemetry::detect_active_agent_activity();
                if busy.active_count > 0 {
                    return Ok(json!({
                        "ok": false,
                        "running": true,
                        "error": format!("当前仍有 {} 个运行中会话，确认后可强制重启切换", busy.active_count),
                    }));
                }
            }
            let router_port = app_settings.ide_router_port;
            let launch_port = if app_settings.proxy_egress_enabled
                || !app_settings.default_local_hop.trim().is_empty()
            {
                if !cb.bridge.has_local_ide_router(router_port).await {
                    return Ok(json!({
                        "ok": false,
                        "portUnreachable": true,
                        "error": format!("agy-route 动态路由口 127.0.0.1:{router_port} 暂未在线，请先检查托盘守护"),
                    }));
                }
                Some(router_port)
            } else {
                None
            };
            let settings_for_launch = app_settings.clone();
            let switch_lock = cb.switch_lock.clone();
            tokio::spawn(async move {
                let _guard = switch_lock.lock().await;
                tokio::time::sleep(Duration::from_millis(220)).await;
                let _ = tokio::task::spawn_blocking(move || {
                    match crate::core::process::close_desktop_processes(SwitchTarget::Classic, 12) {
                        Ok(_) => {
                            if let Err(e) =
                                crate::core::process::launch_desktop_with_optional_proxy_args(
                                    SwitchTarget::Classic,
                                    launch_port,
                                    &settings_for_launch,
                                    &[],
                                )
                            {
                                tracing::warn!("proxy.relaunch 拉起新 IDE 失败: {e}");
                            }
                        }
                        Err(e) => {
                            // Fail-Closed：旧进程未完全退出时绝不盲目拉起，防止 Electron 单实例锁吞掉 --proxy-server
                            tracing::warn!(
                                "proxy.relaunch 关闭旧 IDE 失败，已中止重启以防单实例锁吞掉代理参数: {e}"
                            );
                        }
                    }
                })
                .await;
            });
            Ok(json!({
                "ok": true,
                "relaunching": true,
                "relaunched": true,
            }))
        }
        "launcher.windowsDirectStatus" => Ok(json!({
            "ok": true,
            "exists": is_ide_shortcut_installed(),
            "shortcutPath": ide_shortcut_path().map(|p| p.display().to_string()).unwrap_or_default(),
            "cliCommand": "agy-route-cli ide launch",
            "agSwitchManaged": true,
            "managedByAgSwitch": true,
        })),
        "launcher.windowsDirectCreate" => {
            let created = crate::core::process::install_ide_shortcut(&app_settings)?;
            Ok(json!({
                "ok": true,
                "exists": true,
                "shortcutPath": created.display().to_string(),
                "cliCommand": "agy-route-cli ide launch",
                "agSwitchManaged": true,
                "managedByAgSwitch": true,
            }))
        }
        "launcher.windowsDirectRemove" => {
            let _ = crate::core::process::remove_ide_shortcut();
            Ok(json!({
                "ok": true,
                "exists": is_ide_shortcut_installed(),
                "shortcutPath": ide_shortcut_path().map(|p| p.display().to_string()).unwrap_or_default(),
                "cliCommand": "agy-route-cli ide launch",
                "agSwitchManaged": true,
                "managedByAgSwitch": true,
            }))
        }
        "launcher.windowsDirectReveal" => {
            let p = ide_shortcut_path()?;
            if !p.exists() {
                return Ok(json!({
                    "ok": false,
                    "reason": "桌面快捷方式不存在，请先创建",
                }));
            }
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                let _ = std::process::Command::new("explorer.exe")
                    .creation_flags(0x0800_0000)
                    .arg(format!("/select,{}", p.display()))
                    .spawn();
            }
            #[cfg(target_os = "macos")]
            {
                let _ = std::process::Command::new("/usr/bin/open")
                    .arg("-R")
                    .arg(&p)
                    .spawn();
            }
            Ok(json!({ "ok": true }))
        }
        "cliStatusline.status" => {
            let st = crate::core::cli_statusline::inspect_statusline_config()?;
            Ok(json!({
                "ok": true,
                "configured": st.configured,
                "enabled": st.enabled,
                "pointsToCurrentCli": st.points_to_current_cli,
                "settingsPath": st.settings_path,
                "command": st.command,
                "expectedCommand": st.expected_command,
            }))
        }
        "cliStatusline.set" => {
            let enable = req.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true);
            let st = if enable {
                crate::core::cli_statusline::install_statusline_config(false)?
            } else {
                crate::core::cli_statusline::uninstall_statusline_config()?
            };
            (cb.on_state_changed)();
            Ok(json!({
                "ok": true,
                "configured": st.configured,
                "enabled": st.enabled,
                "pointsToCurrentCli": st.points_to_current_cli,
                "settingsPath": st.settings_path,
                "command": st.command,
                "expectedCommand": st.expected_command,
            }))
        }
        "accounts.reorder" => {
            let ordered_ids: Vec<String> = req
                .get("orderedIds")
                .or_else(|| req.get("ids"))
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()))
                        .map(ToOwned::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            if !ordered_ids.is_empty() {
                let valid_ids: HashSet<String> = cb
                    .store
                    .list_accounts()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|a| a.id)
                    .collect();
                let mut seen = HashSet::new();
                let clean: Vec<String> = ordered_ids
                    .into_iter()
                    .filter(|id| valid_ids.contains(id) && seen.insert(id.clone()))
                    .collect();
                if !clean.is_empty() {
                    let mut next_app = app_settings.clone();
                    next_app.auto_switch_order = clean;
                    cb.store.save_settings(&next_app)?;
                    (cb.on_state_changed)();
                }
            }
            Ok(accounts_snapshot_json(cb).await)
        }
        "agSwitch.openWindow" => {
            (cb.on_show_window)();
            Ok(json!({ "ok": true }))
        }
        "accounts.list" => Ok(accounts_snapshot_json(cb).await),
        "accounts.syncActive" => {
            let snap = req.get("snapshot").unwrap_or(req);
            let email = snap
                .get("email")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("")
                .to_string();
            let mut confirmed = String::new();
            if !email.is_empty() {
                if let Ok(Some(mut acc)) = cb.store.find_account_by_email(&email) {
                    confirmed = acc.email.clone();
                    if apply_powertools_sync_active(&mut acc, snap) {
                        let _ = cb.store.upsert_account(&acc);
                        if let Some(ref q) = acc.quota {
                            let _ = cb.store.save_quota_snapshot(&acc.id, q);
                        }
                        (cb.on_state_changed)();
                    }
                } else {
                    confirmed = email;
                }
            }
            let mut payload = accounts_snapshot_json(cb).await;
            if let Some(obj) = payload.as_object_mut() {
                obj.insert("confirmedQuotaEmail".into(), json!(confirmed.to_ascii_lowercase()));
                obj.insert("canRecordQuota".into(), json!(!confirmed.is_empty()));
            }
            Ok(payload)
        }
        "accounts.switch" => {
            let account_id = req
                .get("accountId")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let is_auto = req.get("auto").and_then(|v| v.as_bool()).unwrap_or(false);
            let relaunch = req.get("relaunch").and_then(|v| v.as_bool()).unwrap_or(true);
            let _guard = cb.switch_lock.lock().await;
            // 自动切号硬防打断锁（置于 switch_lock 内部）：防双窗口并发绕过冷却，且 SQLite 锁报错时 Fail-Closed 顺延
            if is_auto {
                let settings = cb.store.load_settings().unwrap_or_default();
                let now_ts = Utc::now().timestamp();
                let last_at = *cb.last_auto_switch_at.lock().await;
                let cooldown = settings.auto_switch_cooldown_secs.max(30) as i64;
                if last_at > 0 && now_ts.saturating_sub(last_at) < cooldown {
                    return Ok(json!({
                        "ok": true,
                        "autoSwitchDeferred": true,
                        "cooldownRemainingSecs": cooldown - now_ts.saturating_sub(last_at),
                    }));
                }
                let busy_res = tokio::task::spawn_blocking(
                    crate::core::session_telemetry::detect_active_agent_activity_checked,
                )
                .await;
                match busy_res {
                    Ok(Ok(busy)) if busy.active_count == 0 => {}
                    Ok(Ok(busy)) => {
                        return Ok(json!({
                            "ok": true,
                            "autoSwitchDeferred": true,
                            "activeAgentCount": busy.active_count,
                        }));
                    }
                    _ => {
                        // DB 正在被 Antigravity 高频写入锁定时 Fail-Closed 视为繁忙顺延
                        return Ok(json!({
                            "ok": true,
                            "autoSwitchDeferred": true,
                            "activeAgentCount": 1,
                        }));
                    }
                }
                let agy_pids = tokio::task::spawn_blocking(
                    crate::core::process::list_running_agy_pids,
                )
                .await
                .unwrap_or_default();
                if !agy_pids.is_empty() {
                    return Ok(json!({
                        "ok": true,
                        "autoSwitchDeferred": true,
                        "activeAgyCliCount": agy_pids.len(),
                    }));
                }
            }
            let res = perform_account_switch(
                &cb.store,
                &cb.bridge,
                &account_id,
                SwitchOptions {
                    target: SwitchTarget::Classic,
                    launch_after_switch: relaunch,
                    agy_continue: false,
                    force_if_agy_running: false,
                },
            )
            .await;
            match res {
                Ok(out) => {
                    if is_auto {
                        *cb.last_auto_switch_at.lock().await = Utc::now().timestamp();
                    }
                    (cb.on_switch_done)(Ok(out.clone()));
                    (cb.on_state_changed)();
                    Ok(json!({
                        "ok": true,
                        "switched": true,
                        "relaunched": out.launched,
                        "relaunching": out.launched,
                        "email": out.email,
                        "proxyName": out.proxy_name,
                        "ideRouterPort": out.ide_router_port,
                    }))
                }
                Err(e) => {
                    let msg = e.to_string();
                    (cb.on_switch_done)(Err(msg.clone()));
                    Err(anyhow!("{msg}"))
                }
            }
        }
        "accounts.rename" => {
            let account_id = req.get("accountId").and_then(|v| v.as_str()).unwrap_or("");
            let alias: String = req
                .get("alias")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .chars()
                .take(40)
                .collect();
            cb.store.update_account_notes(account_id, &alias)?;
            (cb.on_state_changed)();
            Ok(accounts_snapshot_json(cb).await)
        }
        "accounts.setDisabled" => {
            let account_id = req.get("accountId").and_then(|v| v.as_str()).unwrap_or("");
            let disabled = req
                .get("disabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if let Some(mut acc) = cb.store.get_account(account_id)? {
                acc.disabled = disabled;
                acc.disabled_reason = if disabled {
                    Some("在 IDE 账号面板中停用".into())
                } else {
                    None
                };
                cb.store.upsert_account(&acc)?;
                (cb.on_state_changed)();
            }
            Ok(accounts_snapshot_json(cb).await)
        }
        "accounts.refreshCredentials" | "accounts.refreshLocalQuotas" => {
            let req_account_id = req
                .get("accountId")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let target_acc = if !req_account_id.is_empty() {
                cb.store.get_account(&req_account_id)?
            } else {
                let (active_email, _) = detect_active_system_state(&app_settings);
                if let Some(em) = active_email {
                    cb.store.find_account_by_email(&em).ok().flatten()
                } else {
                    None
                }
            };
            let mut refreshed_msg: Option<String> = None;
            if let Some(acc) = target_acc {
                let (http_target, proxy_opt) = crate::core::switcher::resolve_account_http_target(
                    &cb.store,
                    &cb.bridge,
                    &app_settings,
                    &acc,
                )
                .await
                .map_err(|e| anyhow!("{} 未绑定可用出口节点，无法刷新额度: {e}", acc.email))?;
                let (fresh_tok, _) =
                    crate::core::oauth::ensure_fresh_token_via_target(&acc.token, &http_target)
                        .await?;
                let (mut snap, resolved_pid) =
                    crate::core::quota::fetch_single_account_quota_via_target(
                        &fresh_tok.access_token,
                        acc.token.project_id.as_deref(),
                        &http_target,
                        &app_settings.hub_user_agent(),
                    )
                    .await?;
                crate::core::quota::preserve_tier_if_lca_missing(&mut snap, acc.quota.as_ref());
                crate::core::quota::preserve_cached_gemini_group_if_missing(
                    &mut snap,
                    acc.quota.as_ref(),
                );
                let mut updated = acc;
                updated.token = fresh_tok;
                if let Some(pid) = resolved_pid {
                    updated.token.project_id = Some(pid);
                }
                updated.quota = Some(snap.clone());
                cb.store.upsert_account(&updated)?;
                cb.store.save_quota_snapshot(&updated.id, &snap)?;
                let via_label = proxy_opt
                    .as_ref()
                    .map(|p| p.name.clone())
                    .unwrap_or_else(|| http_target.display_label());
                let msg = format!("已通过 {via_label} 刷新 {} 配额", updated.email);
                (cb.on_toast)(true, msg.clone());
                (cb.on_state_changed)();
                refreshed_msg = Some(msg);
            }
            let mut payload = accounts_snapshot_json(cb).await;
            if let (Some(msg), Some(obj)) = (refreshed_msg, payload.as_object_mut()) {
                obj.insert("message".into(), json!(msg));
            }
            Ok(payload)
        }
        "accounts.autoSwitchCandidate" => {
            let busy = crate::core::session_telemetry::detect_active_agent_activity();
            if busy.active_count > 0 {
                return Ok(json!({
                    "ok": true,
                    "autoSwitchDeferred": true,
                    "activeAgentCount": busy.active_count,
                    "candidate": Value::Null,
                    "candidates": [],
                    "cooldownRemainingMs": 0,
                }));
            }
            let accounts = cb.store.list_accounts().unwrap_or_default();
            let proxies = cb.store.list_proxies().unwrap_or_default();
            let (active_email, _) = detect_active_system_state(&app_settings);
            let depleted_group = req
                .get("depletedGroupKey")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let active_model = req
                .get("activeModel")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let quota_group = req
                .get("autoSwitchQuotaGroup")
                .and_then(|v| v.as_str())
                .unwrap_or(&app_settings.auto_switch_quota_group);
            let now_secs = Utc::now().timestamp();
            let last_auto = *cb.last_auto_switch_at.lock().await;
            let cooldown_secs = app_settings.auto_switch_cooldown_secs.max(30) as i64;
            let cooldown_remaining_ms = if last_auto > 0 && (now_secs - last_auto) < cooldown_secs {
                (cooldown_secs - (now_secs - last_auto)) * 1000
            } else {
                0
            };
            let ranked: Vec<AutoSwitchCandidate> = rank_auto_switch_candidates_with_egress(
                &accounts,
                &proxies,
                None,
                active_email.as_deref(),
                depleted_group,
                active_model,
                quota_group,
                app_settings.auto_switch_min_pct,
                app_settings.auto_switch_trigger_pct,
                &app_settings.auto_switch_order,
                app_settings.auto_switch_fallback_pool,
                app_settings.proxy_egress_enabled,
                &app_settings.default_local_hop,
                now_secs,
            );
            let snap = accounts_snapshot_json(cb).await;
            let by_id: HashMap<String, Value> = snap["accounts"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| Some((v.get("id")?.as_str()?.to_string(), v.clone())))
                        .collect()
                })
                .unwrap_or_default();
            let candidates: Vec<Value> = ranked
                .into_iter()
                .filter_map(|c| by_id.get(&c.account_id).cloned())
                .collect();
            let candidate = candidates.first().cloned().unwrap_or(Value::Null);
            Ok(json!({
                "ok": true,
                "candidate": candidate,
                "candidates": candidates,
                "cooldownRemainingMs": cooldown_remaining_ms,
            }))
        }
        "accounts.prepareAdd" | "accounts.completeAdd" | "accounts.remove" => {
            (cb.on_show_window)();
            Ok(json!({
                "ok": false,
                "error": "请在 agy-route 主窗口中添加或管理隔离账号（已自动为您唤醒主窗口）",
            }))
        }
        "file.open" | "file.openWith" | "file.reveal" | "file.copy" | "file.path"
        | "file.openWithList" | "file.attach" => {
            handle_file_rpc(method, req)
        }
        "file.savePastedText" => {
            let b64 = req.get("base64").and_then(|v| v.as_str()).unwrap_or("");
            let bytes = STANDARD
                .decode(b64)
                .map_err(|e| anyhow!("粘贴文本 Base64 解码失败: {e}"))?;
            let paste_dir = powertools_data_dir(&data_dir).join("pasted");
            fs::create_dir_all(&paste_dir)?;
            let name = format!("pasted-{}.txt", Utc::now().timestamp_millis());
            let path = paste_dir.join(&name);
            fs::write(&path, &bytes)?;
            Ok(json!({
                "ok": true,
                "path": path.display().to_string(),
                "name": name,
                "size": bytes.len(),
            }))
        }
        _ => Ok(json!({ "ok": true })),
    }
}

fn percent_decode_utf8(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            )
        {
            out.push(((h << 4) | l) as u8);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn uri_to_local_path(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    let decoded = if let Some(after_scheme) = trimmed.strip_prefix("file://") {
        let unescaped = percent_decode_utf8(after_scheme);
        // Windows 盘符 URI 形如 `/C:/Users/...`，剥离前导 `/`；Unix 绝对路径 `/Users/...` 保留前导 `/`
        let bytes = unescaped.as_bytes();
        if bytes.len() >= 3
            && bytes[0] == b'/'
            && bytes[1].is_ascii_alphabetic()
            && bytes[2] == b':'
        {
            unescaped[1..].to_string()
        } else {
            unescaped
        }
    } else {
        trimmed.to_string()
    };

    #[cfg(windows)]
    {
        PathBuf::from(decoded.replace('/', "\\"))
    }
    #[cfg(not(windows))]
    {
        PathBuf::from(decoded)
    }
}

struct OpenWithAppEntry {
    id: String,
    label: String,
    kind: &'static str,
    icon: &'static str,
    exe: Option<PathBuf>,
}

fn detect_windows_open_with_apps() -> Vec<OpenWithAppEntry> {
    let mut apps: Vec<OpenWithAppEntry> = Vec::new();
    #[cfg(windows)]
    {
        let local_app = std::env::var("LOCALAPPDATA").unwrap_or_default();
        let prog_files = std::env::var("ProgramFiles").unwrap_or_else(|_| "C:\\Program Files".into());
        let prog_files_x86 =
            std::env::var("ProgramFiles(x86)").unwrap_or_else(|_| "C:\\Program Files (x86)".into());
        let candidates: [(&str, &str, &str, Vec<PathBuf>); 4] = [
            (
                "vscode",
                "VS Code",
                "vscode",
                vec![
                    PathBuf::from(&local_app).join("Programs\\Microsoft VS Code\\Code.exe"),
                    PathBuf::from(&prog_files).join("Microsoft VS Code\\Code.exe"),
                ],
            ),
            (
                "cursor",
                "Cursor",
                "cursor",
                vec![
                    PathBuf::from(&local_app).join("Programs\\cursor\\Cursor.exe"),
                    PathBuf::from(&local_app).join("Programs\\Cursor\\Cursor.exe"),
                ],
            ),
            (
                "notepadpp",
                "Notepad++",
                "code",
                vec![
                    PathBuf::from(&prog_files).join("Notepad++\\notepad++.exe"),
                    PathBuf::from(&prog_files_x86).join("Notepad++\\notepad++.exe"),
                ],
            ),
            (
                "notepad",
                "记事本",
                "editor",
                vec![PathBuf::from("C:\\Windows\\System32\\notepad.exe")],
            ),
        ];
        for (id, label, icon, paths) in candidates {
            if let Some(found) = paths.into_iter().find(|p| p.is_file()) {
                apps.push(OpenWithAppEntry {
                    id: id.into(),
                    label: label.into(),
                    kind: "editor",
                    icon,
                    exe: Some(found),
                });
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        let user_apps = dirs::home_dir()
            .map(|h| h.join("Applications"))
            .unwrap_or_else(|| PathBuf::from("/Applications"));
        let candidates: [(&str, &str, &str, Vec<PathBuf>); 5] = [
            (
                "vscode",
                "VS Code",
                "vscode",
                vec![
                    PathBuf::from("/Applications/Visual Studio Code.app"),
                    user_apps.join("Visual Studio Code.app"),
                ],
            ),
            (
                "cursor",
                "Cursor",
                "cursor",
                vec![
                    PathBuf::from("/Applications/Cursor.app"),
                    user_apps.join("Cursor.app"),
                ],
            ),
            (
                "zed",
                "Zed",
                "code",
                vec![
                    PathBuf::from("/Applications/Zed.app"),
                    user_apps.join("Zed.app"),
                ],
            ),
            (
                "sublime",
                "Sublime Text",
                "code",
                vec![
                    PathBuf::from("/Applications/Sublime Text.app"),
                    user_apps.join("Sublime Text.app"),
                ],
            ),
            (
                "textedit",
                "文本编辑",
                "editor",
                vec![PathBuf::from("/System/Applications/TextEdit.app")],
            ),
        ];
        for (id, label, icon, paths) in candidates {
            if let Some(found) = paths.into_iter().find(|p| p.exists()) {
                apps.push(OpenWithAppEntry {
                    id: id.into(),
                    label: label.into(),
                    kind: "editor",
                    icon,
                    exe: Some(found),
                });
            }
        }
    }
    apps.push(OpenWithAppEntry {
        id: "default".into(),
        label: "Default app".into(),
        kind: "system",
        icon: "default",
        exe: None,
    });
    apps.push(OpenWithAppEntry {
        id: "explorer".into(),
        label: if cfg!(target_os = "macos") {
            "Finder".into()
        } else {
            "File Explorer".into()
        },
        kind: "system",
        icon: "explorer",
        exe: None,
    });
    apps
}

#[cfg(windows)]
fn copy_file_to_windows_clipboard(path: &Path) -> Result<()> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;

    #[repr(C)]
    struct DropFiles {
        p_files: u32,
        pt_x: i32,
        pt_y: i32,
        f_nc: i32,
        f_wide: i32,
    }

    const CF_HDROP: u32 = 15;
    const GMEM_MOVEABLE: u32 = 0x0002;
    const GMEM_ZEROINIT: u32 = 0x0040;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn OpenClipboard(hwnd: *mut c_void) -> i32;
        fn EmptyClipboard() -> i32;
        fn SetClipboardData(u_format: u32, h_mem: *mut c_void) -> *mut c_void;
        fn CloseClipboard() -> i32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalAlloc(u_flags: u32, dw_bytes: usize) -> *mut c_void;
        fn GlobalLock(h_mem: *mut c_void) -> *mut c_void;
        fn GlobalUnlock(h_mem: *mut c_void) -> i32;
        fn GlobalFree(h_mem: *mut c_void) -> *mut c_void;
    }

    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    // 去掉 \\?\ 前缀，避免部分应用无法识别长路径前缀
    let clean_str = canonical.display().to_string();
    let display_str = clean_str.strip_prefix(r"\\?\").unwrap_or(&clean_str);
    let mut wide: Vec<u16> = std::ffi::OsStr::new(display_str).encode_wide().collect();
    // CF_HDROP 要求以双 NUL 结尾
    wide.push(0);
    wide.push(0);

    let header_size = std::mem::size_of::<DropFiles>();
    let total_bytes = header_size + wide.len() * std::mem::size_of::<u16>();

    unsafe {
        let h_mem = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, total_bytes);
        if h_mem.is_null() {
            anyhow::bail!("分配剪贴板内存失败");
        }
        let ptr = GlobalLock(h_mem) as *mut u8;
        if ptr.is_null() {
            GlobalFree(h_mem);
            anyhow::bail!("锁定剪贴板内存失败");
        }
        let header = DropFiles {
            p_files: header_size as u32,
            pt_x: 0,
            pt_y: 0,
            f_nc: 0,
            f_wide: 1,
        };
        std::ptr::copy_nonoverlapping(&header as *const DropFiles as *const u8, ptr, header_size);
        std::ptr::copy_nonoverlapping(
            wide.as_ptr() as *const u8,
            ptr.add(header_size),
            wide.len() * std::mem::size_of::<u16>(),
        );
        GlobalUnlock(h_mem);

        if OpenClipboard(std::ptr::null_mut()) == 0 {
            GlobalFree(h_mem);
            anyhow::bail!("无法打开系统剪贴板（可能正被其他程序占用）");
        }
        EmptyClipboard();
        let res = SetClipboardData(CF_HDROP, h_mem);
        CloseClipboard();
        if res.is_null() {
            GlobalFree(h_mem);
            anyhow::bail!("写入系统剪贴板失败");
        }
    }
    Ok(())
}

fn local_path_to_file_uri(path: &Path) -> String {
    let normalized = path.display().to_string().replace('\\', "/");
    if normalized.starts_with('/') {
        format!("file://{normalized}")
    } else {
        format!("file:///{normalized}")
    }
}

fn handle_file_rpc(method: &str, req: &Value) -> Result<Value> {
    if method == "file.openWithList" {
        let apps: Vec<Value> = detect_windows_open_with_apps()
            .into_iter()
            .map(|a| {
                json!({
                    "id": a.id,
                    "label": a.label,
                    "kind": a.kind,
                    "icon": a.icon,
                })
            })
            .collect();
        return Ok(json!({ "ok": true, "apps": apps }));
    }
    let raw = req
        .get("uri")
        .or_else(|| req.get("path"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let path = uri_to_local_path(raw);
    match method {
        "file.path" => Ok(json!({ "ok": true, "path": path.display().to_string() })),
        "file.attach" => {
            if !path.exists() {
                anyhow::bail!("目标路径不存在: {}", path.display());
            }
            let is_dir = req
                .get("isDirectory")
                .and_then(|v| v.as_bool())
                .unwrap_or_else(|| path.is_dir());
            let name = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string();
            Ok(json!({
                "ok": true,
                "mode": "mention",
                "uri": local_path_to_file_uri(&path),
                "path": path.display().to_string(),
                "name": name,
                "isDirectory": is_dir,
                "kind": if is_dir { "directory" } else { "file" },
            }))
        }
        "file.open" | "file.openWith" => {
            if !path.exists() {
                anyhow::bail!("目标路径不存在: {}", path.display());
            }
            let app_id = req
                .get("appId")
                .or_else(|| req.get("app"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("default");
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                if app_id == "explorer" {
                    let arg = if path.is_dir() {
                        path.display().to_string()
                    } else {
                        format!("/select,{}", path.display())
                    };
                    let _ = std::process::Command::new("explorer.exe")
                        .creation_flags(0x0800_0000)
                        .arg(arg)
                        .spawn();
                } else if app_id != "default" && !app_id.is_empty() {
                    if let Some(entry) = detect_windows_open_with_apps()
                        .into_iter()
                        .find(|a| a.id == app_id)
                    {
                        if let Some(exe) = entry.exe {
                            let line = req.get("line").and_then(|v| v.as_u64());
                            let mut cmd = std::process::Command::new(exe);
                            cmd.creation_flags(0x0800_0000);
                            if matches!(app_id, "vscode" | "cursor") {
                                if let Some(ln) = line.filter(|&l| l > 0) {
                                    cmd.arg("-g").arg(format!("{}:{ln}", path.display()));
                                } else {
                                    cmd.arg(&path);
                                }
                            } else {
                                cmd.arg(&path);
                            }
                            let _ = cmd.spawn();
                        } else {
                            let _ =
                                crate::core::process::shell_open_target(&path.display().to_string());
                        }
                    } else {
                        let _ = crate::core::process::shell_open_target(&path.display().to_string());
                    }
                } else {
                    let _ = crate::core::process::shell_open_target(&path.display().to_string());
                }
            }
            #[cfg(target_os = "macos")]
            {
                if app_id == "explorer" {
                    let mut cmd = std::process::Command::new("/usr/bin/open");
                    if !path.is_dir() {
                        cmd.arg("-R");
                    }
                    let _ = cmd.arg(&path).spawn();
                } else if app_id != "default" && !app_id.is_empty() {
                    if let Some(entry) = detect_windows_open_with_apps()
                        .into_iter()
                        .find(|a| a.id == app_id)
                        && let Some(app_bundle) = entry.exe
                    {
                        let line = req.get("line").and_then(|v| v.as_u64());
                        let cli_bin = match app_id {
                            "vscode" => Some(app_bundle.join("Contents/Resources/app/bin/code")),
                            "cursor" => Some(app_bundle.join("Contents/Resources/app/bin/cursor")),
                            _ => None,
                        };
                        if let (Some(bin), Some(ln)) = (cli_bin.filter(|b| b.is_file()), line.filter(|&l| l > 0)) {
                            let _ = std::process::Command::new(bin)
                                .arg("-g")
                                .arg(format!("{}:{ln}", path.display()))
                                .spawn();
                        } else {
                            let _ = std::process::Command::new("/usr/bin/open")
                                .arg("-a")
                                .arg(&app_bundle)
                                .arg(&path)
                                .spawn();
                        }
                    } else {
                        let _ = crate::core::process::shell_open_target(&path.display().to_string());
                    }
                } else {
                    let _ = crate::core::process::shell_open_target(&path.display().to_string());
                }
            }
            #[cfg(not(any(windows, target_os = "macos")))]
            let _ = app_id;
            Ok(json!({ "ok": true }))
        }
        "file.reveal" => {
            if !path.exists() {
                anyhow::bail!("目标路径不存在: {}", path.display());
            }
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                let _ = std::process::Command::new("explorer.exe")
                    .creation_flags(0x0800_0000)
                    .arg(format!("/select,{}", path.display()))
                    .spawn();
            }
            #[cfg(target_os = "macos")]
            {
                let _ = std::process::Command::new("/usr/bin/open")
                    .arg("-R")
                    .arg(&path)
                    .spawn();
            }
            Ok(json!({ "ok": true }))
        }
        "file.copy" => {
            if !path.exists() {
                anyhow::bail!("目标路径不存在: {}", path.display());
            }
            #[cfg(windows)]
            copy_file_to_windows_clipboard(&path)?;
            #[cfg(target_os = "macos")]
            {
                let canonical = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
                let out = std::process::Command::new("/usr/bin/osascript")
                    .arg("-e")
                    .arg("set the clipboard to (POSIX file (system attribute \"AGY_CLIP_PATH\"))")
                    .env("AGY_CLIP_PATH", canonical)
                    .output();
                if let Ok(o) = out
                    && !o.status.success()
                {
                    anyhow::bail!(
                        "写入 macOS 剪贴板失败: {}",
                        String::from_utf8_lossy(&o.stderr).trim()
                    );
                }
            }
            Ok(json!({ "ok": true, "path": path.display().to_string() }))
        }
        _ => Ok(json!({ "ok": true })),
    }
}

async fn broadcast_custom_css(
    all_clients: &Arc<Mutex<HashMap<String, CdpClient>>>,
    css: &str,
    active: bool,
    rev: u64,
) {
    let expr = format!(
        "globalThis.__agyApplyCustomCss?.({},{},{});",
        serde_json::to_string(css).unwrap_or_else(|_| "\"\"".into()),
        active,
        rev
    );
    let clients: Vec<CdpClient> = all_clients.lock().await.values().cloned().collect();
    for c in clients {
        c.eval_fire_and_forget(&expr, None).await;
    }
}

async fn accounts_snapshot_json(cb: &HostCallbacks) -> Value {
    let settings = cb.store.load_settings().unwrap_or_default();
    let accounts = cb.store.list_accounts().unwrap_or_default();
    let proxies = cb.store.list_proxies().unwrap_or_default();
    let (active_email, _) = detect_active_system_state(&settings);
    let last_auto = *cb.last_auto_switch_at.lock().await;
    build_powertools_accounts_payload(
        &accounts,
        &proxies,
        &settings,
        active_email.as_deref(),
        last_auto,
    )
}

/// 关闭增强开关时清理页面已挂载的 Powertools 与历史浮层 DOM。
pub async fn dispose_page_overlay_surfaces() -> Result<()> {
    let targets = list_hub_page_targets().await?;
    for t in targets {
        let _ = cdp_evaluate_once(
            &t.ws_url,
            "(() => { try { globalThis.__agyPowertools?.dispose?.(); } catch {} try { globalThis.__agySwitchOverlay?.dispose?.(); } catch {} try { globalThis.__agyLocalization?.dispose?.(); } catch {} return 'disposed'; })()",
            Duration::from_secs(3),
        )
        .await;
    }
    Ok(())
}

/// 一次性真机自测注入（供 CLI `agy-route ide overlay inject` 验证完整原版 UI 健康度）。
pub async fn probe_and_inject_once_cli(store: &Store) -> Result<Value> {
    let targets = list_hub_page_targets().await?;
    let target = targets
        .into_iter()
        .next()
        .ok_or_else(|| anyhow!("未找到开启 CDP 的 Antigravity 页面（请先通过「Antigravity 启动器」启动 Antigravity）"))?;

    let (client, mut evt_rx) = CdpClient::connect(&target.ws_url, Duration::from_secs(4)).await?;
    let _ = client
        .send("Runtime.enable", json!({}), Duration::from_secs(3))
        .await;
    let _ = client
        .send(
            "Runtime.addBinding",
            json!({ "name": HOST_BINDING_NAME }),
            Duration::from_secs(3),
        )
        .await;
    let _ = client
        .send(
            "Runtime.addBinding",
            json!({ "name": PASTE_BINDING_NAME }),
            Duration::from_secs(3),
        )
        .await;

    let declared_names = Arc::new(
        discover_declared_names(&target.origin, &client, store.data_dir()).await?,
    );
    let app_settings = store.load_settings().unwrap_or_default();
    let pt_settings = load_powertools_settings(store.data_dir(), &app_settings);
    let custom_css = load_custom_css(store.data_dir());
    let source = build_native_source(&target.origin, &declared_names, &pt_settings, &custom_css, 1);

    // 临时响应 Antigravity 2.39.0+ 引导期作用域桥接 RPC
    let client_bridge = client.clone();
    let names_bridge = declared_names.clone();
    let bridge_lock = Arc::new(Mutex::new(()));
    let responder = tokio::spawn(async move {
        while let Some(evt) = evt_rx.recv().await {
            if evt.method != "Runtime.bindingCalled" {
                continue;
            }
            if evt.params.get("name").and_then(|v| v.as_str()) != Some(HOST_BINDING_NAME) {
                continue;
            }
            let context_id = evt.params.get("executionContextId").and_then(|v| v.as_i64());
            let Ok(req) = serde_json::from_str::<Value>(
                evt.params.get("payload").and_then(|v| v.as_str()).unwrap_or(""),
            ) else {
                continue;
            };
            let Some(req_id) = req.get("id").and_then(|v| v.as_i64()) else {
                continue;
            };
            let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");
            if method != "native.bridgeScope" && method != "native.installScopeHooks" {
                continue;
            }
            let c_reply = client_bridge.clone();
            let names_ref = names_bridge.clone();
            let lock = bridge_lock.clone();
            let method_owned = method.to_string();
            let hook_names: Vec<String> = req
                .get("names")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(ToOwned::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            tokio::spawn(async move {
                let _guard = lock.lock().await;
                let reply = if method_owned == "native.bridgeScope" {
                    export_closed_bundle_scope(&c_reply, context_id, &names_ref).await
                } else {
                    install_closed_bundle_hooks(&c_reply, &hook_names, context_id).await
                };
                let reply_json = serde_json::to_string(&reply).unwrap_or_else(|_| "{}".into());
                let expr = format!("globalThis.__agyPowertoolsReceive?.({req_id},{reply_json})");
                c_reply.eval_fire_and_forget(&expr, context_id).await;
            });
        }
    });

    let eval_res = client
        .send(
            "Runtime.evaluate",
            json!({ "expression": source, "returnByValue": false }),
            Duration::from_secs(10),
        )
        .await?;
    if let Some(exc) = extract_cdp_exception(&eval_res) {
        responder.abort();
        client.close();
        anyhow::bail!("Antigravity 前端注入脚本执行异常: {exc}");
    }

    let mut check_val = Value::Null;
    for _ in 0..16 {
        tokio::time::sleep(Duration::from_millis(250)).await;
        let check = client
            .send(
                "Runtime.evaluate",
                json!({
                    "expression": "({version: globalThis.__agyPowertools?.version || '', bundleHash: globalThis.__agyPowertools?.bundleHash || '', healthy: Boolean(globalThis.__agyPowertools?.status?.healthy), mounted: Number(globalThis.__agyPowertools?.status?.mounted) || 0, pending: Boolean(globalThis.__agyNativeBootPending), error: globalThis.__agyCompatibilityError || ''})",
                    "returnByValue": true
                }),
                Duration::from_secs(4),
            )
            .await?;
        if let Some(exc) = extract_cdp_exception(&check) {
            responder.abort();
            client.close();
            anyhow::bail!("读取 Antigravity 前端注入状态异常: {exc}");
        }
        check_val = check["result"]["value"].clone();
        let pending = check_val.get("pending").and_then(|v| v.as_bool()).unwrap_or(false);
        let healthy = check_val.get("healthy").and_then(|v| v.as_bool()).unwrap_or(false);
        let has_err = !check_val
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .is_empty();
        if !pending && (healthy || has_err) {
            break;
        }
    }
    responder.abort();
    client.close();
    Ok(check_val)
}

// ---------- 与 Powertools 页面对齐的账号/配额数据契约 ----------

fn parse_rfc3339_ms(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    DateTime::parse_from_rfc3339(trimmed)
        .ok()
        .map(|dt| dt.timestamp_millis())
}

fn tier_object(acc: &AccountRecord) -> Value {
    let tier = acc.tier_label().trim().to_ascii_uppercase();
    let raw = acc
        .quota
        .as_ref()
        .and_then(|q| q.raw_tier.as_deref())
        .unwrap_or("");
    match tier.as_str() {
        "ULTRA" => json!({
            "id": if raw.is_empty() { "g1-ultra-tier" } else { raw },
            "name": "Google AI Ultra",
        }),
        "PRO" => json!({
            "id": if raw.is_empty() { "g1-pro-tier" } else { raw },
            "name": "Google AI Pro",
        }),
        "PLUS" => json!({
            "id": if raw.is_empty() { "g1-plus-tier" } else { raw },
            "name": "Google AI Plus",
        }),
        "TEAM" => json!({
            "id": if raw.is_empty() { "g1-team-tier" } else { raw },
            "name": "Team",
        }),
        "FREE" => json!({
            "id": if raw.is_empty() { "free-tier" } else { raw },
            "name": "Free",
        }),
        _ => json!({
            "id": raw,
            "name": if tier == "UNKNOWN" || tier.is_empty() { "" } else { tier.as_str() },
        }),
    }
}

/// 将 `agy-route` 账号与代理台账转换为 Powertools 兼容的账号快照（带绑定出口与 2.37 异常状态）。
pub fn build_powertools_accounts_payload(
    accounts: &[AccountRecord],
    proxies: &[ProxyNode],
    settings: &AppSettings,
    active_email: Option<&str>,
    last_auto_switch_at_secs: i64,
) -> Value {
    let active_lower = active_email
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase());
    let mut active_id = String::new();
    let mut rows = Vec::with_capacity(accounts.len());

    // 若已配置自定义中继/拖拽顺序，按该顺序优先排列账号，其余保持原序
    let mut ordered_accounts: Vec<&AccountRecord> = Vec::with_capacity(accounts.len());
    let mut placed_ids: HashSet<&str> = HashSet::new();
    for oid in &settings.auto_switch_order {
        if let Some(acc) = accounts.iter().find(|a| a.id == *oid) {
            if placed_ids.insert(acc.id.as_str()) {
                ordered_accounts.push(acc);
            }
        }
    }
    for acc in accounts {
        if placed_ids.insert(acc.id.as_str()) {
            ordered_accounts.push(acc);
        }
    }

    for acc in ordered_accounts {
        if active_id.is_empty() {
            if let Some(ref em) = active_lower {
                if acc.email.eq_ignore_ascii_case(em) {
                    active_id = acc.id.clone();
                }
            }
        }
        let proxy = acc
            .bound_proxy_id
            .as_deref()
            .and_then(|id| proxies.iter().find(|p| p.id == id));

        let (has_ide_issue, mut issue_badge, mut issue_summary, validation_url) =
            if let Some(q) = acc.quota.as_ref() {
                (
                    q.has_ide_issue(),
                    q.short_issue_badge().map(ToOwned::to_owned),
                    q.issue_summary(),
                    q.validation_url.clone(),
                )
            } else {
                (false, None, None, None)
            };

        let mut proxy_issue = false;
        if let Some(p) = proxy {
            if !p.enabled {
                proxy_issue = true;
                if issue_badge.is_none() {
                    issue_badge = Some("出口禁用".into());
                    issue_summary = Some(format!("绑定出口 {} 已禁用", p.name));
                }
            } else if p.hk_redirected == Some(true) {
                proxy_issue = true;
                if issue_badge.is_none() {
                    issue_badge = Some("出口送中".into());
                    issue_summary = Some(format!("绑定出口 {} 已送中 (google.com.hk)", p.name));
                }
            }
        } else {
            proxy_issue = true;
            if issue_badge.is_none() {
                issue_badge = Some("未绑出口".into());
                issue_summary = Some("该账号尚未绑定专属代理出口".into());
            }
        }

        let groups: Vec<Value> = acc
            .quota
            .as_ref()
            .map(|q| {
                q.quota_groups
                    .iter()
                    .map(|g| {
                        let buckets: Vec<Value> = g
                            .buckets
                            .iter()
                            .map(|b| {
                                let is_weekly = b.window.eq_ignore_ascii_case("weekly")
                                    || b.bucket_id.to_ascii_lowercase().contains("weekly");
                                json!({
                                    "bucketId": b.bucket_id,
                                    "window": if is_weekly { "weekly" } else { "5h" },
                                    "remainingFraction": b.remaining_fraction.clamp(0.0, 1.0),
                                    "resetTimeMs": parse_rfc3339_ms(&b.reset_time),
                                    "displayName": b.display_name,
                                })
                            })
                            .collect();
                        json!({
                            "displayName": if g.display_name.trim().is_empty() { "Quota" } else { g.display_name.trim() },
                            "description": g.description,
                            "buckets": buckets,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        let synced_at_ms = acc
            .quota
            .as_ref()
            .map(|q| q.fetched_at)
            .filter(|&ts| ts > 0)
            .map(|ts| ts * 1000);
        let last_used_at_ms = acc.last_used_at.filter(|&ts| ts > 0).map(|ts| ts * 1000);
        let display_name = acc
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| {
                acc.email
                    .split('@')
                    .next()
                    .unwrap_or(&acc.email)
                    .to_string()
            });

        // 优先展示用户在 IDE / 桌面端编辑的 notes 备注，为空时回退显示 cli_alias
        let effective_alias = if !acc.notes.trim().is_empty() {
            acc.notes.trim()
        } else {
            acc.cli_alias.trim()
        };
        let queue_pos = settings
            .auto_switch_order
            .iter()
            .position(|id| id == &acc.id)
            .map(|i| i + 1);

        rows.push(json!({
            "id": acc.id,
            "email": acc.email,
            "name": display_name,
            "alias": effective_alias,
            "cliAlias": acc.cli_alias.trim(),
            "queuePosition": queue_pos,
            "avatarUrl": "",
            "tier": tier_object(acc),
            "groups": groups,
            "syncedAtMs": synced_at_ms,
            "lastUsedAtMs": last_used_at_ms,
            "disabled": acc.disabled,
            "disabledReason": acc.disabled_reason,
            "hasCredential": true,
            "agSwitchManaged": true,
            "proxyId": proxy.map(|p| p.id.as_str()).unwrap_or(""),
            "proxyName": proxy.map(|p| p.name.as_str()).unwrap_or(""),
            "proxyPort": proxy.map(|p| p.effective_port()),
            "egressIp": proxy.and_then(|p| p.last_egress_ip.as_deref()).unwrap_or(""),
            "proxyEnabled": proxy.map(|p| p.enabled).unwrap_or(false),
            "hkRedirected": proxy.and_then(|p| p.hk_redirected),
            "hasIdeIssue": has_ide_issue,
            "proxyIssue": proxy_issue,
            "healthy": !(has_ide_issue || proxy_issue || acc.disabled),
            "switchBlocked": has_ide_issue || proxy_issue || acc.disabled,
            "issueBadge": issue_badge,
            "issueSummary": issue_summary,
            "validationUrl": validation_url,
        }));
    }

    json!({
        "ok": true,
        "agSwitchManaged": true,
        "activeId": active_id,
        "activeEmail": active_email.unwrap_or(""),
        "accounts": rows,
        "vaultSupported": true,
        "lastAutoSwitchAtMs": if last_auto_switch_at_secs > 0 { last_auto_switch_at_secs * 1000 } else { 0 },
        "autoSwitchAccount": settings.auto_switch_enabled,
        "autoSwitchQuotaGroup": settings.auto_switch_quota_group,
        "autoSwitchTriggerPct": settings.auto_switch_trigger_pct,
        "autoSwitchMode": settings.auto_switch_mode,
        "ideRouterPort": settings.ide_router_port,
    })
}

/// 将页面采集到的当前账号实时配额与资料合并写入 `AccountRecord`（零外网请求）。
pub fn apply_powertools_sync_active(acc: &mut AccountRecord, snapshot: &Value) -> bool {
    let mut changed = false;
    if acc.name.as_deref().map(str::trim).unwrap_or("").is_empty() {
        if let Some(name) = snapshot
            .get("name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            acc.name = Some(name.to_string());
            changed = true;
        }
    }

    let mut parsed_groups: Vec<QuotaGroup> = Vec::new();
    if let Some(arr) = snapshot.get("groups").and_then(|v| v.as_array()) {
        for g in arr {
            let display_name = g
                .get("displayName")
                .or_else(|| g.get("display_name"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let mut buckets = Vec::new();
            if let Some(bs) = g.get("buckets").and_then(|v| v.as_array()) {
                for b in bs {
                    let Some(frac) = b
                        .get("remainingFraction")
                        .or_else(|| b.get("remaining_fraction"))
                        .and_then(|v| v.as_f64())
                    else {
                        continue;
                    };
                    let window = b
                        .get("window")
                        .and_then(|v| v.as_str())
                        .unwrap_or("5h")
                        .to_string();
                    let bucket_id = b
                        .get("bucketId")
                        .or_else(|| b.get("bucket_id"))
                        .and_then(|v| v.as_str())
                        .unwrap_or(&window)
                        .to_string();
                    let reset_time = b
                        .get("resetTimeMs")
                        .and_then(|v| v.as_i64())
                        .and_then(DateTime::from_timestamp_millis)
                        .map(|dt| dt.to_rfc3339_opts(SecondsFormat::Secs, true))
                        .unwrap_or_default();
                    buckets.push(QuotaBucket {
                        bucket_id,
                        window,
                        remaining_fraction: frac.clamp(0.0, 1.0),
                        reset_time,
                        display_name: b
                            .get("displayName")
                            .and_then(|v| v.as_str())
                            .map(ToOwned::to_owned),
                    });
                }
            }
            if !buckets.is_empty() {
                let description = g
                    .get("description")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned);
                parsed_groups.push(QuotaGroup {
                    display_name,
                    description,
                    buckets,
                });
            }
        }
    }

    if !parsed_groups.is_empty() {
        let q = acc.quota.get_or_insert_with(QuotaSnapshot::default);
        // 若本次实时上报未携带 description，保留旧快照中同名分组的官方模型描述，防止冲掉 Gemini 4 清单
        for pg in &mut parsed_groups {
            if pg.description.is_none() {
                if let Some(old_desc) = q
                    .quota_groups
                    .iter()
                    .find(|og| og.display_name.eq_ignore_ascii_case(&pg.display_name))
                    .and_then(|og| og.description.clone())
                {
                    pg.description = Some(old_desc);
                }
            }
        }
        q.quota_groups = parsed_groups;
        q.fetched_at = Utc::now().timestamp();
        changed = true;
    }

    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::models::{BridgeMode, DeviceProfile, OAuthToken};

    #[test]
    fn powertools_accounts_payload_maps_proxy_and_quota() {
        let proxy = ProxyNode {
            id: "p1".into(),
            name: "demo-us".into(),
            local_port: 10901,
            upstream_url: "socks5://203.0.113.10:1080".into(),
            local_hop: None,
            prefer_ipv6_local_dns: false,
            nature: "US".into(),
            enabled: true,
            bridge_mode: BridgeMode::Managed,
            external_port: None,
            country_code: Some("US".into()),
            isp: None,
            external_relay: None,
            source: "manual".into(),
            last_egress_ip: Some("203.0.113.10".into()),
            last_latency_ms: Some(120),
            hk_redirected: Some(false),
            last_checked_at: None,
            last_error: None,
            notes: String::new(),
        };
        let acc = AccountRecord {
            id: "a1".into(),
            email: "pro@example.com".into(),
            name: Some("Pro".into()),
            token: OAuthToken::default(),
            bound_proxy_id: Some("p1".into()),
            browser_profile_dir: None,
            device_profile: DeviceProfile::generate(),
            quota: Some(QuotaSnapshot {
                subscription_tier: Some("PRO".into()),
                ..Default::default()
            }),
            disabled: false,
            disabled_reason: None,
            created_at: 1,
            last_used_at: None,
            notes: "主力".into(),
            cli_alias: String::new(),
        };
        let payload = build_powertools_accounts_payload(
            std::slice::from_ref(&acc),
            std::slice::from_ref(&proxy),
            &AppSettings::default(),
            Some("pro@example.com"),
            0,
        );
        assert_eq!(payload["ok"], true);
        assert_eq!(payload["activeId"], "a1");
        assert_eq!(payload["accounts"][0]["proxyName"], "demo-us");
        assert_eq!(payload["accounts"][0]["switchBlocked"], false);

        // 验证自定义顺序排序与 notes 优先于 cli_alias
        let mut acc1 = acc.clone();
        acc1.id = "a1".into();
        acc1.notes = "新备注".into();
        acc1.cli_alias = "old-cli".into();
        let mut acc2 = acc;
        acc2.id = "a2".into();
        acc2.email = "second@example.com".into();
        let mut s = AppSettings::default();
        s.auto_switch_order = vec!["a2".into(), "a1".into()];
        let ordered = build_powertools_accounts_payload(&[acc1, acc2], &[proxy], &s, None, 0);
        assert_eq!(ordered["accounts"][0]["id"], "a2");
        assert_eq!(ordered["accounts"][1]["id"], "a1");
        assert_eq!(ordered["accounts"][1]["alias"], "新备注");
    }

    #[test]
    fn file_context_rpc_open_with_list_and_attach_work() {
        let list = handle_file_rpc("file.openWithList", &json!({})).expect("openWithList");
        assert_eq!(list["ok"], true);
        let apps = list["apps"].as_array().expect("apps array");
        assert!(apps.iter().any(|a| a["id"] == "default" && a["kind"] == "system"));
        assert!(apps.iter().any(|a| a["id"] == "explorer" && a["icon"] == "explorer"));

        let tmp = std::env::temp_dir().join(format!("agy-attach-test-{}.txt", std::process::id()));
        fs::write(&tmp, "ok").expect("write temp file");
        let attached = handle_file_rpc(
            "file.attach",
            &json!({ "path": tmp.display().to_string(), "isDirectory": false }),
        )
        .expect("file.attach");
        assert_eq!(attached["ok"], true);
        assert_eq!(attached["mode"], "mention");
        assert_eq!(attached["kind"], "file");
        assert!(attached["uri"].as_str().unwrap().starts_with("file:///"));
        let _ = fs::remove_file(&tmp);

        let missing = handle_file_rpc(
            "file.attach",
            &json!({ "path": tmp.display().to_string() }),
        );
        assert!(missing.is_err());
    }

    #[test]
    fn cdp_exception_and_compat_error_are_detected() {
        let with_desc = json!({
            "result": { "type": "object", "subtype": "error" },
            "exceptionDetails": {
                "text": "Uncaught",
                "exception": {
                    "description": "Error: Antigravity compatibility: HC (missing); IC (missing)\n    at boot (<anonymous>:76:11)"
                }
            }
        });
        assert_eq!(
            extract_cdp_exception(&with_desc).as_deref(),
            Some("Error: Antigravity compatibility: HC (missing); IC (missing)")
        );

        let with_text_only = json!({
            "exceptionDetails": { "text": "SyntaxError: Unexpected token" }
        });
        assert_eq!(
            extract_cdp_exception(&with_text_only).as_deref(),
            Some("SyntaxError: Unexpected token")
        );

        let clean = json!({ "result": { "type": "undefined" } });
        assert!(extract_cdp_exception(&clean).is_none());

        let compat_probe_err = json!({
            "result": {
                "value": {
                    "pending": false,
                    "compatError": "Antigravity compatibility: HC (missing); IC (missing)"
                }
            }
        });
        let err = check_injection_probe_state(&compat_probe_err).unwrap_err();
        assert!(err.to_string().contains("Antigravity compatibility: HC (missing)"));

        let compat_probe_ok = json!({
            "result": {
                "value": {
                    "pending": false,
                    "compatError": ""
                }
            }
        });
        assert_eq!(check_injection_probe_state(&compat_probe_ok).unwrap(), false);
    }
}
