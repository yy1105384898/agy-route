use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Result, anyhow};
use async_channel::{Receiver, Sender};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{Mutex, RwLock, watch};

use crate::bridge::listener::{BridgeStatusSnapshot, IdeRouterSnapshot};
use crate::bridge::probe::{
    DEFAULT_PREFLIGHT_TIMEOUT_SECS, ProxyTarget, preflight_google_api_for_target,
    preflight_google_api_via_port, probe_node_via_bridge,
};
use crate::bridge::split::IdeSplitPolicy;
use crate::bridge::{
    BridgeManager, LocalProxyCandidate, detect_local_proxy_candidates, probe_hop_status,
};
use crate::core::autostart::{is_autostart_enabled, set_autostart};
use crate::core::autoswitch::{
    AutoSwitchCandidate, AutoSwitchStatus, merge_live_probe_into_account,
    probe_running_ide_readonly, rank_auto_switch_candidates_with_egress,
};
use crate::core::cli_shims::{
    clean_legacy_ps_profile_agy_wrapper, inspect_cli_shim_status, install_cli_shims,
    sync_cli_shims_if_installed, uninstall_cli_shims,
};
use crate::core::acp_config::{
    AcpConfigStatus, inspect_acp_config_status, install_acp_to_client_with_store,
    uninstall_acp_from_client_with_store,
};
use crate::core::acp_router::{list_live_acp_sessions, run_acp_self_test};
use crate::core::mcp_config::{
    McpConfigStatus, inspect_mcp_config_status, install_mcp_to_client, uninstall_mcp_from_client,
};
use crate::core::browser::{
    CamoufoxInstallProgress, create_oauth_profile_named, detect_camoufox,
    install_camoufox_from_github, launch_account_browser_for_target,
    launch_camoufox_profile_for_target, list_running_browser_profiles,
    sync_browser_profiles_from_registry,
};
use crate::core::discovery::{
    DetectedInstall, detect_antigravity, pick_executable_dialog, pick_folder_dialog,
};
use crate::core::fingerprint::restore_baseline;
use crate::core::gemini_bridge::{
    GeminiBridgeProbeReport, GeminiBridgeSnapshot, GeminiBridgeSupervisor, add_bridge_workspace,
    approve_pairing_code, detect_firefox_addon_dir, install_or_repair_components,
    probe_bridge_endpoint, remove_bridge_workspace,
};
use crate::core::mihomo::{
    MihomoSupervisor, collect_enabled_mihomo_egress_targets, delete_subscription_and_cleanup,
    disable_subscription_node_proxy, download_mihomo_kernel, enable_subscription_node_as_proxy,
    fetch_subscription_remote, pick_lowest_alive_backup, set_node_dialer_override,
};
use crate::core::mihomo_uri::parse_subscription_content;
use crate::core::importer::{
    commit_imported_accounts, detect_browser_registry, ensure_non_empty_import,
    extract_refresh_token_input, format_import_summary, import_from_browser_registry,
    import_proxies_from_text, import_single_refresh_token, parse_accounts_from_path_report,
    parse_accounts_from_text_report,
};
use crate::core::keyring_win::capture_current_keyring_account;
use crate::core::models::{
    AccountRecord, AppSettings, AppUpdateInfo, AppUpdateProgress, BridgeMode,
    BrowserRegistrySummary, CamoufoxStatus, DeviceProfile, GEMINI_WEB_APP_URL, HopStatus,
    MihomoStatusSnapshot, MihomoSubscription, OAuthToken, ProbeResult, ProxyNode, SwitchEvent,
    SwitchTarget,
};
use crate::core::updater::{
    check_for_update, download_update_installer, launch_installer_for_self_update,
};
use crate::core::oauth::{
    ensure_fresh_token_via_target, exchange_code_via_target, fetch_userinfo_via_target,
    prepare_oauth_flow, refresh_access_token_via_target,
};
use crate::core::ide_ui::{
    HostCallbacks, PowertoolsHostHandle, dispose_page_overlay_surfaces, spawn_powertools_host,
};
use crate::core::process::{
    IdeRuntimeStatus, close_desktop_processes, inspect_ide_runtime_for_settings,
    install_ide_shortcut, is_ide_shortcut_installed, launch_desktop_with_optional_proxy_args,
    remove_ide_shortcut,
};
use crate::core::quota::{
    BanProbeResult, StatusChangeAlert, detect_account_status_change,
    fetch_single_account_quota_light_via_target, fetch_single_account_quota_with_options,
    probe_single_account_ban_via_target, select_due_accounts_for_refresh,
};
use crate::core::storage::Store;
use crate::core::switcher::{
    HotReloadIdeRouteOutcome, SwitchOptions, SwitchOutcome, detect_active_system_state,
    perform_account_switch, resolve_account_http_target, resolve_account_query,
    resolve_bound_proxy, sync_ide_route_guarded_for_hot_reload, sync_ide_route_to_active_account,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetworkPresetKind {
    /// ① 内置Clash-家宽落地：开账号出口 + 前置走内置 Mihomo :11899 + 分流走前置 + 手动节点同步 :11899
    MihomoAllInOne,
    /// ② 直连-家宽落地：开账号出口 + 前置切直连 + 分流兜底切直连 + 清空手动节点跳板
    DirectEgress,
    /// ③ 本机Clash-家宽落地：开账号出口 + 前置走外部代理（如 127.0.0.1:7890）+ 分流走前置 + 手动节点同步外部代理
    ClashPlusEgress,
    /// ④ 仅走内置Clash：关账号出口停 :109XX + 前置切内置 Mihomo :11899 + 保留现存分流走内置前置
    MihomoOnly,
    /// ⑤ 仅走本机Clash：关账号出口停 :109XX + 前置切外部代理（如 127.0.0.1:7890）+ 保留现存分流走本机 Clash
    ClashOnly,
}

/// 「选择账号出口节点」弹窗的改绑作用范围。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccountEgressRebindScope {
    /// 仅改绑当前活跃账号
    ActiveOnly,
    /// 改绑当前账号以及与它共用同一旧出口的全部账号
    SameProxyAccounts,
    /// 改绑全部启用账号至目标节点
    AllAccounts,
}

/// GUI 发往独立 Tokio 后台线程的命令。
#[derive(Debug)]
pub enum BackendCmd {
    LoadAll,
    SyncBridges,
    RefreshLiveTelemetry,
    SyncBrowserRegistry {
        mode: BridgeMode,
    },
    ToggleProxyBridgeMode {
        proxy_id: String,
        mode: BridgeMode,
    },
    SaveSettings(AppSettings),
    /// 轻量持久化账号隐私一键遮蔽状态（避免触发 shims/路由重刷或覆盖 UI Toast）
    SetPrivacyMask(bool),
    /// 一键开启或关闭账号代理出口（关闭时立即停止 :109XX 节点桥接并热切换 :18921 走前置代理与现存分流规则）
    SetProxyEgressEnabled(bool),
    UpsertProxy(ProxyNode),
    /// 一键基于本机代理（Clash / FlClash / v2rayN / Xray 等）创建或复用托管代理桥接节点，降低无独立 IP 用户的上手门槛
    CreateLocalProxyNode {
        addr: Option<String>,
        bind_unbound_accounts: bool,
    },
    DeleteProxy(String),
    ProbeProxy(String),
    ImportProxiesText(String),
    BindAccountProxy {
        account_id: String,
        proxy_id: Option<String>,
    },
    /// 一键解绑指定代理节点上已停用或 TOS 永久封禁的失效账号（仅解绑出口，不删除账号）
    UnbindDeadAccountsOnProxy(String),
    DeleteAccount(String),
    ToggleAccountDisabled {
        account_id: String,
        disabled: bool,
    },
    ToggleAccountStarred {
        account_id: String,
        starred: bool,
    },
    UpdateAccountNotes {
        account_id: String,
        notes: String,
    },
    UpdateAccountCliAlias {
        account_id: String,
        alias: String,
    },
    InstallCliShims,
    UninstallCliShims,
    InstallCliStatusline,
    UninstallCliStatusline,
    CompleteOnboarding(OnboardingOptions),
    SkipOnboarding,
    CleanLegacyPsProfile,
    InstallMcpClient(String),
    UninstallMcpClient(String),
    InstallAcpClient(String),
    UninstallAcpClient(String),
    RunAcpSelfTest(Option<String>),
    RegenerateFingerprint(String),
    RefreshSingleQuota(String),
    /// 后台错峰巡检刷新（force_all=true 时无视周期全量错峰刷新符合范围的账号）
    RefreshAllDueQuotas {
        force_all: bool,
    },
    ProbeSingleBan(String),
    SwitchAccount {
        account_id: String,
        opts: SwitchOptions,
    },
    /// 一键按当前激活账号绑定的出口免 TUN 启动 Antigravity（经 18921 动态路由）
    LaunchIdeWithActiveRoute,
    /// 一键托管重启：关闭未经免 TUN 启动的 Antigravity 进程，并经 18921 隔离路由重新拉起
    TakeoverRunningIde,
    /// 重新扫描本机 Antigravity 安装路径、托管状态与本机代理端口
    DetectEnvironment,
    /// 弹出系统原生文件选择框选取客户端路径（"antigravity" | "agy" | "camoufox"）并立即保存
    PickExecutablePath {
        target: String,
    },
    /// 一键打开 PowerShell 执行 Google 官方脚本安装 `agy` 终端 CLI（自动注入所选前置代理跳板）
    InstallAgyCli {
        proxy_addr: Option<String>,
    },
    /// 实时测通用户输入的本地前置代理端口连通性与延迟
    ProbeLocalHop {
        addr: String,
    },
    /// 一键智能接力切换至最佳下一 Pro 号（同步切换 18921 出口并重启 Antigravity）
    SwitchToBestNextIde,
    /// 取消当前正在进行的自动换号 5 秒倒计时
    CancelPendingAutoSwitch,
    /// 安装 / 更新桌面「Antigravity (免TUN)」无黑框直启快捷方式
    InstallIdeShortcut,
    RemoveIdeShortcut,
    /// 开启或关闭 Windows 开机自启（静默驻留托盘 `--minimized`）
    SetAutostart(bool),
    StartOAuth {
        proxy_id: String,
        client_key: Option<String>,
        /// 若为已有账号重新授权，传入该账号 ID 以便自动复用其已绑定的隔离浏览器 Profile 目录。
        reauth_account_id: Option<String>,
    },
    /// 在隔离浏览器（Camoufox）中打开本次 OAuth 授权链接，并自动沉淀该 Profile 绑定到新账号
    OpenOAuthInBrowser {
        proxy_id: String,
        local_port: u16,
        auth_url: String,
    },
    /// 纯 Refresh Token 直录：经所选出口换取 access_token、自动反查邮箱、绑定出口并拉取配额（无需浏览器）
    ImportRefreshTokenViaProxy {
        proxy_id: String,
        raw_input: String,
    },
    CancelOAuth,
    /// 从浏览器台账（registry.json）按邮箱与 Gmail 点号归一化批量认领存量 Camoufox Profile
    SyncBrowserProfiles,
    /// 一键在线下载并安装官方最新 Camoufox Windows 独立内核至 `<data_dir>/camoufox/`
    InstallCamoufox {
        /// 可选显式下载代理（如首次初始化向导中刚选择、尚未落盘的前置跳板）；None 时沿用 settings.default_local_hop
        proxy_addr: Option<String>,
    },
    /// 手动绑定或解绑单个账号的 Camoufox Profile 目录
    BindAccountBrowserProfile {
        account_id: String,
        profile_dir: Option<String>,
    },
    /// 同出口隔离浏览器打开账号窗口（可选目标 URL，如申诉页）
    OpenAccountBrowser {
        account_id: String,
        url: Option<String>,
    },
    /// 一键过验证：先经专属桥接刷新最新未过期验证链接，再用同出口 Camoufox 直接打开
    VerifyAccountInBrowser(String),
    ImportAccountsPath(PathBuf),
    ImportAccountsText(String),
    ExportAccountsToFile {
        account_ids: Vec<String>,
        format: crate::core::importer::ExportCredentialFormat,
    },
    ExportSyncBundle {
        passphrase: String,
        with_browser_profiles: bool,
    },
    ImportSyncBundle {
        passphrase: String,
        replace: bool,
        sync_local_hop: bool,
    },
    CaptureSystemKeyring,
    ImportSingleToken {
        email: String,
        refresh_token: String,
        proxy_id: Option<String>,
    },
    RestoreBaseline,
    StartGeminiBridgeTunnel,
    StopGeminiBridgeTunnel,
    ProbeGeminiBridgeEndpoint,
    InstallOrRepairGeminiBridge,
    ApproveGeminiBridgeCode(String),
    AddGeminiBridgeWorkspace {
        path: Option<String>,
        make_default: bool,
    },
    RemoveGeminiBridgeWorkspace(String),
    OpenAccountGeminiBridgeWeb(String),
    /// 内嵌受管 Mihomo 内核：下载官方稳定版二进制至 `<data_dir>/mihomo/`
    DownloadMihomoKernel,
    /// 一键从 GitHub 官方 SagerNet/sing-box 下载当前平台稳定版内核
    DownloadSingboxKernel,
    /// 手动选择本地 sing-box 可执行文件路径
    PickSingboxExecutable,
    /// 一键切换内嵌代理内核引擎（"mihomo" / "singbox"），自动停旧核拉新核并保持节点绑定与全局前置不变
    SetProxyKernelEngine(String),
    /// 编辑已有订阅的名称与可选新订阅链接（仅改名秒保存；填入新链接则自动重拉并保留既有绑定）
    UpdateMihomoSubscriptionMeta {
        sub_id: String,
        name: String,
        new_url: Option<String>,
    },
    /// 启动或热重载受管 Mihomo 内核（force_run=true 时即使暂无启用节点也启动便于测速）
    SyncMihomoKernel {
        force_run: bool,
    },
    /// 手动停止受管 Mihomo 内核子进程
    StopMihomoKernel,
    /// 新增订阅（支持远程 URL 或粘贴 YAML/分享链接）
    AddMihomoSubscription {
        name: String,
        url: String,
        raw_content: String,
    },
    /// 刷新指定远程订阅（保留已启用节点的 ProxyNode ID、端口映射与账号绑定）
    RefreshMihomoSubscription(String),
    /// 删除订阅并清理该订阅派生的代理节点
    DeleteMihomoSubscription(String),
    /// 将订阅内指定节点启用为标准账号出口 ProxyNode
    EnableMihomoNodeAsProxy {
        sub_id: String,
        node_name: String,
    },
    /// 移出由订阅节点派生的账号出口 ProxyNode
    DisableMihomoNodeProxy {
        sub_id: String,
        node_name: String,
    },
    /// 设置或清除订阅节点的链式前置中转（`dialer-proxy`）
    SetMihomoNodeDialer {
        sub_id: String,
        node_name: String,
        dialer: Option<String>,
    },
    /// 对订阅下全部节点并发测速（Mihomo REST API）
    TestMihomoSubscriptionDelays(String),
    /// 对指定的 Mihomo 订阅节点列表 `(sub_id, node_name)` 并发测速（列表为空时测全部订阅节点）
    TestMihomoNodesDelays(Vec<(String, String)>),
    /// 将订阅内指定节点设为「内置 Mihomo 前置跳板」(:11899)，并闭环切入前置代理、自动迁移残留旧跳板
    SetMihomoHopNode {
        sub_id: String,
        node_name: String,
    },
    /// 清除「内置 Mihomo 前置跳板」绑定（若当前正使用 :11899 则安全回退本机直连）
    ClearMihomoHopNode,
    /// 顶栏前置来源一键闭环切换（"" = 本机直连，"127.0.0.1:11899" = 内置 Mihomo，其它 = 外部 Clash 等），
    /// 同步联动出站分流兜底策略与手动节点残留 `local_hop`，并按需启停内嵌 Mihomo
    SwitchLocalHopMode {
        addr: String,
        sync_manual_nodes: bool,
    },
    /// 一键应用网络场景预设（原子化同步 proxy_egress_enabled / default_local_hop / ide_split_fallback / 手动节点跳板与 Mihomo）
    ApplyNetworkPreset {
        preset: NetworkPresetKind,
        external_addr: Option<String>,
    },
    /// 将单个手动代理节点的 local_hop 一键对齐到当前全局前置设置
    AlignProxyHopToGlobal {
        proxy_id: String,
    },
    /// 开关「前置离线自动接管」（本机 Clash 退出后自动切入内置 Mihomo 或直连）
    SetAutoHopFailover(bool),
    /// 开关或调整「内置全局前置定期测活」及间隔秒数
    SetMihomoHopHealthCheck {
        enabled: bool,
        interval_secs: Option<u64>,
    },
    /// 立即执行一次内置全局前置测活（挂了立刻切最低延迟已加出口，主节点恢复则立刻切回）
    TriggerMihomoHopHealthCheckNow,
    /// 手动清除故障暂切状态，立即切回用户设定的手动主全局前置
    RestorePrimaryMihomoHop,
    /// 后台静默刷新订阅节点延迟（用于启动/切入「订阅内核」面板时自动测速并落盘，不弹提示）
    SilentRefreshMihomoDelays {
        sub_id: Option<String>,
        only_enabled: bool,
    },
    /// 从弹窗选定全局前置节点并一步到位应用（enable_egress = Some(true) 时同步开启账号出口即切入「内置免 Clash」）
    SetMihomoHopNodeAndApply {
        sub_id: String,
        node_name: String,
        enable_egress: Option<bool>,
    },
    /// 从「选择账号出口节点」弹窗改绑当前/同源/全部账号到指定出口节点，
    /// 自动确保节点启用、手动节点跳板对齐当前全局前置并即时热刷新 :18921 路由
    RebindAccountEgress {
        account_id: Option<String>,
        target_proxy_id: String,
        scope: AccountEgressRebindScope,
        cleanup_redundant_mihomo_proxy_id: Option<String>,
    },
    /// 一键将全部启用账号轮询均匀分配到可用手动家宽节点并即时热刷新 :18921 路由
    DistributeAccountsAcrossManualProxies {
        cleanup_redundant_mihomo_proxy_id: Option<String>,
    },
    /// 联网检查软件更新（manual=true 时无论有无新版均给出反馈）
    CheckAppUpdate {
        manual: bool,
    },
    /// 下载并原地覆盖安装已发现的新版本安装包
    DownloadAndInstallUpdate(AppUpdateInfo),
    Shutdown,
}

#[derive(Clone, Debug, Default)]
pub struct OnboardingOptions {
    pub default_local_hop: String,
    pub create_local_proxy: bool,
    pub install_shortcut: bool,
    pub enable_autostart: bool,
    pub install_cli_shims: bool,
    pub enable_cli_statusline: bool,
    pub capture_keyring: bool,
}

#[derive(Clone, Debug)]
pub struct FullStateSnapshot {
    pub accounts: Vec<AccountRecord>,
    pub proxies: Vec<ProxyNode>,
    pub bridges: Vec<BridgeStatusSnapshot>,
    pub ide_router: IdeRouterSnapshot,
    pub auto_switch: AutoSwitchStatus,
    pub recommended_next: Option<AutoSwitchCandidate>,
    pub ide_shortcut_installed: bool,
    pub autostart_enabled: bool,
    pub cli_shims: crate::core::models::CliShimStatus,
    pub cli_statusline: crate::core::cli_statusline::StatuslineConfigStatus,
    pub mcp_config: McpConfigStatus,
    pub acp_config: AcpConfigStatus,
    pub acp_live_sessions: Vec<crate::core::models::AcpLiveSessionSnapshot>,
    pub hop_status: HopStatus,
    pub browser_registry: BrowserRegistrySummary,
    pub camoufox: CamoufoxStatus,
    pub gemini_bridge: GeminiBridgeSnapshot,
    pub mihomo: MihomoStatusSnapshot,
    pub running_browser_profiles: HashSet<String>,
    pub detected_antigravity: DetectedInstall,
    pub detected_agy_cli: Option<String>,
    pub ide_runtime: IdeRuntimeStatus,
    pub detected_local_hops: Vec<LocalProxyCandidate>,
    pub events: Vec<SwitchEvent>,
    pub settings: AppSettings,
    pub active_keyring_email: Option<String>,
    pub active_agy_installation_id: Option<String>,
}

/// 独立 Tokio 后台线程回推给 GPUI 界面的事件。
#[derive(Clone, Debug)]
pub enum BackendEvent {
    StateLoaded(Box<FullStateSnapshot>),
    TelemetryUpdated {
        bridges: Vec<BridgeStatusSnapshot>,
        ide_router: IdeRouterSnapshot,
        auto_switch: AutoSwitchStatus,
        hop_status: HopStatus,
        browser_registry: BrowserRegistrySummary,
        ide_runtime: IdeRuntimeStatus,
        running_browser_profiles: HashSet<String>,
        acp_live_sessions: Vec<crate::core::models::AcpLiveSessionSnapshot>,
        gemini_bridge: GeminiBridgeSnapshot,
        mihomo: MihomoStatusSnapshot,
    },
    AcpSelfTestDone(crate::core::models::AcpSelfTestReport),
    GeminiBridgeProbeDone(GeminiBridgeProbeReport),
    SyncBundleFinished,
    CamoufoxInstallProgress(CamoufoxInstallProgress),
    ProxyProbed(ProbeResult),
    OAuthReady {
        proxy_id: String,
        local_port: u16,
        auth_url: String,
    },
    OAuthProgress(String),
    OAuthFinished(Result<String, String>),
    SwitchCompleted(Result<SwitchOutcome, String>),
    ToastOk(String),
    ToastErr(String),
    ShowMainWindow,
    /// 通知前端弹出「选择全局前置节点」居中弹窗（如后台自动接管时已自动兜底并邀用户确认/改选）
    PromptPickMihomoHop {
        reason: String,
        enable_egress_after_pick: Option<bool>,
    },
    /// 通知前端弹出「选择账号出口节点」居中弹窗（如切至开启出口模式但当前账号未绑家宽或与全局前置重复）
    PromptPickAccountEgress {
        reason: String,
    },
    /// 联网检查更新结果（第 2 个布尔值表示是否用户手动触发）
    UpdateChecked(Result<AppUpdateInfo, String>, bool),
    /// 更新安装包下载/校验实时进度
    UpdateProgress(AppUpdateProgress),
    /// 安装程序已拉起，通知主窗口优雅退出让安装程序覆盖文件
    RequestAppExit,
    /// 内嵌 Mihomo 测速任务结束（无论成功失败均通知前端复位测速中状态）
    MihomoDelayTestFinished,
}

#[derive(Clone)]
pub struct BackendHandle {
    pub cmd_tx: Sender<BackendCmd>,
    pub evt_rx: Receiver<BackendEvent>,
}

impl BackendHandle {
    pub fn send(&self, cmd: BackendCmd) {
        let _ = self.cmd_tx.send_blocking(cmd);
    }

    /// 启动独立 OS 线程承载 Tokio Runtime，不触碰 GPUI 自身 executor。
    pub fn spawn(store: Store) -> Self {
        let (cmd_tx, cmd_rx) = async_channel::unbounded::<BackendCmd>();
        let (evt_tx, evt_rx) = async_channel::unbounded::<BackendEvent>();

        std::thread::Builder::new()
            .name("agy-route-runtime".into())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                    .expect("failed to build tokio runtime");
                rt.block_on(run_backend_loop(store, cmd_rx, evt_tx));
            })
            .expect("failed to spawn backend thread");

        Self { cmd_tx, evt_rx }
    }
}

struct AutoSwitchRuntime {
    status: RwLock<AutoSwitchStatus>,
    /// 取消或 snooze 到某个时间戳，防止反复触发
    snoozed_until: Mutex<i64>,
    last_auto_switch_at: Arc<Mutex<i64>>,
    cancel_countdown_tx: Mutex<Option<watch::Sender<bool>>>,
    /// 全局串行切号互斥锁（避免手动切号、自动换号、控制 API 并发打架）
    switch_lock: Arc<Mutex<()>>,
    /// 受管 Gemini Bridge 本地服务与 Cloudflare 隧道守护控制器
    gemini_bridge: GeminiBridgeSupervisor,
    /// 内嵌受管 Mihomo (Clash Meta) 内核守护控制器
    mihomo: MihomoSupervisor,
}

impl AutoSwitchRuntime {
    fn new(settings: &AppSettings) -> Self {
        Self {
            status: RwLock::new(AutoSwitchStatus {
                enabled: settings.auto_switch_enabled,
                quota_group: settings.auto_switch_quota_group.clone(),
                trigger_pct: settings.auto_switch_trigger_pct,
                mode: settings.auto_switch_mode.clone(),
                ..Default::default()
            }),
            snoozed_until: Mutex::new(0),
            last_auto_switch_at: Arc::new(Mutex::new(0)),
            cancel_countdown_tx: Mutex::new(None),
            switch_lock: Arc::new(Mutex::new(())),
            gemini_bridge: GeminiBridgeSupervisor::new(),
            mihomo: MihomoSupervisor::new(),
        }
    }

    async fn snapshot(&self, settings: &AppSettings) -> AutoSwitchStatus {
        let mut s = self.status.read().await.clone();
        s.enabled = settings.auto_switch_enabled;
        s.quota_group = settings.auto_switch_quota_group.clone();
        s.trigger_pct = settings.auto_switch_trigger_pct;
        s.mode = settings.auto_switch_mode.clone();
        let last = *self.last_auto_switch_at.lock().await;
        s.last_auto_switch_at = if last > 0 { Some(last) } else { None };
        s
    }

    async fn cancel_pending(&self) {
        if let Some(tx) = self.cancel_countdown_tx.lock().await.take() {
            let _ = tx.send(true);
        }
        *self.snoozed_until.lock().await = chrono::Utc::now().timestamp() + 180;
        let mut st = self.status.write().await;
        st.pending_target_email = None;
        st.pending_target_alias = None;
        st.pending_target_proxy = None;
        st.countdown_secs_remaining = None;
        st.idle_grace_remaining_secs = None;
        st.notify_target_id = None;
        st.notify_target_email = None;
        st.notify_target_alias = None;
        st.last_message = Some("已取消本次自动换号，3 分钟内暂停再次提醒".into());
    }
}

/// 冷启动自愈：
/// 1. 老用户数据库里已有账号或代理节点时，自动将 `onboarding_completed` 置为 true，绝不重复弹窗打扰；
/// 2. 仅对用户**已启用**的 4 类外部落点（开机自启、桌面免 TUN 快捷方式、`shims`、`agy statusLine`），
///    若检测到可执行文件路径变更（如便携文件夹搬家或覆盖升级），自动静默重签至当前最新路径。
fn heal_deployed_paths_on_startup(store: &Store, mut settings: AppSettings) -> AppSettings {
    let accounts = store.list_accounts().unwrap_or_default();
    let proxies = store.list_proxies().unwrap_or_default();

    if !settings.onboarding_completed && (!accounts.is_empty() || !proxies.is_empty()) {
        settings.onboarding_completed = true;
        let _ = store.save_settings(&settings);
    }

    // 1. 开机自启注册表路径自愈
    let auto_st = crate::core::autostart::autostart_status();
    if auto_st.enabled && !auto_st.path_matches {
        if let Err(e) = set_autostart(true) {
            tracing::warn!("自愈开机自启路径失败: {e}");
        } else {
            tracing::info!("已静默校准开机自启路径至当前可执行文件");
        }
    }

    // 2. 桌面免 TUN 快捷方式路径自愈
    if crate::core::process::heal_ide_shortcut_if_stale(&settings) {
        tracing::info!("已静默校准桌面「Antigravity 启动器」快捷方式至当前可执行文件");
    }

    // 3. agyr / agy-route-cli 终端 shims 路径自愈
    sync_cli_shims_if_installed(store.data_dir(), &accounts, settings.cli_override_agy);

    // 4. agy CLI 原生 statusLine 命令路径自愈（仅校准属于 agy-route-cli 或旧版 agy-switch-cli 的命令，绝不覆盖用户自定义脚本）
    if let Ok(sl) = crate::core::cli_statusline::inspect_statusline_config() {
        if sl.enabled && !sl.points_to_current_cli {
            let is_ours = sl
                .command
                .as_deref()
                .map(|c| {
                    let low = c.to_ascii_lowercase();
                    (low.contains("agy-route-cli") || low.contains("agy-switch-cli"))
                        && low.contains("statusline")
                })
                .unwrap_or(false);
            if is_ours {
                if let Err(e) =
                    crate::core::cli_statusline::install_statusline_config(sl.stack_with_default)
                {
                    tracing::warn!("自愈 agy CLI statusLine 路径失败: {e}");
                } else {
                    tracing::info!("已静默校准 agy CLI statusLine 路径至当前可执行文件");
                }
            }
        }
    }

    settings
}

async fn collect_snapshot(
    store: &Store,
    bridge: &BridgeManager,
    auto_rt: &Arc<AutoSwitchRuntime>,
) -> Result<FullStateSnapshot> {
    let settings = store.load_settings()?;
    let accounts = store.list_accounts()?;
    let proxies = store.list_proxies()?;
    let bridges = bridge.status_snapshots_for(&proxies).await;
    let ide_router = bridge.ide_router_snapshot(settings.ide_router_port).await;
    let auto_switch = auto_rt.snapshot(&settings).await;
    let hop_status = probe_hop_status(&settings.default_local_hop).await;
    let detected_local_hops = detect_local_proxy_candidates().await;
    let reg_raw = settings.browser_registry_path.trim().to_string();
    let settings_for_detect = settings.clone();
    let (
        browser_registry,
        detected_antigravity,
        detected_agy_cli,
        ide_runtime,
        running_browser_profiles,
    ) = tokio::task::spawn_blocking(move || {
        let reg = if reg_raw.is_empty() {
            BrowserRegistrySummary::default()
        } else {
            detect_browser_registry(&PathBuf::from(&reg_raw))
        };
        let detected = detect_antigravity(SwitchTarget::Classic, &settings_for_detect);
        let agy_cli = crate::core::process::detect_agy_cli_path(&settings_for_detect)
            .map(|p| p.display().to_string());
        let runtime = inspect_ide_runtime_for_settings(SwitchTarget::Classic, &settings_for_detect);
        let running_profiles = list_running_browser_profiles();
        (reg, detected, agy_cli, runtime, running_profiles)
    })
    .await
    .unwrap_or_default();
    let camoufox = detect_camoufox(&settings, store.data_dir());
    let gemini_bridge = auto_rt.gemini_bridge.snapshot(store.data_dir()).await;
    let mihomo = auto_rt.mihomo.snapshot(store, &settings).await;
    let events = store.list_switch_events(120)?;
    let (active_keyring_email, active_agy_installation_id) = detect_active_system_state(&settings);
    let recommended_next = rank_auto_switch_candidates_with_egress(
        &accounts,
        &proxies,
        None,
        active_keyring_email.as_deref(),
        "",
        auto_switch.active_model.as_deref().unwrap_or(""),
        &settings.auto_switch_quota_group,
        settings.auto_switch_min_pct,
        settings.auto_switch_trigger_pct,
        &settings.auto_switch_order,
        settings.auto_switch_fallback_pool,
        settings.proxy_egress_enabled,
        &settings.default_local_hop,
        chrono::Utc::now().timestamp(),
    )
    .into_iter()
    .next();
    let ide_shortcut_installed = is_ide_shortcut_installed();
    let autostart_enabled = is_autostart_enabled();
    let cli_shims = inspect_cli_shim_status(store.data_dir(), settings.cli_override_agy);
    let cli_statusline = crate::core::cli_statusline::inspect_statusline_config().unwrap_or_default();
    let mcp_config = inspect_mcp_config_status();
    let acp_config = inspect_acp_config_status(&settings);
    let acp_live_sessions = list_live_acp_sessions(store.data_dir());

    Ok(FullStateSnapshot {
        accounts,
        proxies,
        bridges,
        ide_router,
        auto_switch,
        recommended_next,
        ide_shortcut_installed,
        autostart_enabled,
        cli_shims,
        cli_statusline,
        mcp_config,
        acp_config,
        acp_live_sessions,
        hop_status,
        browser_registry,
        camoufox,
        gemini_bridge,
        mihomo,
        running_browser_profiles,
        detected_antigravity,
        detected_agy_cli,
        ide_runtime,
        detected_local_hops,
        events,
        settings,
        active_keyring_email,
        active_agy_installation_id,
    })
}

async fn emit_state(
    store: &Store,
    bridge: &BridgeManager,
    auto_rt: &Arc<AutoSwitchRuntime>,
    evt_tx: &Sender<BackendEvent>,
) {
    if let Ok(snap) = collect_snapshot(store, bridge, auto_rt).await {
        let _ = evt_tx.send(BackendEvent::StateLoaded(Box::new(snap))).await;
    }
}

/// 在启动或托管重启 Antigravity 之前，经动态路由端口执行端到端 Google API TLS 预检（Fail-Closed）。
/// 预检失败时回写代理节点 `last_error` 与 `last_checked_at`，并保留当前运行中的窗口不关停。
async fn preflight_active_ide_route(
    store: &Store,
    acc: &AccountRecord,
    proxy: &ProxyNode,
    router_port: u16,
    action_label: &str,
) -> Result<u64> {
    let checked_at = chrono::Utc::now().timestamp();
    match preflight_google_api_via_port(router_port, DEFAULT_PREFLIGHT_TIMEOUT_SECS).await {
        Ok(latency_ms) => {
            let _ = store.update_proxy_preflight_status(
                &proxy.id,
                Some(latency_ms),
                None,
                checked_at,
            );
            Ok(latency_ms)
        }
        Err(e) => {
            let node_err = format!("Google API 预检失败: {e}");
            let _ = store.update_proxy_preflight_status(
                &proxy.id,
                None,
                Some(&node_err),
                checked_at,
            );
            anyhow::bail!(
                "已中止{action_label}（保留当前运行窗口）：账号 {} 绑定的出口「{}」(:{} · 动态路由 :{}) 无法连通 Google API（{e}）。请在代理工具切换可用节点，或在「代理桥」页更换健康出口后重试",
                acc.email,
                proxy.name,
                proxy.effective_port(),
                router_port
            );
        }
    }
}

async fn launch_ide_with_active_route_inner(
    store: &Store,
    bridge: &BridgeManager,
    extra_args: &[String],
) -> Result<String> {
    let settings = store.load_settings()?;
    if !settings.proxy_egress_enabled {
        bridge
            .set_ide_split_policy(IdeSplitPolicy::from_settings(&settings))
            .await;
        bridge.clear_ide_route().await;
        let http_target = ProxyTarget::from_hop_setting(&settings.default_local_hop);
        preflight_google_api_for_target(&http_target, DEFAULT_PREFLIGHT_TIMEOUT_SECS)
            .await
            .map_err(|e| {
                anyhow!(
                    "已中止启动 Antigravity：经 {} 无法连通 Google API（{e}）。请检查前置代理或网络后重试",
                    http_target.display_label()
                )
            })?;
        let launch_port = if !settings.default_local_hop.trim().is_empty() {
            Some(
                bridge
                    .ensure_ide_router_running(settings.ide_router_port)
                    .await?,
            )
        } else {
            None
        };
        let settings_for_inspect = settings.clone();
        let runtime = tokio::task::spawn_blocking(move || {
            inspect_ide_runtime_for_settings(SwitchTarget::Classic, &settings_for_inspect)
        })
        .await
        .map_err(|e| anyhow!("检测运行中 IDE 状态异常: {e}"))?;
        let mut closed_unmanaged = 0usize;
        if runtime.running && !runtime.managed {
            closed_unmanaged = tokio::task::spawn_blocking(|| {
                close_desktop_processes(SwitchTarget::Classic, 15)
            })
            .await
            .map_err(|e| anyhow!("关闭未托管 Antigravity 进程任务异常: {e}"))??;
        }
        let exe = launch_desktop_with_optional_proxy_args(
            SwitchTarget::Classic,
            launch_port,
            &settings,
            extra_args,
        )?;
        let closed_note = if closed_unmanaged > 0 {
            format!(" · 已先接管关闭 {closed_unmanaged} 个旧进程")
        } else {
            String::new()
        };
        let route_desc = match launch_port {
            Some(rp) => format!("分流 127.0.0.1:{rp} -> {}", http_target.display_label()),
            None => "本机直连（无工具代理）".to_string(),
        };
        return Ok(format!(
            "已启动 {}（代理出口已关闭 · {route_desc}）{closed_note}",
            exe.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("Antigravity"),
        ));
    }

    let Some((acc, proxy, router_port)) = sync_ide_route_to_active_account(store, bridge).await?
    else {
        anyhow::bail!(
            "当前系统 Keyring 账号未收录或尚未绑定有效出口，已阻止直连启动（Fail-Closed）。请先在 agy-route 中为账号绑定出口并切号"
        );
    };
    // 确保 External 外部桥接端口在线（Managed 已由 18921 直拨上游无需额外端口）
    if proxy.bridge_mode == BridgeMode::External {
        bridge.ensure_node_running(&proxy).await?;
    }
    // Fail-Closed 出口健康门禁：启动前确认 :18921 -> 账号出口 -> Google API TLS 握手畅通（预检失败前绝不误杀旧进程）
    preflight_active_ide_route(store, &acc, &proxy, router_port, "启动 Antigravity").await?;
    // 单实例锁护栏：若本机已有未托管运行的 Antigravity 实例，Electron 会静默吞掉新传入的
    // `--proxy-server` 与 `--host-resolver-rules` 参数导致裸连。先执行受控冷关（失败即 Fail-Closed 中止）。
    let settings_for_inspect = settings.clone();
    let runtime = tokio::task::spawn_blocking(move || {
        inspect_ide_runtime_for_settings(SwitchTarget::Classic, &settings_for_inspect)
    })
    .await
    .map_err(|e| anyhow!("检测运行中 IDE 状态异常: {e}"))?;
    let mut closed_unmanaged = 0usize;
    if runtime.running && !runtime.managed {
        closed_unmanaged = tokio::task::spawn_blocking(|| {
            close_desktop_processes(SwitchTarget::Classic, 15)
        })
        .await
        .map_err(|e| anyhow!("关闭未托管 Antigravity 进程任务异常: {e}"))??;
    }
    let exe = launch_desktop_with_optional_proxy_args(
        SwitchTarget::Classic,
        Some(router_port),
        &settings,
        extra_args,
    )?;
    let closed_note = if closed_unmanaged > 0 {
        format!(" · 已先接管关闭 {closed_unmanaged} 个未托管旧进程")
    } else {
        String::new()
    };
    Ok(format!(
        "已按独立路由拉起 {} · 当前号 {} -> 127.0.0.1:{router_port} ({}){}",
        exe.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("Antigravity"),
        acc.email,
        proxy.name,
        closed_note
    ))
}

async fn takeover_running_ide_inner(
    store: &Store,
    bridge: &BridgeManager,
    auto_rt: &Arc<AutoSwitchRuntime>,
) -> Result<String> {
    let _guard = auto_rt.switch_lock.lock().await;
    let settings = store.load_settings()?;
    if !settings.proxy_egress_enabled {
        bridge
            .set_ide_split_policy(IdeSplitPolicy::from_settings(&settings))
            .await;
        bridge.clear_ide_route().await;
        let http_target = ProxyTarget::from_hop_setting(&settings.default_local_hop);
        preflight_google_api_for_target(&http_target, DEFAULT_PREFLIGHT_TIMEOUT_SECS)
            .await
            .map_err(|e| {
                anyhow!(
                    "已中止托管重启 Antigravity（保留当前窗口）：经 {} 无法连通 Google API（{e}）",
                    http_target.display_label()
                )
            })?;
        let launch_port = if !settings.default_local_hop.trim().is_empty() {
            Some(
                bridge
                    .ensure_ide_router_running(settings.ide_router_port)
                    .await?,
            )
        } else {
            None
        };
        let closed = tokio::task::spawn_blocking(|| close_desktop_processes(SwitchTarget::Classic, 15))
            .await
            .map_err(|e| anyhow!("托管重启任务异常: {e}"))??;
        let exe = launch_desktop_with_optional_proxy_args(
            SwitchTarget::Classic,
            launch_port,
            &settings,
            &[],
        )?;
        let route_desc = match launch_port {
            Some(rp) => format!("分流 127.0.0.1:{rp} -> {}", http_target.display_label()),
            None => "本机直连（无工具代理）".to_string(),
        };
        return Ok(format!(
            "已重启 {}（关闭 {closed} 个旧进程 · 代理出口已关闭 · {route_desc}）",
            exe.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("Antigravity"),
        ));
    }

    let Some((acc, proxy, router_port)) = sync_ide_route_to_active_account(store, bridge).await?
    else {
        anyhow::bail!(
            "当前账号未收录或未绑定有效代理出口，无法执行独立路由托管重启（请先为账号绑定出口）"
        );
    };
    if proxy.bridge_mode == BridgeMode::External {
        bridge.ensure_node_running(&proxy).await?;
    }
    // Fail-Closed 出口健康门禁：务必在关闭用户当前正常 Antigravity 进程之前校验链路通畅
    preflight_active_ide_route(store, &acc, &proxy, router_port, "托管重启 Antigravity").await?;
    let closed = tokio::task::spawn_blocking(|| close_desktop_processes(SwitchTarget::Classic, 15))
        .await
        .map_err(|e| anyhow!("托管重启任务异常: {e}"))??;
    let exe = launch_desktop_with_optional_proxy_args(
        SwitchTarget::Classic,
        Some(router_port),
        &settings,
        &[],
    )?;
    Ok(format!(
        "已托管重启 {}（关闭 {closed} 个未托管进程）· {} -> 127.0.0.1:{router_port} ({})",
        exe.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("Antigravity"),
        acc.email,
        proxy.name
    ))
}

async fn switch_to_best_next_ide_inner(
    store: &Store,
    bridge: &BridgeManager,
    auto_rt: &Arc<AutoSwitchRuntime>,
    depleted_group_override: Option<&str>,
    active_model_override: Option<&str>,
    group_mode_override: Option<&str>,
) -> Result<SwitchOutcome> {
    let _guard = auto_rt.switch_lock.lock().await;
    let settings = store.load_settings()?;
    let accounts = store.list_accounts()?;
    let proxies = store.list_proxies()?;
    let (active_email, _) = detect_active_system_state(&settings);
    let group_mode = group_mode_override.unwrap_or(&settings.auto_switch_quota_group);
    let active_model = active_model_override.unwrap_or("");
    let depleted = depleted_group_override.unwrap_or("");

    let candidates = rank_auto_switch_candidates_with_egress(
        &accounts,
        &proxies,
        None,
        active_email.as_deref(),
        depleted,
        active_model,
        group_mode,
        settings.auto_switch_min_pct,
        settings.auto_switch_trigger_pct,
        &settings.auto_switch_order,
        settings.auto_switch_fallback_pool,
        settings.proxy_egress_enabled,
        &settings.default_local_hop,
        chrono::Utc::now().timestamp(),
    );
    let eff_min = settings.auto_switch_min_pct.max(settings.auto_switch_trigger_pct);
    let best = candidates.into_iter().next().ok_or_else(|| {
        anyhow!(
            "没有找到符合条件的接力候选账号（需启用、已绑可用未送中出口、非受限且剩余配额 > {}%）",
            eff_min
        )
    })?;

    perform_account_switch(
        store,
        bridge,
        &best.account_id,
        SwitchOptions {
            target: SwitchTarget::Classic,
            launch_after_switch: true,
            agy_continue: false,
            force_if_agy_running: false,
        },
    )
    .await
}

fn json_http_response(status: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    )
}

struct ParsedHttpRequest {
    first_line: String,
    headers: HashMap<String, String>,
    body: String,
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

fn is_loopback_host(host: &str, port: u16) -> bool {
    let h = host.trim().to_ascii_lowercase();
    h == format!("127.0.0.1:{port}")
        || h == format!("localhost:{port}")
        || h == format!("[::1]:{port}")
        || h == "127.0.0.1"
        || h == "localhost"
        || h == "[::1]"
}

/// 校验本地控制面 HTTP 请求安全性：防止跨站 CSRF、DNS Rebinding 与未授权本地调用。
fn validate_control_request(
    req: &ParsedHttpRequest,
    port: u16,
    expected_token: &str,
    require_token: bool,
) -> std::result::Result<(), (&'static str, &'static str)> {
    // 1. Host 校验（防 DNS Rebinding）
    let Some(host) = req.headers.get("host") else {
        return Err(("400 Bad Request", "missing Host header"));
    };
    if !is_loopback_host(host, port) {
        return Err(("403 Forbidden", "non-loopback Host rejected"));
    }

    // 2. 禁止任何浏览器跨站请求（含 no-cors 简单请求）
    if req.headers.contains_key("origin") {
        return Err(("403 Forbidden", "browser Origin header rejected"));
    }
    if let Some(sfs) = req.headers.get("sec-fetch-site") {
        let s = sfs.trim().to_ascii_lowercase();
        if s != "none" {
            return Err(("403 Forbidden", "cross-site Sec-Fetch-Site rejected"));
        }
    }

    // 3. 令牌校验（`/api/*` 强制校验 X-Agy-Token）
    if require_token {
        let provided = req
            .headers
            .get("x-agy-token")
            .map(String::as_str)
            .unwrap_or("");
        if expected_token.is_empty()
            || !constant_time_eq(provided.as_bytes(), expected_token.as_bytes())
        {
            return Err(("401 Unauthorized", "invalid or missing X-Agy-Token"));
        }
    }

    // 4. 带非空请求体的 POST 强制要求 application/json（拒绝 text/plain 简单请求）
    if req.first_line.starts_with("POST ") && !req.body.is_empty() {
        let ct = req
            .headers
            .get("content-type")
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_default();
        if !ct.starts_with("application/json") {
            return Err(("415 Unsupported Media Type", "POST body requires application/json"));
        }
    }

    Ok(())
}

async fn read_http_request(stream: &mut tokio::net::TcpStream) -> Option<ParsedHttpRequest> {
    const MAX_REQ_BYTES: usize = 2 * 1024 * 1024;
    let mut data: Vec<u8> = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    let mut header_end: Option<usize> = None;
    let mut content_length: usize = 0;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            break;
        }
        let remain = deadline - now;
        let Ok(Ok(n)) = tokio::time::timeout(remain, stream.read(&mut chunk)).await else {
            break;
        };
        if n == 0 {
            break;
        }
        data.extend_from_slice(&chunk[..n]);
        if header_end.is_none() {
            if let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                header_end = Some(pos + 4);
                let header_str = String::from_utf8_lossy(&data[..pos]);
                for line in header_str.lines().skip(1) {
                    if let Some((k, v)) = line.split_once(':') {
                        if k.trim().eq_ignore_ascii_case("content-length") {
                            if let Ok(len) = v.trim().parse::<usize>() {
                                content_length = len.min(MAX_REQ_BYTES);
                            }
                        }
                    }
                }
            }
        }
        if let Some(h_end) = header_end {
            if data.len() >= h_end + content_length {
                break;
            }
        }
        if data.len() >= MAX_REQ_BYTES {
            break;
        }
    }

    let h_end = header_end?;
    let header_str = String::from_utf8_lossy(&data[..h_end - 4]);
    let mut lines = header_str.lines();
    let first_line = lines.next()?.to_string();
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let body_end = (h_end + content_length).min(data.len());
    let body = String::from_utf8_lossy(&data[h_end..body_end])
        .trim()
        .to_string();
    Some(ParsedHttpRequest {
        first_line,
        headers,
        body,
    })
}

/// 轻量本地回环控制端口：用于单实例唤醒、IDE 免 TUN 直启/切号代理、查询动态路由状态与 CLI 协同热刷新。
async fn spawn_control_server(
    port: u16,
    store: Store,
    bridge: BridgeManager,
    auto_rt: Arc<AutoSwitchRuntime>,
    pt_host: PowertoolsHostHandle,
    evt_tx: Sender<BackendEvent>,
) {
    let control_token = match crate::core::storage::ensure_control_token(store.data_dir()) {
        Ok(tok) => Arc::new(tok),
        Err(e) => {
            tracing::error!(error = %e, "failed to initialize control API token, skipping control server");
            return;
        }
    };
    let addr = format!("127.0.0.1:{port}");
    let Ok(listener) = TcpListener::bind(&addr).await else {
        tracing::warn!(port, "control port bind skipped (already in use)");
        let _ = evt_tx
            .send(BackendEvent::ToastErr(format!(
                "本地控制端口 127.0.0.1:{port} 已被占用（请先退出旧版 agy-switch 或冲突实例）"
            )))
            .await;
        return;
    };
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = match listener.accept().await {
                Ok(pair) => pair,
                Err(e) => {
                    tracing::warn!(port, error = %e, "control server accept error, retrying");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
            };
            let st = store.clone();
            let b = bridge.clone();
            let art = auto_rt.clone();
            let host = pt_host.clone();
            let tx = evt_tx.clone();
            let expected_tok = control_token.clone();
            tokio::spawn(async move {
                let Some(req) = read_http_request(&mut stream).await else {
                    return;
                };
                let first = req.first_line.as_str();
                let req_body = req.body.as_str();

                let is_oauth_callback = first.starts_with("GET /oauth-callback");
                if let Err((status, reason)) =
                    validate_control_request(&req, port, expected_tok.as_str(), !is_oauth_callback)
                {
                    let payload = serde_json::json!({ "ok": false, "error": reason });
                    let resp = json_http_response(status, &payload.to_string());
                    let _ = stream.write_all(resp.as_bytes()).await;
                    return;
                }

                let resp = if first.starts_with("POST /api/window/show") {
                    let _ = tx.send(BackendEvent::ShowMainWindow).await;
                    "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
                        .to_string()
                } else if first.starts_with("POST /api/reload") {
                    let settings = st.load_settings().unwrap_or_default();
                    b.set_ide_split_policy(IdeSplitPolicy::from_settings(&settings))
                        .await;
                    if let Err(e) = art.mihomo.sync_with_store(&st, &settings, false).await {
                        tracing::warn!("POST /api/reload 同步内嵌 Mihomo 失败: {e}");
                    }
                    if settings.proxy_egress_enabled {
                        if let Ok(proxies) = st.list_proxies() {
                            let _ = b.sync_nodes(&proxies).await;
                            b.refresh_ide_route_from_nodes(&proxies).await;
                        }
                    } else {
                        b.stop_node_bridges().await;
                    }
                    let _ = sync_ide_route_guarded_for_hot_reload(&st, &b).await;
                    host.set_enabled(settings.ide_enhance_enabled);
                    host.broadcast_settings(st.data_dir(), &settings).await;
                    emit_state(&st, &b, &art, &tx).await;
                    "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
                        .to_string()
                } else if first.starts_with("GET /api/ide/status") {
                    let settings = st.load_settings().unwrap_or_default();
                    let accounts = st.list_accounts().unwrap_or_default();
                    let proxies = st.list_proxies().unwrap_or_default();
                    let (active_email, _) = detect_active_system_state(&settings);
                    let router = b.ide_router_snapshot(settings.ide_router_port).await;
                    let auto_status = art.snapshot(&settings).await;
                    let ide_runtime = inspect_ide_runtime_for_settings(SwitchTarget::Classic, &settings);
                    let detected_ag = detect_antigravity(SwitchTarget::Classic, &settings);
                    let overlay_connected = host.is_connected();
                    let next = rank_auto_switch_candidates_with_egress(
                        &accounts,
                        &proxies,
                        None,
                        active_email.as_deref(),
                        "",
                        auto_status.active_model.as_deref().unwrap_or(""),
                        &settings.auto_switch_quota_group,
                        settings.auto_switch_min_pct,
                        settings.auto_switch_trigger_pct,
                        &settings.auto_switch_order,
                        settings.auto_switch_fallback_pool,
                        settings.proxy_egress_enabled,
                        &settings.default_local_hop,
                        chrono::Utc::now().timestamp(),
                    )
                    .into_iter()
                    .next();
                    let payload = serde_json::json!({
                        "ok": true,
                        "proxy_egress_enabled": settings.proxy_egress_enabled,
                        "ide_running": ide_runtime.running,
                        "ide_managed": ide_runtime.managed,
                        "cdp_ready": ide_runtime.cdp_ready,
                        "ide_pids": ide_runtime.running_pids,
                        "detected_antigravity": detected_ag,
                        "active_keyring_email": active_email,
                        "ide_force_http1": settings.ide_force_http1,
                        "ide_enhance_enabled": settings.ide_enhance_enabled,
                        "overlay_connected": overlay_connected,
                        "shortcut_installed": is_ide_shortcut_installed(),
                        "autostart_enabled": is_autostart_enabled(),
                        "ide_router": router,
                        "auto_switch": auto_status,
                        "recommended_next": next,
                    });
                    json_http_response("200 OK", &payload.to_string())
                } else if first.starts_with("POST /api/ide/launch") {
                    let parsed: serde_json::Value =
                        serde_json::from_str(req_body).unwrap_or_else(|_| serde_json::json!({}));
                    let extra_args: Vec<String> = parsed["args"]
                        .as_array()
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|v| v.as_str().map(ToOwned::to_owned))
                                .collect()
                        })
                        .unwrap_or_default();
                    match crate::core::process::sanitize_ide_launch_args(&extra_args) {
                        Err(e) => {
                            let payload = serde_json::json!({ "ok": false, "error": e.to_string() });
                            json_http_response("400 Bad Request", &payload.to_string())
                        }
                        Ok(safe_args) => {
                            match launch_ide_with_active_route_inner(&st, &b, &safe_args).await {
                                Ok(msg) => {
                                    let _ = tx.send(BackendEvent::ToastOk(msg.clone())).await;
                                    emit_state(&st, &b, &art, &tx).await;
                                    let payload = serde_json::json!({ "ok": true, "message": msg });
                                    json_http_response("200 OK", &payload.to_string())
                                }
                                Err(e) => {
                                    let msg = e.to_string();
                                    let _ = tx.send(BackendEvent::ToastErr(msg.clone())).await;
                                    emit_state(&st, &b, &art, &tx).await;
                                    let payload = serde_json::json!({ "ok": false, "error": msg });
                                    json_http_response("400 Bad Request", &payload.to_string())
                                }
                            }
                        }
                    }
                } else if first.starts_with("POST /api/ide/takeover") {
                    match takeover_running_ide_inner(&st, &b, &art).await {
                        Ok(msg) => {
                            let _ = tx.send(BackendEvent::ToastOk(msg.clone())).await;
                            emit_state(&st, &b, &art, &tx).await;
                            let payload = serde_json::json!({ "ok": true, "message": msg });
                            json_http_response("200 OK", &payload.to_string())
                        }
                        Err(e) => {
                            let msg = e.to_string();
                            let _ = tx.send(BackendEvent::ToastErr(msg.clone())).await;
                            emit_state(&st, &b, &art, &tx).await;
                            let payload = serde_json::json!({ "ok": false, "error": msg });
                            json_http_response("400 Bad Request", &payload.to_string())
                        }
                    }
                } else if first.starts_with("POST /api/ide/route") {
                    let parsed: serde_json::Value =
                        serde_json::from_str(req_body).unwrap_or_else(|_| serde_json::json!({}));
                    let res: Result<serde_json::Value> = async {
                        let account_id = parsed["account_id"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .ok_or_else(|| anyhow!("缺少 account_id 参数"))?;
                        let acc = st
                            .get_account(account_id)?
                            .ok_or_else(|| anyhow!("目标账号不存在: {account_id}"))?;
                        let settings = st.load_settings().unwrap_or_default();
                        if !settings.proxy_egress_enabled {
                            b.set_ide_split_policy(IdeSplitPolicy::from_settings(&settings))
                                .await;
                            b.clear_ide_route().await;
                            let hop_label =
                                ProxyTarget::from_hop_setting(&settings.default_local_hop)
                                    .display_label();
                            let actual_port = if !settings.default_local_hop.trim().is_empty() {
                                b.ensure_ide_router_running(settings.ide_router_port).await?
                            } else {
                                settings.ide_router_port
                            };
                            emit_state(&st, &b, &art, &tx).await;
                            return Ok(serde_json::json!({
                                "ok": true,
                                "account_id": acc.id,
                                "account_email": acc.email,
                                "proxy_name": hop_label,
                                "ide_router_port": actual_port,
                                "generation": 0,
                            }));
                        }
                        let proxy = resolve_bound_proxy(&st, &acc)?;
                        let actual_port = b
                            .ensure_ide_router_running(settings.ide_router_port)
                            .await?;
                        b.set_ide_route(&acc.id, &acc.email, proxy.clone()).await?;
                        let snap = b.ide_router_snapshot(actual_port).await;
                        emit_state(&st, &b, &art, &tx).await;
                        Ok(serde_json::json!({
                            "ok": true,
                            "account_id": acc.id,
                            "account_email": acc.email,
                            "proxy_name": proxy.name,
                            "ide_router_port": actual_port,
                            "generation": snap.generation,
                        }))
                    }
                    .await;
                    match res {
                        Ok(payload) => json_http_response("200 OK", &payload.to_string()),
                        Err(e) => {
                            let payload = serde_json::json!({ "ok": false, "error": e.to_string() });
                            json_http_response("400 Bad Request", &payload.to_string())
                        }
                    }
                } else if first.starts_with("POST /api/ide/switch") {
                    let parsed: serde_json::Value =
                        serde_json::from_str(req_body).unwrap_or_else(|_| serde_json::json!({}));
                    let is_auto = parsed["auto"].as_bool() == Some(true);
                    let target = match parsed["target"].as_str() {
                        Some("ide") => SwitchTarget::Ide,
                        Some("agy") => SwitchTarget::Agy,
                        _ => SwitchTarget::Classic,
                    };
                    let res = if parsed["best_next"].as_bool() == Some(true) {
                        let group_override = parsed["group"].as_str();
                        switch_to_best_next_ide_inner(&st, &b, &art, None, None, group_override)
                            .await
                    } else if let Some(q) = parsed["query"].as_str() {
                        let _guard = art.switch_lock.lock().await;
                        match resolve_account_query(&st, q) {
                            Ok(acc) => {
                                perform_account_switch(
                                    &st,
                                    &b,
                                    &acc.id,
                                    SwitchOptions {
                                        target,
                                        launch_after_switch: parsed["launch"]
                                            .as_bool()
                                            .unwrap_or(true),
                                        agy_continue: false,
                                        force_if_agy_running: parsed["force"]
                                            .as_bool()
                                            .unwrap_or(false),
                                    },
                                )
                                .await
                            }
                            Err(e) => Err(e),
                        }
                    } else {
                        Err(anyhow!("缺少 query 或 best_next 参数"))
                    };
                    match res {
                        Ok(out) => {
                            if is_auto {
                                *art.last_auto_switch_at.lock().await =
                                    chrono::Utc::now().timestamp();
                            }
                            let _ = tx.send(BackendEvent::SwitchCompleted(Ok(out.clone()))).await;
                            emit_state(&st, &b, &art, &tx).await;
                            let payload = serde_json::json!({
                                "ok": true,
                                "email": out.email,
                                "proxy_name": out.proxy_name,
                                "local_port": out.local_port,
                                "ide_router_port": out.ide_router_port,
                                "launched": out.launched,
                                "scope_cleared": out.scope_cleared,
                                "app_storage_synced": out.app_storage_synced,
                            });
                            json_http_response("200 OK", &payload.to_string())
                        }
                        Err(e) => {
                            let msg = e.to_string();
                            let _ = tx
                                .send(BackendEvent::SwitchCompleted(Err(msg.clone())))
                                .await;
                            emit_state(&st, &b, &art, &tx).await;
                            let payload = serde_json::json!({ "ok": false, "error": msg });
                            json_http_response("400 Bad Request", &payload.to_string())
                        }
                    }
                } else if is_oauth_callback {
                    let body = "<html><head><meta charset='utf-8'><title>OAuth Callback Ready</title></head><body style='font-family:sans-serif;text-align:center;padding:48px'><h2 id='oauth-done' style='color:#10b981'>Antigravity OAuth 授权码已捕获</h2><p>正在经专属桥接换取令牌并刷新配额...</p></body></html>";
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                } else if first.starts_with("GET /api/bridges") {
                    let snaps = b.status_snapshots().await;
                    let ports: Vec<u16> = snaps.into_iter().map(|s| s.local_port).collect();
                    let body = serde_json::to_string(&ports).unwrap_or_else(|_| "[]".into());
                    json_http_response("200 OK", &body)
                } else {
                    let payload = serde_json::json!({ "ok": false, "error": "not found" });
                    json_http_response("404 Not Found", &payload.to_string())
                };
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });
}

/// 零风控本地只读 IDE 自动换号守护循环：
/// 仅读本地 `DevToolsActivePort` 回环、SQLite 活跃会话库与日志尾部，绝不向 Google 发后台轮询请求。
/// 支持自定义触发阈值、常用账号编排顺位、三层防打断锁（前端 + SQLite + 连续空闲缓冲 + 倒计时逐秒复核）以及半自动提醒模式。
fn spawn_auto_switch_monitor(
    store: Store,
    bridge: BridgeManager,
    auto_rt: Arc<AutoSwitchRuntime>,
    pt_host: PowertoolsHostHandle,
    evt_tx: Sender<BackendEvent>,
    mut stop_rx: watch::Receiver<bool>,
) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(3));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut idle_since: Option<i64> = None;
        let mut last_notified_key: Option<String> = None;
        loop {
            tokio::select! {
                _ = stop_rx.changed() => {
                    if *stop_rx.borrow() {
                        break;
                    }
                }
                _ = interval.tick() => {
                    let settings = store.load_settings().unwrap_or_default();
                    let trigger_pct = settings.auto_switch_trigger_pct.clamp(0, 50);
                    let probe = probe_running_ide_readonly(&settings.auto_switch_quota_group, trigger_pct).await;
                    let now = chrono::Utc::now().timestamp();

                    // 将只读拿到的实时额度同步到当前账号本地缓存（零外网请求）
                    if probe.cdp_connected && !probe.quota_groups.is_empty() {
                        if let Some(ref em) = probe.email {
                            if let Ok(Some(mut acc)) = store.find_account_by_email(em) {
                                if merge_live_probe_into_account(&mut acc, &probe) {
                                    let _ = store.upsert_account(&acc);
                                }
                            }
                        }
                    }

                    // 更新只读运行态快照
                    {
                        let mut st = auto_rt.status.write().await;
                        st.enabled = settings.auto_switch_enabled;
                        st.quota_group = settings.auto_switch_quota_group.clone();
                        st.trigger_pct = trigger_pct;
                        st.mode = settings.auto_switch_mode.clone();
                        st.ide_running = probe.ide_running;
                        st.cdp_connected = probe.cdp_connected;
                        st.live_email = probe.email.clone();
                        st.active_model = probe.active_model.clone();
                        st.is_turn_running = probe.is_turn_running;
                        st.active_agent_count = probe.active_agent_count;
                        st.depleted_group = probe.depleted_group.clone();
                        st.trigger_remaining_pct = probe.trigger_remaining_pct;
                    }

                    // 原版前端长驻宿主在线时，由页面内原生倒计时条经 `accounts.switch`（共用 switch_lock 与 SQLite 活跃兜底锁）主导自动换号，防双重触发
                    if pt_host.is_connected() && settings.ide_enhance_enabled && probe.cdp_connected {
                        idle_since = None;
                        continue;
                    }

                    if !settings.auto_switch_enabled || !probe.ide_running {
                        idle_since = None;
                        last_notified_key = None;
                        let mut st = auto_rt.status.write().await;
                        st.idle_grace_remaining_secs = None;
                        st.notify_target_id = None;
                        st.notify_target_email = None;
                        st.notify_target_alias = None;
                        continue;
                    }

                    // 确认是否存在低于阈值或耗尽信号
                    let depleted_key = if let Some(ref dg) = probe.depleted_group {
                        Some(dg.clone())
                    } else if probe.log_quota_error {
                        Some(
                            probe
                                .active_model
                                .as_deref()
                                .map(crate::core::autoswitch::resolve_model_quota_group)
                                .filter(|s| !s.is_empty())
                                .unwrap_or("gemini")
                                .to_string(),
                        )
                    } else {
                        None
                    };

                    let Some(depleted_group) = depleted_key else {
                        idle_since = None;
                        last_notified_key = None;
                        let mut st = auto_rt.status.write().await;
                        st.idle_grace_remaining_secs = None;
                        st.notify_target_id = None;
                        st.notify_target_email = None;
                        st.notify_target_alias = None;
                        continue;
                    };

                    // 冷却与 snooze 校验
                    if now < *auto_rt.snoozed_until.lock().await {
                        idle_since = None;
                        continue;
                    }
                    let last_sw = *auto_rt.last_auto_switch_at.lock().await;
                    if last_sw > 0
                        && (now - last_sw) < settings.auto_switch_cooldown_secs.max(30) as i64
                    {
                        idle_since = None;
                        continue;
                    }

                    let rem_desc = match probe.trigger_remaining_pct {
                        Some(p) if trigger_pct > 0 => format!("剩余 {p}% (≤ {trigger_pct}%)"),
                        _ => "已耗尽".to_string(),
                    };

                    // 防打断第 1+2 层：前端或 SQLite 存在活跃 Agent 时绝对不打断，清零空闲计时并挂起等待
                    if probe.is_turn_running {
                        idle_since = None;
                        let busy_cnt = probe.active_agent_count.max(1);
                        let mut st = auto_rt.status.write().await;
                        st.idle_grace_remaining_secs = None;
                        st.last_message = Some(format!(
                            "检测到 {} {}，有 {} 个 Agent 正在工作，已挂起等待本轮结束",
                            depleted_group, rem_desc, busy_cnt
                        ));
                        continue;
                    }

                    // 防打断第 3 层：要求全部 Agent 连续空闲达到缓冲秒数（防工具调用间隙误判）
                    let grace_secs = settings.auto_switch_idle_grace_secs.clamp(0, 60) as i64;
                    if grace_secs > 0 {
                        let start = *idle_since.get_or_insert(now);
                        let elapsed = (now - start).max(0);
                        if elapsed < grace_secs {
                            let rem_grace = (grace_secs - elapsed) as u64;
                            let mut st = auto_rt.status.write().await;
                            st.idle_grace_remaining_secs = Some(rem_grace);
                            st.last_message = Some(format!(
                                "检测到 {} {}，Agent 刚结束，静默确认空闲中（剩余 {}s）",
                                depleted_group, rem_desc, rem_grace
                            ));
                            continue;
                        }
                    }
                    {
                        let mut st = auto_rt.status.write().await;
                        st.idle_grace_remaining_secs = None;
                    }

                    // 挑选最佳接力候选（优先用户编排队列）
                    let accounts = store.list_accounts().unwrap_or_default();
                    let proxies = store.list_proxies().unwrap_or_default();
                    let (keyring_email, _) = detect_active_system_state(&settings);
                    let current_email = probe.email.as_deref().or(keyring_email.as_deref());
                    let candidates = rank_auto_switch_candidates_with_egress(
                        &accounts,
                        &proxies,
                        None,
                        current_email,
                        &depleted_group,
                        probe.active_model.as_deref().unwrap_or(""),
                        &settings.auto_switch_quota_group,
                        settings.auto_switch_min_pct,
                        trigger_pct,
                        &settings.auto_switch_order,
                        settings.auto_switch_fallback_pool,
                        settings.proxy_egress_enabled,
                        &settings.default_local_hop,
                        now,
                    );
                    let Some(best) = candidates.into_iter().next() else {
                        let mut st = auto_rt.status.write().await;
                        st.last_message = Some(format!(
                            "当前账号 {} {}，但暂无可用的接力候选账号{}",
                            depleted_group,
                            rem_desc,
                            if !settings.auto_switch_order.is_empty() && !settings.auto_switch_fallback_pool {
                                "（已设为严格仅限编排队列）"
                            } else {
                                ""
                            }
                        ));
                        continue;
                    };

                    let target_display = if best.cli_alias.is_empty() {
                        best.email.clone()
                    } else {
                        format!("[{}] {}", best.cli_alias, best.email)
                    };
                    let target_alias = if best.cli_alias.is_empty() {
                        None
                    } else {
                        Some(best.cli_alias.clone())
                    };

                    // 半自动模式（notify）：仅提醒建议切换，绝不自动重启 IDE
                    if settings.auto_switch_mode.eq_ignore_ascii_case("notify") {
                        let notify_key = format!(
                            "{}:{}:{}",
                            current_email.unwrap_or(""),
                            depleted_group,
                            best.account_id
                        );
                        {
                            let mut st = auto_rt.status.write().await;
                            st.notify_target_id = Some(best.account_id.clone());
                            st.notify_target_email = Some(best.email.clone());
                            st.notify_target_alias = target_alias;
                            st.last_message = Some(format!(
                                "检测到 {} {}，建议手动切换至 {} ({})",
                                depleted_group, rem_desc, target_display, best.reason
                            ));
                        }
                        if last_notified_key.as_deref() != Some(notify_key.as_str()) {
                            last_notified_key = Some(notify_key);
                            let _ = evt_tx
                                .send(BackendEvent::ToastOk(format!(
                                    "提醒：{} {}，建议在总览一键切至 {} ({})",
                                    depleted_group, rem_desc, target_display, best.proxy_name
                                )))
                                .await;
                        }
                        continue;
                    }

                    // 全自动模式：进入 5 秒可取消倒计时缓冲，期间每秒复核 SQLite 防打断
                    let (cancel_tx, mut cancel_rx) = watch::channel(false);
                    {
                        *auto_rt.cancel_countdown_tx.lock().await = Some(cancel_tx);
                        let mut st = auto_rt.status.write().await;
                        st.pending_target_email = Some(best.email.clone());
                        st.pending_target_alias = target_alias;
                        st.pending_target_proxy = Some(best.proxy_name.clone());
                        st.countdown_secs_remaining = Some(5);
                        st.last_message = Some(format!(
                            "检测到 {} {}，5 秒后自动切换至 {} ({}) 并重启 Antigravity",
                            depleted_group, rem_desc, target_display, best.proxy_name
                        ));
                    }
                    let _ = evt_tx
                        .send(BackendEvent::ToastOk(format!(
                            "检测到 {} {}，5 秒后自动切至 {} ({})（可在总览取消）",
                            depleted_group, rem_desc, target_display, best.proxy_name
                        )))
                        .await;

                    let mut cancelled = false;
                    let mut aborted_by_agent = false;
                    for rem in (1..=5u64).rev() {
                        // 倒计时期间实时检查 SQLite 活跃会话（遇加锁报错 Fail-Closed 视为繁忙中止）
                        let busy_now = tokio::task::spawn_blocking(
                            crate::core::session_telemetry::detect_active_agent_activity_checked,
                        )
                        .await
                        .ok()
                        .and_then(|r| r.ok())
                        .map(|a| a.active_count > 0)
                        .unwrap_or(true);
                        if busy_now {
                            aborted_by_agent = true;
                            cancelled = true;
                            break;
                        }
                        {
                            let mut st = auto_rt.status.write().await;
                            st.countdown_secs_remaining = Some(rem);
                        }
                        tokio::select! {
                            _ = stop_rx.changed() => {
                                if *stop_rx.borrow() {
                                    cancelled = true;
                                    break;
                                }
                            }
                            _ = cancel_rx.changed() => {
                                if *cancel_rx.borrow() {
                                    cancelled = true;
                                    break;
                                }
                            }
                            _ = tokio::time::sleep(Duration::from_secs(1)) => {}
                        }
                    }

                    *auto_rt.cancel_countdown_tx.lock().await = None;
                    {
                        let mut st = auto_rt.status.write().await;
                        st.pending_target_email = None;
                        st.pending_target_alias = None;
                        st.pending_target_proxy = None;
                        st.countdown_secs_remaining = None;
                        if aborted_by_agent {
                            st.last_message = Some("检测到新 Agent 任务启动，已自动中止切号倒计时并继续等待".into());
                        }
                    }
                    if cancelled {
                        idle_since = None;
                        continue;
                    }

                    // 倒计时结束前二次复核：是否仍开启、仍触发阈值、仍空闲
                    let latest_settings = store.load_settings().unwrap_or_default();
                    if !latest_settings.auto_switch_enabled
                        || latest_settings.auto_switch_mode.eq_ignore_ascii_case("notify")
                    {
                        idle_since = None;
                        continue;
                    }
                    let latest_trigger_pct = latest_settings.auto_switch_trigger_pct.clamp(0, 50);
                    let recheck = probe_running_ide_readonly(
                        &latest_settings.auto_switch_quota_group,
                        latest_trigger_pct,
                    )
                    .await;
                    if !recheck.ide_running || recheck.is_turn_running {
                        idle_since = None;
                        continue;
                    }
                    if recheck.depleted_group.is_none() && !recheck.log_quota_error {
                        idle_since = None;
                        continue;
                    }

                    // 执行串行切换（切换 18921 出口 + 换凭据/指纹 + 重启 IDE）
                    let res = {
                        let _guard = auto_rt.switch_lock.lock().await;
                        perform_account_switch(
                            &store,
                            &bridge,
                            &best.account_id,
                            SwitchOptions {
                                target: SwitchTarget::Classic,
                                launch_after_switch: true,
                                agy_continue: false,
                                force_if_agy_running: false,
                            },
                        )
                        .await
                    };

                    idle_since = None;
                    last_notified_key = None;
                    *auto_rt.last_auto_switch_at.lock().await = chrono::Utc::now().timestamp();
                    match res {
                        Ok(outcome) => {
                            {
                                let mut st = auto_rt.status.write().await;
                                st.last_message = Some(format!(
                                    "已自动接力切换至 {} ({}) 并按独立路由重启 Antigravity",
                                    outcome.email, outcome.proxy_name
                                ));
                            }
                            let _ = evt_tx
                                .send(BackendEvent::SwitchCompleted(Ok(outcome)))
                                .await;
                        }
                        Err(e) => {
                            let msg = format!("自动换号失败: {e}");
                            {
                                let mut st = auto_rt.status.write().await;
                                st.last_message = Some(msg.clone());
                            }
                            let _ = evt_tx.send(BackendEvent::ToastErr(msg)).await;
                        }
                    }
                    emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
                }
            }
        }
    });
}

async fn run_backend_loop(
    store: Store,
    cmd_rx: Receiver<BackendCmd>,
    evt_tx: Sender<BackendEvent>,
) {
    // 启动时先检查是否存在上次 MCP 进程崩溃/强杀残留的 Keyring 暂借租约，若有则先自动无损还原
    {
        let data_dir = store.data_dir().to_path_buf();
        let _ = tokio::task::spawn_blocking(move || {
            if let Ok(lock) = crate::core::keyring_win::CrossProcessKeyringLock::acquire(5_000) {
                crate::core::keyring_win::recover_stale_keyring_lease_if_any(
                    &data_dir,
                    lock.was_abandoned(),
                );
            }
        })
        .await;
    }

    let bridge = BridgeManager::new();
    let settings = store.load_settings().unwrap_or_default();
    let auto_rt = Arc::new(AutoSwitchRuntime::new(&settings));
    let (monitor_stop_tx, monitor_stop_rx) = watch::channel(false);

    // 启动纯 Rust 长驻 Powertools CDP Binding 宿主（100% 完整原版前端，零 Node.js 依赖）
    let pt_host = {
        let tx_show = evt_tx.clone();
        let st_cb = store.clone();
        let br_cb = bridge.clone();
        let art_cb = auto_rt.clone();
        let tx_state = evt_tx.clone();
        let tx_toast = evt_tx.clone();
        let tx_sw = evt_tx.clone();
        let rt_handle = tokio::runtime::Handle::current();
        spawn_powertools_host(HostCallbacks {
            store: store.clone(),
            bridge: bridge.clone(),
            switch_lock: auto_rt.switch_lock.clone(),
            last_auto_switch_at: auto_rt.last_auto_switch_at.clone(),
            on_show_window: Arc::new(move || {
                let _ = tx_show.try_send(BackendEvent::ShowMainWindow);
            }),
            on_state_changed: Arc::new(move || {
                let st = st_cb.clone();
                let br = br_cb.clone();
                let art = art_cb.clone();
                let tx = tx_state.clone();
                rt_handle.spawn(async move {
                    emit_state(&st, &br, &art, &tx).await;
                });
            }),
            on_toast: Arc::new(move |ok, msg| {
                let evt = if ok {
                    BackendEvent::ToastOk(msg)
                } else {
                    BackendEvent::ToastErr(msg)
                };
                let _ = tx_toast.try_send(evt);
            }),
            on_switch_done: Arc::new(move |res| {
                let _ = tx_sw.try_send(BackendEvent::SwitchCompleted(res));
            }),
        })
    };

    spawn_control_server(
        settings.control_port,
        store.clone(),
        bridge.clone(),
        auto_rt.clone(),
        pt_host.clone(),
        evt_tx.clone(),
    )
    .await;

    // 冷启动路径自愈（<2ms）：老用户自动跳过引导；若便携目录搬家则静默校准已启用的快捷方式/自启/shims/statusLine
    let mut settings = settings;
    {
        let store_heal = store.clone();
        let settings_heal = settings.clone();
        if let Ok(updated) = tokio::task::spawn_blocking(move || {
            heal_deployed_paths_on_startup(&store_heal, settings_heal)
        })
        .await
        {
            settings = updated;
        }
    }

    // 启动即加载分流策略：开启账号代理出口时同步所有 :109XX 与 :18921；关闭时仅保持前置分流口（若配了前置代理）并停用 :109XX
    bridge
        .set_ide_split_policy(IdeSplitPolicy::from_settings(&settings))
        .await;
    if let Err(e) = auto_rt.mihomo.sync_with_store(&store, &settings, false).await {
        tracing::warn!("冷启动同步内嵌 Mihomo 失败: {e}");
    }
    if settings.proxy_egress_enabled {
        if let Ok(proxies) = store.list_proxies() {
            let _ = bridge.sync_nodes(&proxies).await;
        }
    } else {
        bridge.stop_node_bridges().await;
    }
    let _ = sync_ide_route_to_active_account(&store, &bridge).await;

    let refresh_pass_lock = Arc::new(Mutex::new(()));
    let refresh_backoff: Arc<Mutex<HashMap<String, i64>>> = Arc::new(Mutex::new(HashMap::new()));

    spawn_auto_switch_monitor(
        store.clone(),
        bridge.clone(),
        auto_rt.clone(),
        pt_host.clone(),
        evt_tx.clone(),
        monitor_stop_rx,
    );

    spawn_quota_auto_refresh_loop(
        store.clone(),
        bridge.clone(),
        auto_rt.clone(),
        evt_tx.clone(),
        refresh_pass_lock.clone(),
        refresh_backoff.clone(),
        monitor_stop_tx.subscribe(),
    );

    spawn_hop_failover_monitor(
        store.clone(),
        bridge.clone(),
        auto_rt.clone(),
        pt_host.clone(),
        evt_tx.clone(),
        monitor_stop_tx.subscribe(),
    );

    spawn_mihomo_hop_health_monitor(
        store.clone(),
        bridge.clone(),
        auto_rt.clone(),
        evt_tx.clone(),
        monitor_stop_tx.subscribe(),
    );

    spawn_startup_update_check(
        store.clone(),
        evt_tx.clone(),
        monitor_stop_tx.subscribe(),
    );

    emit_state(&store, &bridge, &auto_rt, &evt_tx).await;

    let oauth_cancel: Arc<tokio::sync::Mutex<Option<watch::Sender<bool>>>> =
        Arc::new(tokio::sync::Mutex::new(None));
    let oauth_profile_dir: Arc<tokio::sync::Mutex<Option<PathBuf>>> =
        Arc::new(tokio::sync::Mutex::new(None));
    let camoufox_installing = Arc::new(AtomicBool::new(false));
    let mihomo_downloading = Arc::new(AtomicBool::new(false));
    let app_updating = Arc::new(AtomicBool::new(false));
    let silent_delay_refreshing = Arc::new(AtomicBool::new(false));
    let hop_health_checking = Arc::new(AtomicBool::new(false));

    while let Ok(cmd) = cmd_rx.recv().await {
        match cmd {
            BackendCmd::LoadAll => {
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::RefreshLiveTelemetry => {
                let settings = store.load_settings().unwrap_or_default();
                let proxies = store.list_proxies().unwrap_or_default();
                let bridges = bridge.status_snapshots_for(&proxies).await;
                let ide_router = bridge.ide_router_snapshot(settings.ide_router_port).await;
                let auto_switch = auto_rt.snapshot(&settings).await;
                let hop_status = probe_hop_status(&settings.default_local_hop).await;
                let reg_raw = settings.browser_registry_path.trim().to_string();
                let settings_for_runtime = settings.clone();
                let data_dir_for_acp = store.data_dir().to_path_buf();
                let (browser_registry, ide_runtime, running_browser_profiles, acp_live_sessions) =
                    tokio::task::spawn_blocking(move || {
                        let reg = if reg_raw.is_empty() {
                            BrowserRegistrySummary::default()
                        } else {
                            detect_browser_registry(&PathBuf::from(&reg_raw))
                        };
                        let runtime = inspect_ide_runtime_for_settings(
                            SwitchTarget::Classic,
                            &settings_for_runtime,
                        );
                        let running_profiles = list_running_browser_profiles();
                        let acp_sessions = list_live_acp_sessions(&data_dir_for_acp);
                        (reg, runtime, running_profiles, acp_sessions)
                    })
                    .await
                    .unwrap_or_default();
                let gemini_bridge = auto_rt.gemini_bridge.snapshot(store.data_dir()).await;
                let mihomo = auto_rt.mihomo.snapshot(&store, &settings).await;
                let _ = evt_tx
                    .send(BackendEvent::TelemetryUpdated {
                        bridges,
                        ide_router,
                        auto_switch,
                        hop_status,
                        browser_registry,
                        ide_runtime,
                        running_browser_profiles,
                        acp_live_sessions,
                        gemini_bridge,
                        mihomo,
                    })
                    .await;
            }
            BackendCmd::SyncBrowserRegistry { mode } => {
                let settings = store.load_settings().unwrap_or_default();
                let reg_raw = settings.browser_registry_path.trim().to_string();
                if reg_raw.is_empty() {
                    let _ = evt_tx
                        .send(BackendEvent::ToastErr(
                            "尚未配置外部代理台账文件路径，请先在设置页填写或在代理页手动添加节点".into(),
                        ))
                        .await;
                    continue;
                }
                let reg_path = PathBuf::from(&reg_raw);
                let hop_opt = {
                    let h = settings.default_local_hop.trim();
                    if h.is_empty() { None } else { Some(h) }
                };
                match import_from_browser_registry(
                    &store,
                    &reg_path,
                    mode,
                    hop_opt,
                ) {
                    Ok((added, updated, warns)) => {
                        if settings.proxy_egress_enabled {
                            if let Ok(proxies) = store.list_proxies() {
                                let _ = bridge.sync_nodes(&proxies).await;
                            }
                        }
                        let mut msg = format!(
                            "已同步外部代理台账（{}）：新增 {added}，更新 {updated}",
                            mode.label()
                        );
                        if !warns.is_empty() {
                            msg.push_str(&format!("，已自动拦截禁用 {} 条风险/清退节点", warns.len()));
                        }
                        let _ = evt_tx.send(BackendEvent::ToastOk(msg)).await;
                    }
                    Err(e) => {
                        let _ = evt_tx.send(BackendEvent::ToastErr(e.to_string())).await;
                    }
                }
                if settings.proxy_egress_enabled {
                    if let Ok(proxies) = store.list_proxies() {
                        bridge.refresh_ide_route_from_nodes(&proxies).await;
                    }
                }
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::ToggleProxyBridgeMode { proxy_id, mode } => {
                match store.get_proxy(&proxy_id) {
                    Ok(Some(mut node)) => {
                        if mode == BridgeMode::External && node.external_port.is_none() {
                            let _ = evt_tx
                                .send(BackendEvent::ToastErr(format!(
                                    "节点 {} 未关联外部 108XX 端口，请先在编辑中填写外部端口或使用内置 109XX 托管",
                                    node.name
                                )))
                                .await;
                        } else {
                            node.bridge_mode = mode;
                            if let Err(e) = store.upsert_proxy(&node) {
                                let _ = evt_tx.send(BackendEvent::ToastErr(e.to_string())).await;
                            } else {
                                let egress_on = store
                                    .load_settings()
                                    .map(|s| s.proxy_egress_enabled)
                                    .unwrap_or(true);
                                if egress_on {
                                    if let Ok(proxies) = store.list_proxies() {
                                        let _ = bridge.sync_nodes(&proxies).await;
                                        bridge.refresh_ide_route_from_nodes(&proxies).await;
                                    }
                                }
                                let _ = evt_tx
                                    .send(BackendEvent::ToastOk(format!(
                                        "{} 已切换为 {} (127.0.0.1:{})",
                                        node.name,
                                        mode.label(),
                                        node.effective_port()
                                    )))
                                    .await;
                            }
                        }
                    }
                    Ok(None) => {
                        let _ = evt_tx.send(BackendEvent::ToastErr("节点不存在".into())).await;
                    }
                    Err(e) => {
                        let _ = evt_tx.send(BackendEvent::ToastErr(e.to_string())).await;
                    }
                }
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::SyncBridges => {
                let settings = store.load_settings().unwrap_or_default();
                bridge
                    .set_ide_split_policy(IdeSplitPolicy::from_settings(&settings))
                    .await;
                if let Err(e) = auto_rt.mihomo.sync_with_store(&store, &settings, false).await {
                    tracing::warn!("SyncBridges 同步内嵌 Mihomo 失败: {e}");
                }
                if !settings.proxy_egress_enabled {
                    bridge.stop_node_bridges().await;
                    let _ = sync_ide_route_to_active_account(&store, &bridge).await;
                    let target_desc =
                        ProxyTarget::from_hop_setting(&settings.default_local_hop).display_label();
                    let _ = evt_tx
                        .send(BackendEvent::ToastOk(format!(
                            "代理出口已关闭，已清理所有节点桥接并走 {target_desc}"
                        )))
                        .await;
                    emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
                    continue;
                }
                match store.list_proxies() {
                    Ok(proxies) => {
                        let results = bridge.sync_nodes(&proxies).await;
                        bridge.refresh_ide_route_from_nodes(&proxies).await;
                        let _ = sync_ide_route_to_active_account(&store, &bridge).await;
                        let failed: Vec<String> = results
                            .into_iter()
                            .filter_map(|(id, r)| r.err().map(|e| format!("{id}: {e}")))
                            .collect();
                        if failed.is_empty() {
                            let _ = evt_tx
                                .send(BackendEvent::ToastOk("全部已启用出口桥接与 Antigravity 动态路由已同步在线".into()))
                                .await;
                        } else {
                            let _ = evt_tx
                                .send(BackendEvent::ToastErr(format!(
                                    "部分桥接端口监听失败: {}",
                                    failed.join("; ")
                                )))
                                .await;
                        }
                    }
                    Err(e) => {
                        let _ = evt_tx.send(BackendEvent::ToastErr(e.to_string())).await;
                    }
                }
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::SaveSettings(s) => {
                match store.save_settings(&s) {
                    Ok(()) => {
                        bridge
                            .set_ide_split_policy(IdeSplitPolicy::from_settings(&s))
                            .await;
                        if let Err(e) = auto_rt.mihomo.sync_with_store(&store, &s, false).await {
                            tracing::warn!("SaveSettings 同步内嵌 Mihomo 失败: {e}");
                        }
                        if s.proxy_egress_enabled {
                            if let Ok(proxies) = store.list_proxies() {
                                let _ = bridge.sync_nodes(&proxies).await;
                                bridge.refresh_ide_route_from_nodes(&proxies).await;
                            }
                        } else {
                            bridge.stop_node_bridges().await;
                        }
                        let _ = sync_ide_route_to_active_account(&store, &bridge).await;
                        pt_host.set_enabled(s.ide_enhance_enabled);
                        pt_host.broadcast_settings(store.data_dir(), &s).await;
                        if let Ok(accs) = store.list_accounts() {
                            sync_cli_shims_if_installed(store.data_dir(), &accs, s.cli_override_agy);
                        }
                        let _ = evt_tx.send(BackendEvent::ToastOk("系统设置已保存".into())).await;
                    }
                    Err(e) => {
                        let _ = evt_tx.send(BackendEvent::ToastErr(e.to_string())).await;
                    }
                }
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::SetPrivacyMask(enabled) => {
                let mut s = store.load_settings().unwrap_or_default();
                if s.privacy_mask_accounts != enabled {
                    s.privacy_mask_accounts = enabled;
                    if let Err(e) = store.save_settings(&s) {
                        let _ = evt_tx.send(BackendEvent::ToastErr(e.to_string())).await;
                    }
                }
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::SetProxyEgressEnabled(enabled) => {
                let mut s = store.load_settings().unwrap_or_default();
                s.proxy_egress_enabled = enabled;
                match store.save_settings(&s) {
                    Ok(()) => {
                        bridge
                            .set_ide_split_policy(IdeSplitPolicy::from_settings(&s))
                            .await;
                        if enabled {
                            let kernel_name = s.active_kernel_display_name();
                            let mihomo_warn = auto_rt
                                .mihomo
                                .sync_with_store(&store, &s, false)
                                .await
                                .err()
                                .map(|e| format!("（{kernel_name} 内核提示: {e}）"))
                                .unwrap_or_default();
                            if let Ok(proxies) = store.list_proxies() {
                                let _ = bridge.sync_nodes(&proxies).await;
                                bridge.refresh_ide_route_from_nodes(&proxies).await;
                            }
                            let _ = sync_ide_route_to_active_account(&store, &bridge).await;
                            let _ = evt_tx
                                .send(BackendEvent::ToastOk(format!(
                                    "已开启账号代理出口（已同步节点桥接与独立路由）{mihomo_warn}"
                                )))
                                .await;
                        } else {
                            bridge.stop_node_bridges().await;
                            let _ = auto_rt.mihomo.sync_with_store(&store, &s, false).await;
                            let _ = sync_ide_route_to_active_account(&store, &bridge).await;
                            let hop_desc = if s.is_using_mihomo_hop() && s.has_mihomo_hop() {
                                format!(
                                    "{} 前置 :{} ({})",
                                    s.builtin_hop_short_name(),
                                    crate::core::models::MIHOMO_HOP_PORT,
                                    s.mihomo_hop_node_name
                                )
                            } else {
                                ProxyTarget::from_hop_setting(&s.default_local_hop).display_label()
                            };
                            let _ = evt_tx
                                .send(BackendEvent::ToastOk(format!(
                                    "已关闭账号代理出口并清理节点桥接，当前统一走 {hop_desc}（保留现存出站分流设置）"
                                )))
                                .await;
                        }
                        pt_host.broadcast_settings(store.data_dir(), &s).await;
                    }
                    Err(e) => {
                        let _ = evt_tx.send(BackendEvent::ToastErr(e.to_string())).await;
                    }
                }
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
                if enabled {
                    let s_now = store.load_settings().unwrap_or_default();
                    if let Some(reason) = detect_account_egress_prompt_reason(&store, &s_now, false)
                    {
                        let _ = evt_tx
                            .send(BackendEvent::PromptPickAccountEgress { reason })
                            .await;
                    }
                }
            }
            BackendCmd::UpsertProxy(node) => {
                match store.upsert_proxy(&node) {
                    Ok(()) => {
                        let settings = store.load_settings().unwrap_or_default();
                        if settings.proxy_egress_enabled {
                            let _ = auto_rt.mihomo.sync_with_store(&store, &settings, false).await;
                            if let Ok(proxies) = store.list_proxies() {
                                let _ = bridge.sync_nodes(&proxies).await;
                                bridge.refresh_ide_route_from_nodes(&proxies).await;
                            }
                        }
                        let _ = evt_tx
                            .send(BackendEvent::ToastOk(format!(
                                "已保存出口 {} (127.0.0.1:{})",
                                node.name, node.local_port
                            )))
                            .await;
                    }
                    Err(e) => {
                        let _ = evt_tx.send(BackendEvent::ToastErr(e.to_string())).await;
                    }
                }
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::CreateLocalProxyNode {
                addr,
                bind_unbound_accounts,
            } => {
                match create_or_reuse_local_proxy_node(
                    &store,
                    &bridge,
                    addr.as_deref(),
                    bind_unbound_accounts,
                )
                .await
                {
                    Ok(msg) => {
                        let _ = evt_tx.send(BackendEvent::ToastOk(msg)).await;
                    }
                    Err(e) => {
                        let _ = evt_tx.send(BackendEvent::ToastErr(e.to_string())).await;
                    }
                }
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::DeleteProxy(pid) => {
                match store.delete_proxy(&pid) {
                    Ok(()) => {
                        let settings = store.load_settings().unwrap_or_default();
                        if settings.proxy_egress_enabled {
                            let _ = auto_rt.mihomo.sync_with_store(&store, &settings, false).await;
                            if let Ok(proxies) = store.list_proxies() {
                                let _ = bridge.sync_nodes(&proxies).await;
                                bridge.refresh_ide_route_from_nodes(&proxies).await;
                            }
                        } else {
                            bridge.stop_node(&pid).await;
                        }
                        let _ = evt_tx.send(BackendEvent::ToastOk("已删除出口节点".into())).await;
                    }
                    Err(e) => {
                        let _ = evt_tx.send(BackendEvent::ToastErr(e.to_string())).await;
                    }
                }
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::ProbeProxy(pid) => {
                let st = store.clone();
                let br = bridge.clone();
                let art = auto_rt.clone();
                let tx = evt_tx.clone();
                tokio::spawn(async move {
                    let Ok(Some(node)) = st.get_proxy(&pid) else {
                        let _ = tx.send(BackendEvent::ToastErr("出口节点不存在".into())).await;
                        return;
                    };
                    let settings = st.load_settings().unwrap_or_default();
                    let egress_on = settings.proxy_egress_enabled;
                    let mut mihomo_temp_opened = false;
                    if node.is_mihomo() {
                        // 即使在「仅走内置Clash」模式下（proxy_egress_enabled=false），点「测送中」时也临时为 Mihomo
                        // 开放对应 :119XX 内部 listener 并等待端口真正就绪，测完后自动恢复原状。
                        let mut probe_settings = settings.clone();
                        if !probe_settings.proxy_egress_enabled {
                            probe_settings.proxy_egress_enabled = true;
                            mihomo_temp_opened = true;
                        }
                        if let Err(e) = art.mihomo.sync_with_store(&st, &probe_settings, true).await {
                            let kernel_name = probe_settings.active_kernel_display_name();
                            let _ = tx
                                .send(BackendEvent::ToastErr(format!(
                                    "拉起内嵌 {kernel_name} 失败: {e}"
                                )))
                                .await;
                            emit_state(&st, &br, &art, &tx).await;
                            return;
                        }
                        if let Some(mport) = node
                            .upstream_url
                            .rsplit_once(':')
                            .and_then(|(_, p)| p.trim_end_matches('/').parse::<u16>().ok())
                        {
                            let _ = crate::core::mihomo::wait_local_port_ready(mport, 2500).await;
                        }
                    }
                    if let Err(e) = br.ensure_node_running(&node).await {
                        if mihomo_temp_opened {
                            let _ = art.mihomo.sync_with_store(&st, &settings, false).await;
                        }
                        let _ = tx
                            .send(BackendEvent::ToastErr(format!("启动本地桥接失败: {e}")))
                            .await;
                        return;
                    }
                    let res = probe_node_via_bridge(&node).await;
                    let _ = st.update_proxy_probe(&res);
                    if egress_on {
                        if let Ok(proxies) = st.list_proxies() {
                            br.refresh_ide_route_from_nodes(&proxies).await;
                        }
                    } else {
                        br.stop_node(&pid).await;
                        if mihomo_temp_opened {
                            let _ = art.mihomo.sync_with_store(&st, &settings, false).await;
                        }
                    }
                    let _ = tx.send(BackendEvent::ProxyProbed(res)).await;
                    emit_state(&st, &br, &art, &tx).await;
                });
            }
            BackendCmd::ImportProxiesText(raw) => {
                let settings = store.load_settings().unwrap_or_default();
                let hop = settings.default_local_hop.clone();
                match import_proxies_from_text(&store, &raw, Some(&hop)) {
                    Ok((added, skipped, warns)) => {
                        if settings.proxy_egress_enabled {
                            if let Ok(proxies) = store.list_proxies() {
                                let _ = bridge.sync_nodes(&proxies).await;
                            }
                        }
                        let mut msg = format!("出口导入完成：新增 {added}，跳过 {skipped}");
                        if !warns.is_empty() {
                            msg.push_str(&format!("（{} 条风险节点已默认禁用）", warns.len()));
                        }
                        let _ = evt_tx.send(BackendEvent::ToastOk(msg)).await;
                    }
                    Err(e) => {
                        let _ = evt_tx.send(BackendEvent::ToastErr(e.to_string())).await;
                    }
                }
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::BindAccountProxy {
                account_id,
                proxy_id,
            } => {
                match store.bind_account_proxy(&account_id, proxy_id.as_deref()) {
                    Ok(()) => {
                        match sync_ide_route_guarded_for_hot_reload(&store, &bridge).await {
                            Ok(HotReloadIdeRouteOutcome::DeferredWhileIdeRunning {
                                current_proxy,
                                pending_proxy,
                                ..
                            }) => {
                                let _ = evt_tx
                                    .send(BackendEvent::ToastOk(format!(
                                        "已更新绑定出口（{pending_proxy}）；当前 IDE 正在使用 {current_proxy} 运行，为防会话中途跳 IP 暂未热切，请切 IDE 或托管重启生效"
                                    )))
                                    .await;
                            }
                            _ => {
                                let _ = evt_tx
                                    .send(BackendEvent::ToastOk("已更新账号绑定出口".into()))
                                    .await;
                            }
                        }
                    }
                    Err(e) => {
                        let _ = evt_tx.send(BackendEvent::ToastErr(e.to_string())).await;
                    }
                }
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::UnbindDeadAccountsOnProxy(proxy_id) => {
                let proxy_name = store
                    .get_proxy(&proxy_id)
                    .ok()
                    .flatten()
                    .map(|p| p.name)
                    .unwrap_or_else(|| proxy_id.clone());
                let settings = store.load_settings().unwrap_or_default();
                let (active_email, _) = detect_active_system_state(&settings);
                let mut unbound = 0usize;
                if let Ok(accounts) = store.list_accounts() {
                    for acc in accounts {
                        if acc.bound_proxy_id.as_deref() != Some(proxy_id.as_str()) {
                            continue;
                        }
                        let is_dead = acc.disabled
                            || acc.quota.as_ref().is_some_and(|q| q.is_banned());
                        let is_current_active = active_email
                            .as_deref()
                            .is_some_and(|e| e.eq_ignore_ascii_case(&acc.email));
                        if is_dead && !is_current_active {
                            if store.bind_account_proxy(&acc.id, None).is_ok() {
                                unbound += 1;
                            }
                        }
                    }
                }
                if unbound > 0 {
                    let _ = evt_tx
                        .send(BackendEvent::ToastOk(format!(
                            "已从 {proxy_name} 解绑 {unbound} 个已封禁/停用账号"
                        )))
                        .await;
                } else {
                    let _ = evt_tx
                        .send(BackendEvent::ToastOk(format!(
                            "{proxy_name} 当前无需要解绑的封禁/停用账号"
                        )))
                        .await;
                }
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::DeleteAccount(aid) => {
                match store.delete_account(&aid) {
                    Ok(()) => {
                        let _ = sync_ide_route_to_active_account(&store, &bridge).await;
                        let _ = evt_tx.send(BackendEvent::ToastOk("已移除账号记录".into())).await;
                    }
                    Err(e) => {
                        let _ = evt_tx.send(BackendEvent::ToastErr(e.to_string())).await;
                    }
                }
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::ToggleAccountDisabled {
                account_id,
                disabled,
            } => {
                if let Ok(Some(mut acc)) = store.get_account(&account_id) {
                    acc.disabled = disabled;
                    if !disabled {
                        acc.disabled_reason = None;
                    }
                    let _ = store.upsert_account(&acc);
                    let _ = sync_ide_route_to_active_account(&store, &bridge).await;
                }
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::ToggleAccountStarred {
                account_id,
                starred,
            } => {
                if let Err(e) = store.set_account_starred(&account_id, starred) {
                    let _ = evt_tx
                        .send(BackendEvent::ToastErr(format!("更新收藏状态失败: {e}")))
                        .await;
                }
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::RegenerateFingerprint(aid) => {
                if let Ok(Some(mut acc)) = store.get_account(&aid) {
                    acc.device_profile = DeviceProfile::generate();
                    if store.upsert_account(&acc).is_ok() {
                        let _ = evt_tx
                            .send(BackendEvent::ToastOk(format!(
                                "已为 {} 生成全新双层设备指纹",
                                acc.email
                            )))
                            .await;
                    }
                }
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::RefreshSingleQuota(aid) => {
                let st = store.clone();
                let br = bridge.clone();
                let art = auto_rt.clone();
                let tx = evt_tx.clone();
                tokio::spawn(async move {
                    let res = refresh_single_quota_inner(&st, &br, &aid).await;
                    match res {
                        Ok(msg) => {
                            let _ = tx.send(BackendEvent::ToastOk(msg)).await;
                        }
                        Err(e) => {
                            let _ = tx.send(BackendEvent::ToastErr(e.to_string())).await;
                        }
                    }
                    emit_state(&st, &br, &art, &tx).await;
                });
            }
            BackendCmd::RefreshAllDueQuotas { force_all } => {
                let st = store.clone();
                let br = bridge.clone();
                let art = auto_rt.clone();
                let tx = evt_tx.clone();
                let lock = refresh_pass_lock.clone();
                let backoff = refresh_backoff.clone();
                let stop_rx = monitor_stop_tx.subscribe();
                tokio::spawn(async move {
                    run_staggered_quota_refresh_pass(
                        &st, &br, &art, &tx, &lock, &backoff, stop_rx, force_all,
                    )
                    .await;
                });
            }
            BackendCmd::ProbeSingleBan(aid) => {
                let st = store.clone();
                let br = bridge.clone();
                let art = auto_rt.clone();
                let tx = evt_tx.clone();
                tokio::spawn(async move {
                    let res = probe_single_ban_inner(&st, &br, &aid).await;
                    match res {
                        Ok(msg) => {
                            let _ = tx.send(BackendEvent::ToastOk(msg)).await;
                        }
                        Err(e) => {
                            let _ = tx.send(BackendEvent::ToastErr(e.to_string())).await;
                        }
                    }
                    emit_state(&st, &br, &art, &tx).await;
                });
            }
            BackendCmd::SwitchAccount { account_id, opts } => {
                let st = store.clone();
                let br = bridge.clone();
                let art = auto_rt.clone();
                let tx = evt_tx.clone();
                tokio::spawn(async move {
                    let _guard = art.switch_lock.lock().await;
                    match perform_account_switch(&st, &br, &account_id, opts).await {
                        Ok(outcome) => {
                            let _ = tx.send(BackendEvent::SwitchCompleted(Ok(outcome))).await;
                        }
                        Err(e) => {
                            let _ = tx
                                .send(BackendEvent::SwitchCompleted(Err(e.to_string())))
                                .await;
                        }
                    }
                    emit_state(&st, &br, &art, &tx).await;
                });
            }
            BackendCmd::LaunchIdeWithActiveRoute => {
                let st = store.clone();
                let br = bridge.clone();
                let art = auto_rt.clone();
                let tx = evt_tx.clone();
                tokio::spawn(async move {
                    match launch_ide_with_active_route_inner(&st, &br, &[]).await {
                        Ok(msg) => {
                            let _ = tx.send(BackendEvent::ToastOk(msg)).await;
                        }
                        Err(e) => {
                            let _ = tx.send(BackendEvent::ToastErr(e.to_string())).await;
                        }
                    }
                    emit_state(&st, &br, &art, &tx).await;
                });
            }
            BackendCmd::TakeoverRunningIde => {
                let st = store.clone();
                let br = bridge.clone();
                let art = auto_rt.clone();
                let tx = evt_tx.clone();
                tokio::spawn(async move {
                    match takeover_running_ide_inner(&st, &br, &art).await {
                        Ok(msg) => {
                            let _ = tx.send(BackendEvent::ToastOk(msg)).await;
                        }
                        Err(e) => {
                            let _ = tx.send(BackendEvent::ToastErr(e.to_string())).await;
                        }
                    }
                    emit_state(&st, &br, &art, &tx).await;
                });
            }
            BackendCmd::DetectEnvironment => {
                let st = store.clone();
                let br = bridge.clone();
                let art = auto_rt.clone();
                let tx = evt_tx.clone();
                tokio::spawn(async move {
                    emit_state(&st, &br, &art, &tx).await;
                    let _ = tx
                        .send(BackendEvent::ToastOk(
                            "已刷新本机 Antigravity 路径、托管状态与本地代理端口探测".into(),
                        ))
                        .await;
                });
            }
            BackendCmd::PickExecutablePath { target } => {
                let st = store.clone();
                let br = bridge.clone();
                let art = auto_rt.clone();
                let tx = evt_tx.clone();
                tokio::spawn(async move {
                    let (title, label, pattern) = if cfg!(target_os = "macos") {
                        match target.as_str() {
                            "camoufox" => (
                                "选择 Camoufox.app 应用包或可执行文件",
                                "Camoufox (Camoufox.app)",
                                "*.app",
                            ),
                            "agy" => (
                                "选择 Antigravity CLI 可执行文件 (agy)",
                                "Antigravity CLI (agy)",
                                "*",
                            ),
                            "mihomo" => (
                                "选择 Mihomo 内核可执行文件 (mihomo)",
                                "Mihomo (mihomo)",
                                "*",
                            ),
                            _ => (
                                "选择 Antigravity.app 应用包或可执行文件",
                                "Antigravity (Antigravity.app)",
                                "*.app",
                            ),
                        }
                    } else {
                        match target.as_str() {
                            "camoufox" => (
                                "选择 Camoufox 可执行文件 (camoufox.exe)",
                                "Camoufox (camoufox.exe)",
                                "camoufox.exe;*.exe",
                            ),
                            "agy" => (
                                "选择 Antigravity CLI 可执行文件 (agy.exe)",
                                "Antigravity CLI (agy.exe)",
                                "agy.exe;*.exe",
                            ),
                            "mihomo" => (
                                "选择 Mihomo 内核可执行文件 (mihomo.exe)",
                                "Mihomo (mihomo.exe)",
                                "mihomo.exe;*.exe",
                            ),
                            _ => (
                                "选择 Antigravity 可执行文件 (Antigravity.exe)",
                                "Antigravity (Antigravity.exe)",
                                "Antigravity.exe;*.exe",
                            ),
                        }
                    };
                    let picked = tokio::task::spawn_blocking(move || {
                        pick_executable_dialog(title, label, pattern)
                    })
                    .await
                    .ok()
                    .flatten();
                    if let Some(path) = picked {
                        let mut s = st.load_settings().unwrap_or_default();
                        let path_str = path.to_string_lossy().to_string();
                        if target == "camoufox" {
                            s.camoufox_executable = path_str.clone();
                        } else if target == "agy" {
                            s.agy_executable = path_str.clone();
                        } else if target == "mihomo" {
                            s.mihomo_executable = path_str.clone();
                            art.mihomo.clear_version_cache().await;
                        } else {
                            s.antigravity_classic_executable = path_str.clone();
                        }
                        if let Err(e) = st.save_settings(&s) {
                            let _ = tx.send(BackendEvent::ToastErr(e.to_string())).await;
                        } else {
                            let _ = tx
                                .send(BackendEvent::ToastOk(format!(
                                    "已更新客户端路径: {path_str}"
                                )))
                                .await;
                        }
                        emit_state(&st, &br, &art, &tx).await;
                    }
                });
            }
            BackendCmd::InstallAgyCli { proxy_addr } => {
                let st = store.clone();
                let br = bridge.clone();
                let art = auto_rt.clone();
                let tx = evt_tx.clone();
                tokio::spawn(async move {
                    let norm_proxy = proxy_addr
                        .as_deref()
                        .map(crate::bridge::normalize_local_hop_input)
                        .filter(|s| !s.is_empty());
                    let toast_init = if cfg!(target_os = "macos") {
                        "正在打开终端执行官方 agy CLI 安装脚本，完成后将自动刷新状态..."
                    } else {
                        "正在打开 PowerShell 执行官方 agy CLI 安装脚本，完成后将自动刷新状态..."
                    };
                    let _ = tx.send(BackendEvent::ToastOk(toast_init.into())).await;
                    let data_dir_for_cli = st.data_dir().to_path_buf();
                    let res = tokio::task::spawn_blocking(move || -> Result<()> {
                        #[cfg(not(windows))]
                        let _ = &data_dir_for_cli;
                        #[cfg(windows)]
                        {
                            let proxy_url = norm_proxy.as_deref().map(|raw| {
                                if raw.contains("://") {
                                    raw.to_string()
                                } else {
                                    format!("http://{raw}")
                                }
                            });
                            let enriched_path =
                                crate::core::gemini_bridge::build_enriched_path(&data_dir_for_cli);
                            let mut cmd = std::process::Command::new("powershell.exe");
                            cmd.env("PATH", enriched_path)
                                .env("NODE_USE_ENV_PROXY", "1")
                                .args([
                                    "-NoProfile",
                                    "-ExecutionPolicy",
                                    "Bypass",
                                    "-Command",
                                    "[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12; \
                                     Write-Host '[agy-route] 正在运行 Google 官方 Antigravity CLI 安装脚本...' -ForegroundColor Cyan; \
                                     $p = $env:HTTPS_PROXY; \
                                     if ($p) { $script = Invoke-RestMethod -Uri 'https://antigravity.google/cli/install.ps1' -Proxy $p } else { $script = Invoke-RestMethod -Uri 'https://antigravity.google/cli/install.ps1' }; \
                                     Invoke-Expression $script; \
                                     Write-Host ''; Write-Host '安装流程结束，可关闭本窗口返回 agy-route。' -ForegroundColor Green; \
                                     Start-Sleep -Seconds 2",
                                ]);
                            if let Some(ref p) = proxy_url {
                                cmd.env("HTTP_PROXY", p);
                                cmd.env("HTTPS_PROXY", p);
                                cmd.env("ALL_PROXY", p);
                                cmd.env("http_proxy", p);
                                cmd.env("https_proxy", p);
                                cmd.env("all_proxy", p);
                            }
                            let mut child = cmd
                                .spawn()
                                .map_err(|e| anyhow!("启动 PowerShell 安装窗口失败: {e}"))?;
                            let _ = child.wait();
                            Ok(())
                        }
                        #[cfg(target_os = "macos")]
                        {
                            let done_marker = std::env::temp_dir().join(format!(
                                "agy-route-cli-install-{}.done",
                                uuid::Uuid::new_v4()
                            ));
                            let _ = std::fs::remove_file(&done_marker);
                            let marker_q = format!("'{}'", done_marker.display().to_string().replace('\'', "'\\''"));
                            let proxy_prefix = norm_proxy
                                .as_deref()
                                .map(|raw| {
                                    let u = if raw.contains("://") {
                                        raw.to_string()
                                    } else {
                                        format!("http://{raw}")
                                    };
                                    let q = format!("'{}'", u.replace('\'', "'\\''"));
                                    format!(
                                        "export HTTP_PROXY={q} HTTPS_PROXY={q} ALL_PROXY={q} http_proxy={q} https_proxy={q} all_proxy={q} && "
                                    )
                                })
                                .unwrap_or_default();
                            let shell_cmd = format!(
                                "{proxy_prefix}printf '\\033[36m[agy-route] 正在执行 Google 官方 Antigravity CLI 安装脚本...\\033[0m\\n' && \
                                 (curl -fsSL https://antigravity.google/cli/install.sh | bash); \
                                 touch {marker_q}; \
                                 printf '\\n\\033[32m安装流程已结束，可关闭本窗口返回 agy-route。\\033[0m\\n'"
                            );
                            let apple_script = r#"
                                set cmdText to system attribute "AGY_INSTALL_CMD"
                                tell application "Terminal"
                                    activate
                                    do script cmdText
                                end tell
                            "#;
                            let out = std::process::Command::new("/usr/bin/osascript")
                                .arg("-e")
                                .arg(apple_script)
                                .env("AGY_INSTALL_CMD", shell_cmd)
                                .output()
                                .map_err(|e| anyhow!("启动 macOS Terminal 安装窗口失败: {e}"))?;
                            if !out.status.success() {
                                let err = String::from_utf8_lossy(&out.stderr);
                                anyhow::bail!("拉起 macOS Terminal 失败: {}", err.trim());
                            }
                            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(180);
                            while std::time::Instant::now() < deadline {
                                if done_marker.exists() {
                                    let _ = std::fs::remove_file(&done_marker);
                                    break;
                                }
                                std::thread::sleep(std::time::Duration::from_millis(500));
                            }
                            Ok(())
                        }
                        #[cfg(not(any(windows, target_os = "macos")))]
                        {
                            let _ = norm_proxy;
                            anyhow::bail!("当前平台暂不支持一键安装 agy CLI")
                        }
                    })
                    .await
                    .map_err(|e| anyhow!("安装线程异常: {e}"))
                    .and_then(|r| r);

                    match res {
                        Ok(()) => {
                            let s = st.load_settings().unwrap_or_default();
                            if let Some(p) = crate::core::process::detect_agy_cli_path(&s) {
                                let _ = tx
                                    .send(BackendEvent::ToastOk(format!(
                                        "agy CLI 安装成功：{}",
                                        p.display()
                                    )))
                                    .await;
                            } else {
                                let _ = tx
                                    .send(BackendEvent::ToastOk(
                                        "安装窗口已关闭；若刚完成安装，可点击右上角「重新探测」刷新"
                                            .into(),
                                    ))
                                    .await;
                            }
                            emit_state(&st, &br, &art, &tx).await;
                        }
                        Err(e) => {
                            let _ = tx.send(BackendEvent::ToastErr(e.to_string())).await;
                        }
                    }
                });
            }
            BackendCmd::ProbeLocalHop { addr } => {
                let st = store.clone();
                let br = bridge.clone();
                let art = auto_rt.clone();
                let tx = evt_tx.clone();
                tokio::spawn(async move {
                    let norm = crate::bridge::normalize_local_hop_input(&addr);
                    if norm.is_empty() {
                        let _ = tx
                            .send(BackendEvent::ToastOk(
                                "当前为直连模式（不使用本地前置跳板）".into(),
                            ))
                            .await;
                        return;
                    }
                    let stripped = norm
                        .trim_start_matches("http://")
                        .trim_start_matches("https://")
                        .trim_start_matches("socks5://")
                        .trim_start_matches("socks5h://")
                        .trim_end_matches('/');
                    let parsed = stripped.rsplit_once(':').and_then(|(h, p)| {
                        let host = h.trim().trim_matches(['[', ']']);
                        p.trim().parse::<u16>().ok().map(|port| (host.to_string(), port))
                    });
                    let Some((host, port)) = parsed else {
                        let _ = tx
                            .send(BackendEvent::ToastErr(format!(
                                "代理地址格式无效：{addr}（请填纯端口号如 7890，或 127.0.0.1:7890）"
                            )))
                            .await;
                        return;
                    };
                    match crate::bridge::check_local_port_open(&host, port, 800).await {
                        Some(ms) => {
                            let _ = tx
                                .send(BackendEvent::ToastOk(format!(
                                    "前置代理 {host}:{port} 已在线连通（{ms}ms）"
                                )))
                                .await;
                            emit_state(&st, &br, &art, &tx).await;
                        }
                        None => {
                            let _ = tx
                                .send(BackendEvent::ToastErr(format!(
                                    "端口 {host}:{port} 当前未监听，请确认代理客户端已启动且端口一致"
                                )))
                                .await;
                        }
                    }
                });
            }
            BackendCmd::SwitchToBestNextIde => {
                let st = store.clone();
                let br = bridge.clone();
                let art = auto_rt.clone();
                let tx = evt_tx.clone();
                tokio::spawn(async move {
                    match switch_to_best_next_ide_inner(&st, &br, &art, None, None, None).await {
                        Ok(outcome) => {
                            let _ = tx.send(BackendEvent::SwitchCompleted(Ok(outcome))).await;
                        }
                        Err(e) => {
                            let _ = tx
                                .send(BackendEvent::SwitchCompleted(Err(e.to_string())))
                                .await;
                        }
                    }
                    emit_state(&st, &br, &art, &tx).await;
                });
            }
            BackendCmd::CancelPendingAutoSwitch => {
                auto_rt.cancel_pending().await;
                let _ = evt_tx
                    .send(BackendEvent::ToastOk("已取消本次自动换号（3 分钟内暂停提醒）".into()))
                    .await;
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::InstallIdeShortcut => {
                let s = store.load_settings().unwrap_or_default();
                match install_ide_shortcut(&s) {
                    Ok(p) => {
                        let _ = evt_tx
                            .send(BackendEvent::ToastOk(format!(
                                "已创建桌面「Antigravity 启动器」快捷方式: {}",
                                p.display()
                            )))
                            .await;
                    }
                    Err(e) => {
                        let _ = evt_tx.send(BackendEvent::ToastErr(e.to_string())).await;
                    }
                }
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::RemoveIdeShortcut => {
                match remove_ide_shortcut() {
                    Ok(true) => {
                        let _ = evt_tx
                            .send(BackendEvent::ToastOk("已移除桌面「Antigravity 启动器」快捷方式".into()))
                            .await;
                    }
                    Ok(false) => {
                        let _ = evt_tx
                            .send(BackendEvent::ToastOk("桌面「Antigravity 启动器」快捷方式不存在".into()))
                            .await;
                    }
                    Err(e) => {
                        let _ = evt_tx.send(BackendEvent::ToastErr(e.to_string())).await;
                    }
                }
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::SetAutostart(enabled) => {
                match set_autostart(enabled) {
                    Ok(st) => {
                        let msg = if st.enabled {
                            format!(
                                "已开启开机自启（登录时静默驻留托盘并守护 18921 路由）: {}",
                                st.command.unwrap_or(st.expected_command)
                            )
                        } else {
                            "已关闭 Windows 开机自启".to_string()
                        };
                        let _ = evt_tx.send(BackendEvent::ToastOk(msg)).await;
                    }
                    Err(e) => {
                        let _ = evt_tx.send(BackendEvent::ToastErr(e.to_string())).await;
                    }
                }
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::StartOAuth {
                proxy_id,
                client_key,
                reauth_account_id,
            } => {
                // 若是针对已有账号的「重新授权」，自动预置其已绑定的 Camoufox Profile 目录，免新建窗口
                let preset_profile = reauth_account_id
                    .as_deref()
                    .and_then(|aid| store.get_account(aid).ok().flatten())
                    .and_then(|acc| acc.browser_profile_dir)
                    .map(|p| PathBuf::from(p.trim()))
                    .filter(|p| p.is_dir());
                *oauth_profile_dir.lock().await = preset_profile;
                let st = store.clone();
                let br = bridge.clone();
                let art = auto_rt.clone();
                let tx = evt_tx.clone();
                let cancel_slot = oauth_cancel.clone();
                let profile_slot = oauth_profile_dir.clone();
                tokio::spawn(async move {
                    let res = run_oauth_task(
                        &st,
                        &br,
                        &proxy_id,
                        client_key.as_deref(),
                        &tx,
                        &cancel_slot,
                        &profile_slot,
                    )
                    .await;
                    match res {
                        Ok(email) => {
                            let _ = tx.send(BackendEvent::OAuthFinished(Ok(email))).await;
                        }
                        Err(e) => {
                            let _ = tx
                                .send(BackendEvent::OAuthFinished(Err(e.to_string())))
                                .await;
                        }
                    }
                    emit_state(&st, &br, &art, &tx).await;
                });
            }
            BackendCmd::OpenOAuthInBrowser {
                proxy_id,
                local_port: _,
                auth_url,
            } => {
                let st = store.clone();
                let br = bridge.clone();
                let tx = evt_tx.clone();
                let profile_slot = oauth_profile_dir.clone();
                tokio::spawn(async move {
                    let res: Result<String> = async {
                        let settings = st.load_settings()?;
                        let (browser_target, label, country_code) =
                            if settings.proxy_egress_enabled && !proxy_id.trim().is_empty() {
                                let proxy = st
                                    .get_proxy(&proxy_id)?
                                    .ok_or_else(|| anyhow!("所选出口代理不存在"))?;
                                let port = ensure_or_reuse_proxy_port(&br, &proxy).await?;
                                (
                                    ProxyTarget::LocalPort(port),
                                    format!("127.0.0.1:{port} ({})", proxy.name),
                                    proxy.country_code,
                                )
                            } else {
                                let t = ProxyTarget::from_hop_setting(&settings.default_local_hop);
                                let disp = t.display_label();
                                (t, disp, None)
                            };
                        let existing_dir = profile_slot.lock().await.clone();
                        let dir = match existing_dir {
                            Some(d) if d.is_dir() => d,
                            _ => {
                                let created = create_oauth_profile_named(
                                    &settings,
                                    st.data_dir(),
                                    &label,
                                    country_code.as_deref(),
                                )?;
                                *profile_slot.lock().await = Some(created.clone());
                                created
                            }
                        };
                        let outcome = launch_camoufox_profile_for_target(
                            &settings,
                            st.data_dir(),
                            &dir,
                            country_code.as_deref(),
                            &browser_target,
                            Some(&auth_url),
                        )?;
                        let action = if outcome.reused_running {
                            "已在运行中的隔离窗口打开授权页"
                        } else {
                            "已拉起 Camoufox 隔离浏览器"
                        };
                        Ok(format!(
                            "{action} · 经 {label}，授权完成后将自动绑定该窗口"
                        ))
                    }
                    .await;
                    match res {
                        Ok(msg) => {
                            let _ = tx.send(BackendEvent::OAuthProgress(msg.clone())).await;
                            let _ = tx.send(BackendEvent::ToastOk(msg)).await;
                        }
                        Err(e) => {
                            let _ = tx.send(BackendEvent::ToastErr(e.to_string())).await;
                        }
                    }
                });
            }
            BackendCmd::ImportRefreshTokenViaProxy {
                proxy_id,
                raw_input,
            } => {
                let st = store.clone();
                let br = bridge.clone();
                let art = auto_rt.clone();
                let tx = evt_tx.clone();
                tokio::spawn(async move {
                    let res = import_refresh_token_via_proxy_inner(
                        &st,
                        &br,
                        &proxy_id,
                        &raw_input,
                        Some(&tx),
                    )
                    .await;
                    match res {
                        Ok(summary) => {
                            let _ = tx.send(BackendEvent::OAuthFinished(Ok(summary))).await;
                        }
                        Err(e) => {
                            let _ = tx
                                .send(BackendEvent::OAuthFinished(Err(e.to_string())))
                                .await;
                        }
                    }
                    emit_state(&st, &br, &art, &tx).await;
                });
            }
            BackendCmd::CancelOAuth => {
                if let Some(cancel) = oauth_cancel.lock().await.take() {
                    let _ = cancel.send(true);
                }
                *oauth_profile_dir.lock().await = None;
            }
            BackendCmd::InstallCamoufox { proxy_addr } => {
                if camoufox_installing.swap(true, Ordering::SeqCst) {
                    let _ = evt_tx
                        .send(BackendEvent::ToastOk("Camoufox 内核正在下载安装中，请稍候…".into()))
                        .await;
                    continue;
                }
                let st = store.clone();
                let br = bridge.clone();
                let art = auto_rt.clone();
                let tx = evt_tx.clone();
                let flag = camoufox_installing.clone();
                tokio::spawn(async move {
                    let settings = st.load_settings().unwrap_or_default();
                    let data_dir = st.data_dir().to_path_buf();
                    // 自动选路：优先显式传入的代理（如向导当前选中的跳板）-> 已保存的本机前置 hop -> 首个在线桥接端口 -> 直连
                    let explicit_proxy = proxy_addr
                        .as_deref()
                        .map(crate::bridge::normalize_local_hop_input)
                        .filter(|s| !s.is_empty());
                    let proxy_override = if explicit_proxy.is_some() {
                        explicit_proxy
                    } else if !settings.default_local_hop.trim().is_empty() {
                        Some(settings.default_local_hop.trim().to_string())
                    } else {
                        let snaps = br.status_snapshots().await;
                        snaps
                            .into_iter()
                            .find(|b| b.listening)
                            .map(|b| format!("http://127.0.0.1:{}", b.local_port))
                    };
                    let tx_prog = tx.clone();
                    let res = install_camoufox_from_github(
                        &data_dir,
                        proxy_override.as_deref(),
                        &settings.github_download_mirror,
                        move |prog| {
                            let _ = tx_prog.try_send(BackendEvent::CamoufoxInstallProgress(prog));
                        },
                    )
                    .await;
                    flag.store(false, Ordering::SeqCst);
                    match res {
                        Ok((exe, ver)) => {
                            let _ = tx
                                .send(BackendEvent::ToastOk(format!(
                                    "Camoufox 内核安装完成 ({}) · {}",
                                    ver.as_deref().unwrap_or("最新版"),
                                    exe.display()
                                )))
                                .await;
                        }
                        Err(e) => {
                            let _ = tx
                                .send(BackendEvent::CamoufoxInstallProgress(
                                    CamoufoxInstallProgress::default(),
                                ))
                                .await;
                            let _ = tx
                                .send(BackendEvent::ToastErr(format!("安装 Camoufox 失败: {e}")))
                                .await;
                        }
                    }
                    emit_state(&st, &br, &art, &tx).await;
                });
            }
            BackendCmd::SyncBrowserProfiles => {
                let settings = store.load_settings().unwrap_or_default();
                let reg_path = PathBuf::from(&settings.browser_registry_path);
                match sync_browser_profiles_from_registry(&store, &reg_path) {
                    Ok(rep) => {
                        let _ = evt_tx
                            .send(BackendEvent::ToastOk(format!(
                                "存量浏览器 Profile 认领完成：新绑定 {} 个，已绑定 {} 个（台账含 {} 个 Camoufox）",
                                rep.matched_updated, rep.already_bound, rep.total_camoufox_in_registry
                            )))
                            .await;
                    }
                    Err(e) => {
                        let _ = evt_tx.send(BackendEvent::ToastErr(e.to_string())).await;
                    }
                }
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::BindAccountBrowserProfile {
                account_id,
                profile_dir,
            } => {
                let cleaned = profile_dir
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let valid_res = if let Some(ref dir) = cleaned {
                    let p = PathBuf::from(dir);
                    if !p.is_dir() {
                        Err(anyhow!("指定 Profile 目录不存在: {}", p.display()))
                    } else {
                        let abs = std::fs::canonicalize(&p).unwrap_or(p);
                        let norm = abs
                            .to_string_lossy()
                            .trim_start_matches(r"\\?\")
                            .to_string();
                        store.bind_account_browser_profile(&account_id, Some(&norm))
                    }
                } else {
                    store.bind_account_browser_profile(&account_id, None)
                };
                match valid_res {
                    Ok(()) => {
                        let msg = if cleaned.is_none() {
                            "已解绑该账号的隔离浏览器 Profile".to_string()
                        } else {
                            "已绑定隔离浏览器 Profile 目录".to_string()
                        };
                        let _ = evt_tx.send(BackendEvent::ToastOk(msg)).await;
                    }
                    Err(e) => {
                        let _ = evt_tx.send(BackendEvent::ToastErr(e.to_string())).await;
                    }
                }
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::UpdateAccountNotes { account_id, notes } => {
                match store.update_account_notes(&account_id, &notes) {
                    Ok(()) => {
                        let _ = evt_tx
                            .send(BackendEvent::ToastOk("已保存账号备注".into()))
                            .await;
                    }
                    Err(e) => {
                        let _ = evt_tx.send(BackendEvent::ToastErr(e.to_string())).await;
                    }
                }
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::UpdateAccountCliAlias { account_id, alias } => {
                match store.update_account_cli_alias(&account_id, &alias) {
                    Ok(saved) => {
                        let s = store.load_settings().unwrap_or_default();
                        if let Ok(accs) = store.list_accounts() {
                            sync_cli_shims_if_installed(store.data_dir(), &accs, s.cli_override_agy);
                        }
                        let msg = if saved.is_empty() {
                            "已清除终端短别名".to_string()
                        } else if s.cli_override_agy {
                            format!("已保存别名：终端可用 agyr-{saved} / agy-{saved}")
                        } else {
                            format!("已保存别名：终端可用 agyr-{saved}")
                        };
                        let _ = evt_tx.send(BackendEvent::ToastOk(msg)).await;
                    }
                    Err(e) => {
                        let _ = evt_tx.send(BackendEvent::ToastErr(e.to_string())).await;
                    }
                }
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::InstallCliShims => {
                let s = store.load_settings().unwrap_or_default();
                let accs = store.list_accounts().unwrap_or_default();
                match install_cli_shims(store.data_dir(), &accs, s.cli_override_agy) {
                    Ok(st) => {
                        let _ = evt_tx
                            .send(BackendEvent::ToastOk(format!(
                                "已安装终端启动器（{} 个命令），新开终端即可直接输入 agyr",
                                st.generated_commands.len()
                            )))
                            .await;
                    }
                    Err(e) => {
                        let _ = evt_tx.send(BackendEvent::ToastErr(e.to_string())).await;
                    }
                }
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::UninstallCliShims => {
                match uninstall_cli_shims(store.data_dir()) {
                    Ok(_) => {
                        let _ = evt_tx
                            .send(BackendEvent::ToastOk("已卸载 agyr 终端启动器并清理 PATH".into()))
                            .await;
                    }
                    Err(e) => {
                        let _ = evt_tx.send(BackendEvent::ToastErr(e.to_string())).await;
                    }
                }
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::InstallCliStatusline => {
                match crate::core::cli_statusline::install_statusline_config(false) {
                    Ok(_) => {
                        let _ = evt_tx
                            .send(BackendEvent::ToastOk(
                                "已启用 agy CLI 原生 2 行遥测状态栏，重启 agy / agyr 立即生效"
                                    .into(),
                            ))
                            .await;
                    }
                    Err(e) => {
                        let _ = evt_tx.send(BackendEvent::ToastErr(e.to_string())).await;
                    }
                }
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::UninstallCliStatusline => {
                match crate::core::cli_statusline::uninstall_statusline_config() {
                    Ok(_) => {
                        let _ = evt_tx
                            .send(BackendEvent::ToastOk(
                                "已移除 agy CLI 自定义遥测状态栏，恢复默认内置状态栏".into(),
                            ))
                            .await;
                    }
                    Err(e) => {
                        let _ = evt_tx.send(BackendEvent::ToastErr(e.to_string())).await;
                    }
                }
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::SkipOnboarding => {
                let mut s = store.load_settings().unwrap_or_default();
                if !s.onboarding_completed {
                    s.onboarding_completed = true;
                    let _ = store.save_settings(&s);
                }
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::CompleteOnboarding(opts) => {
                let mut s = store.load_settings().unwrap_or_default();
                s.default_local_hop =
                    crate::bridge::normalize_local_hop_input(&opts.default_local_hop);
                s.onboarding_completed = true;
                let _ = store.save_settings(&s);
                bridge
                    .set_ide_split_policy(IdeSplitPolicy::from_settings(&s))
                    .await;

                let mut done_items: Vec<&'static str> = Vec::new();
                let mut errs: Vec<String> = Vec::new();

                if opts.install_shortcut {
                    match install_ide_shortcut(&s) {
                        Ok(_) => done_items.push("Antigravity 启动器"),
                        Err(e) => errs.push(format!("快捷方式: {e}")),
                    }
                }
                if opts.enable_autostart {
                    match set_autostart(true) {
                        Ok(_) => done_items.push("开机自启"),
                        Err(e) => errs.push(format!("开机自启: {e}")),
                    }
                }
                if opts.install_cli_shims {
                    let accs = store.list_accounts().unwrap_or_default();
                    match install_cli_shims(store.data_dir(), &accs, s.cli_override_agy) {
                        Ok(_) => done_items.push("agyr命令"),
                        Err(e) => errs.push(format!("agyr命令: {e}")),
                    }
                }
                if opts.enable_cli_statusline {
                    match crate::core::cli_statusline::install_statusline_config(false) {
                        Ok(_) => done_items.push("CLI状态栏"),
                        Err(e) => errs.push(format!("CLI状态栏: {e}")),
                    }
                }
                if opts.capture_keyring {
                    match capture_current_keyring_account()
                        .and_then(|item| commit_imported_accounts(&store, vec![item]))
                    {
                        Ok(_) => done_items.push("捕获当前账号"),
                        Err(e) => errs.push(format!("捕获账号: {e}")),
                    }
                }
                if opts.create_local_proxy {
                    let hop_opt = if s.default_local_hop.trim().is_empty() {
                        None
                    } else {
                        Some(s.default_local_hop.as_str())
                    };
                    match create_or_reuse_local_proxy_node(&store, &bridge, hop_opt, true).await {
                        Ok(_) => done_items.push("本机代理节点"),
                        Err(e) => errs.push(format!("本机代理: {e}")),
                    }
                }

                if errs.is_empty() {
                    let msg = if done_items.is_empty() {
                        "初始化已完成，欢迎使用 agy-route".to_string()
                    } else {
                        format!("初始化完成：已就绪 {}", done_items.join(" · "))
                    };
                    let _ = evt_tx.send(BackendEvent::ToastOk(msg)).await;
                } else {
                    let prefix = if done_items.is_empty() {
                        String::new()
                    } else {
                        format!("已完成 {}；", done_items.join(" · "))
                    };
                    let _ = evt_tx
                        .send(BackendEvent::ToastErr(format!(
                            "{prefix}部分项失败：{}",
                            errs.join("；")
                        )))
                        .await;
                }
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::CleanLegacyPsProfile => {
                match clean_legacy_ps_profile_agy_wrapper() {
                    Ok(msg) => {
                        let _ = evt_tx.send(BackendEvent::ToastOk(msg)).await;
                    }
                    Err(e) => {
                        let _ = evt_tx.send(BackendEvent::ToastErr(e.to_string())).await;
                    }
                }
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::InstallMcpClient(target) => {
                match install_mcp_to_client(&target) {
                    Ok(msg) => {
                        let _ = evt_tx.send(BackendEvent::ToastOk(msg)).await;
                    }
                    Err(e) => {
                        let _ = evt_tx.send(BackendEvent::ToastErr(e.to_string())).await;
                    }
                }
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::UninstallMcpClient(target) => {
                match uninstall_mcp_from_client(&target) {
                    Ok(msg) => {
                        let _ = evt_tx.send(BackendEvent::ToastOk(msg)).await;
                    }
                    Err(e) => {
                        let _ = evt_tx.send(BackendEvent::ToastErr(e.to_string())).await;
                    }
                }
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::InstallAcpClient(target) => {
                let settings = store.load_settings().unwrap_or_default();
                match install_acp_to_client_with_store(&target, &store, &settings) {
                    Ok(items) => {
                        let msg = format!("已接入 ACP：{}", items.join("、"));
                        let _ = evt_tx.send(BackendEvent::ToastOk(msg)).await;
                    }
                    Err(e) => {
                        let _ = evt_tx.send(BackendEvent::ToastErr(e.to_string())).await;
                    }
                }
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::UninstallAcpClient(target) => {
                match uninstall_acp_from_client_with_store(&target, &store) {
                    Ok(items) => {
                        let msg = if items.is_empty() {
                            "未检测到可移除的 ACP 配置条目".to_string()
                        } else {
                            format!("已移除 ACP：{}", items.join("、"))
                        };
                        let _ = evt_tx.send(BackendEvent::ToastOk(msg)).await;
                    }
                    Err(e) => {
                        let _ = evt_tx.send(BackendEvent::ToastErr(e.to_string())).await;
                    }
                }
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::RunAcpSelfTest(account_query) => {
                let st = store.clone();
                let tx = evt_tx.clone();
                tokio::spawn(async move {
                    let report = run_acp_self_test(&st, account_query.as_deref()).await;
                    let toast = if report.ok {
                        BackendEvent::ToastOk(format!(
                            "ACP 握手自检通过（{}ms · agy v{} · {} 个模型）",
                            report.latency_ms, report.agy_version, report.models_count
                        ))
                    } else {
                        BackendEvent::ToastErr(format!(
                            "ACP 自检失败: {}",
                            report.error.as_deref().unwrap_or("未知错误")
                        ))
                    };
                    let _ = tx.send(BackendEvent::AcpSelfTestDone(report)).await;
                    let _ = tx.send(toast).await;
                });
            }
            BackendCmd::OpenAccountBrowser { account_id, url } => {
                let st = store.clone();
                let br = bridge.clone();
                let art = auto_rt.clone();
                let tx = evt_tx.clone();
                tokio::spawn(async move {
                    match open_account_browser_inner(&st, &br, &account_id, url.as_deref()).await {
                        Ok(msg) => {
                            let _ = tx.send(BackendEvent::ToastOk(msg)).await;
                        }
                        Err(e) => {
                            let _ = tx.send(BackendEvent::ToastErr(e.to_string())).await;
                        }
                    }
                    emit_state(&st, &br, &art, &tx).await;
                });
            }
            BackendCmd::VerifyAccountInBrowser(account_id) => {
                let st = store.clone();
                let br = bridge.clone();
                let art = auto_rt.clone();
                let tx = evt_tx.clone();
                tokio::spawn(async move {
                    match verify_account_in_browser_inner(&st, &br, &account_id).await {
                        Ok(msg) => {
                            let _ = tx.send(BackendEvent::ToastOk(msg)).await;
                        }
                        Err(e) => {
                            let _ = tx.send(BackendEvent::ToastErr(e.to_string())).await;
                        }
                    }
                    emit_state(&st, &br, &art, &tx).await;
                });
            }
            BackendCmd::ImportAccountsPath(path) => {
                match parse_accounts_from_path_report(&path).and_then(|report| {
                    ensure_non_empty_import(&report)?;
                    let (added, updated) =
                        commit_imported_accounts(&store, report.accounts.clone())?;
                    Ok(format_import_summary(added, updated, &report))
                }) {
                    Ok(msg) => {
                        let _ = evt_tx.send(BackendEvent::ToastOk(msg)).await;
                    }
                    Err(e) => {
                        let _ = evt_tx.send(BackendEvent::ToastErr(e.to_string())).await;
                    }
                }
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::ImportAccountsText(raw) => {
                match parse_accounts_from_text_report(&raw, None).and_then(|report| {
                    ensure_non_empty_import(&report)?;
                    let (added, updated) =
                        commit_imported_accounts(&store, report.accounts.clone())?;
                    Ok(format_import_summary(added, updated, &report))
                }) {
                    Ok(msg) => {
                        let _ = evt_tx.send(BackendEvent::ToastOk(msg)).await;
                    }
                    Err(e) => {
                        let _ = evt_tx.send(BackendEvent::ToastErr(e.to_string())).await;
                    }
                }
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::ExportAccountsToFile {
                account_ids,
                format,
            } => {
                let st = store.clone();
                let tx = evt_tx.clone();
                tokio::spawn(async move {
                    let all = match st.list_accounts() {
                        Ok(list) => list,
                        Err(e) => {
                            let _ = tx
                                .send(BackendEvent::ToastErr(format!("读取账号库失败: {e}")))
                                .await;
                            return;
                        }
                    };
                    let selected: Vec<AccountRecord> = account_ids
                        .iter()
                        .filter_map(|id| all.iter().find(|a| &a.id == id).cloned())
                        .collect();
                    let refs: Vec<&AccountRecord> = selected.iter().collect();
                    let content = match crate::core::importer::format_accounts_credentials(&refs, format) {
                        Ok(c) => c,
                        Err(e) => {
                            let _ = tx.send(BackendEvent::ToastErr(e.to_string())).await;
                            return;
                        }
                    };
                    let default_name = crate::core::importer::suggest_export_filename(&refs, format);
                    let (filter_label, pattern) = format.dialog_filter();
                    let def_ext = format.file_ext();
                    let picked = tokio::task::spawn_blocking(move || {
                        crate::core::discovery::save_file_dialog(
                            "导出账号凭据",
                            &default_name,
                            filter_label,
                            pattern,
                            def_ext,
                        )
                    })
                    .await
                    .ok()
                    .flatten();
                    let Some(path) = picked else {
                        return;
                    };
                    let write_res = (|| -> anyhow::Result<()> {
                        crate::core::keyring_win::atomic_write(&path, content.as_bytes())?;
                        #[cfg(unix)]
                        {
                            use std::os::unix::fs::PermissionsExt;
                            let _ = std::fs::set_permissions(
                                &path,
                                std::fs::Permissions::from_mode(0o600),
                            );
                        }
                        Ok(())
                    })();
                    match write_res {
                        Ok(()) => {
                            let _ = tx
                                .send(BackendEvent::ToastOk(format!(
                                    "已导出 {} 个账号凭据至 {}",
                                    refs.len(),
                                    path.display()
                                )))
                                .await;
                        }
                        Err(e) => {
                            let _ = tx
                                .send(BackendEvent::ToastErr(format!("保存凭据文件失败: {e}")))
                                .await;
                        }
                    }
                });
            }
            BackendCmd::ExportSyncBundle {
                passphrase,
                with_browser_profiles,
            } => {
                let st = store.clone();
                let tx = evt_tx.clone();
                tokio::spawn(async move {
                    if passphrase.chars().count() < 4 {
                        let _ = tx
                            .send(BackendEvent::ToastErr("加密口令至少需要 4 个字符".into()))
                            .await;
                        let _ = tx.send(BackendEvent::SyncBundleFinished).await;
                        return;
                    }
                    let default_name = format!(
                        "agy-route-sync-{}.agybundle",
                        chrono::Local::now().format("%Y%m%d-%H%M")
                    );
                    let picked = tokio::task::spawn_blocking(move || {
                        crate::core::discovery::save_file_dialog(
                            "导出跨端加密同步包",
                            &default_name,
                            "agy-route 加密同步包 (*.agybundle)",
                            "*.agybundle",
                            "agybundle",
                        )
                    })
                    .await
                    .ok()
                    .flatten();
                    let Some(path) = picked else {
                        let _ = tx.send(BackendEvent::SyncBundleFinished).await;
                        return;
                    };
                    let opts = crate::core::bundle::BundleExportOptions {
                        with_browser_profiles,
                        ..Default::default()
                    };
                    let path_for_task = path.clone();
                    let res = tokio::task::spawn_blocking(move || {
                        crate::core::bundle::export_bundle(&st, &path_for_task, &passphrase, &opts)
                    })
                    .await;
                    match res {
                        Ok(Ok(summary)) => {
                            let kb = (summary.file_size_bytes as f64) / 1024.0;
                            let size_label = if kb >= 1024.0 {
                                format!("{:.2} MB", kb / 1024.0)
                            } else {
                                format!("{:.1} KB", kb)
                            };
                            let prof_note = if summary.browser_profile_count > 0 {
                                format!("、{} 个浏览器态", summary.browser_profile_count)
                            } else {
                                String::new()
                            };
                            let _ = tx
                                .send(BackendEvent::ToastOk(format!(
                                    "同步包已加密导出（{} 代理、{} 账号{}，{}）→ {}",
                                    summary.proxy_count,
                                    summary.account_count,
                                    prof_note,
                                    size_label,
                                    summary.output_path
                                )))
                                .await;
                        }
                        Ok(Err(e)) => {
                            let _ = tx
                                .send(BackendEvent::ToastErr(format!("导出同步包失败: {e}")))
                                .await;
                        }
                        Err(e) => {
                            let _ = tx
                                .send(BackendEvent::ToastErr(format!("导出任务异常: {e}")))
                                .await;
                        }
                    }
                    let _ = tx.send(BackendEvent::SyncBundleFinished).await;
                });
            }
            BackendCmd::ImportSyncBundle {
                passphrase,
                replace,
                sync_local_hop,
            } => {
                let st = store.clone();
                let br = bridge.clone();
                let ar = auto_rt.clone();
                let tx = evt_tx.clone();
                tokio::spawn(async move {
                    if passphrase.chars().count() < 4 {
                        let _ = tx
                            .send(BackendEvent::ToastErr("解密口令至少需要 4 个字符".into()))
                            .await;
                        let _ = tx.send(BackendEvent::SyncBundleFinished).await;
                        return;
                    }
                    let picked = tokio::task::spawn_blocking(|| {
                        crate::core::discovery::pick_executable_dialog(
                            "选择跨端加密同步包",
                            "agy-route 加密同步包 (*.agybundle)",
                            "*.agybundle",
                        )
                    })
                    .await
                    .ok()
                    .flatten();
                    let Some(path) = picked else {
                        let _ = tx.send(BackendEvent::SyncBundleFinished).await;
                        return;
                    };
                    let opts = crate::core::bundle::BundleImportOptions {
                        mode: Some(if replace {
                            crate::core::bundle::BundleImportMode::Replace
                        } else {
                            crate::core::bundle::BundleImportMode::Merge
                        }),
                        sync_local_hop,
                        sync_settings: true,
                    };
                    let st_task = st.clone();
                    let res = tokio::task::spawn_blocking(move || {
                        crate::core::bundle::import_bundle(&st_task, &path, &passphrase, &opts)
                    })
                    .await;
                    match res {
                        Ok(Ok(summary)) => {
                            emit_state(&st, &br, &ar, &tx).await;
                            let prof_note = if summary.browser_profiles_restored > 0 {
                                format!("、恢复 {} 个浏览器态", summary.browser_profiles_restored)
                            } else {
                                String::new()
                            };
                            let _ = tx
                                .send(BackendEvent::ToastOk(format!(
                                    "同步包导入完成（来源 {}，模式 {}）：新增/更新代理 {}/{}、账号 {}/{}{}",
                                    summary.source_os,
                                    summary.mode,
                                    summary.proxies_added,
                                    summary.proxies_updated,
                                    summary.accounts_added,
                                    summary.accounts_updated,
                                    prof_note
                                )))
                                .await;
                        }
                        Ok(Err(e)) => {
                            let _ = tx
                                .send(BackendEvent::ToastErr(format!("导入同步包失败: {e}")))
                                .await;
                        }
                        Err(e) => {
                            let _ = tx
                                .send(BackendEvent::ToastErr(format!("导入任务异常: {e}")))
                                .await;
                        }
                    }
                    let _ = tx.send(BackendEvent::SyncBundleFinished).await;
                });
            }
            BackendCmd::CaptureSystemKeyring => {
                match capture_current_keyring_account()
                    .and_then(|item| commit_imported_accounts(&store, vec![item]))
                {
                    Ok((added, updated)) => {
                        let _ = sync_ide_route_to_active_account(&store, &bridge).await;
                        let egress_on = store
                            .load_settings()
                            .map(|s| s.proxy_egress_enabled)
                            .unwrap_or(true);
                        let hint = if egress_on {
                            "请为其绑定出口"
                        } else {
                            "当前代理出口已关闭，将直接走前置代理"
                        };
                        let _ = evt_tx
                            .send(BackendEvent::ToastOk(format!(
                                "已捕获当前系统凭据（新增 {added}，更新 {updated}），{hint}"
                            )))
                            .await;
                    }
                    Err(e) => {
                        let _ = evt_tx.send(BackendEvent::ToastErr(e.to_string())).await;
                    }
                }
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::ImportSingleToken {
                email,
                refresh_token,
                proxy_id,
            } => {
                match import_single_refresh_token(&store, &email, &refresh_token, proxy_id.as_deref())
                {
                    Ok(rec) => {
                        let _ = evt_tx
                            .send(BackendEvent::ToastOk(format!("已录入账号 {}", rec.email)))
                            .await;
                    }
                    Err(e) => {
                        let _ = evt_tx.send(BackendEvent::ToastErr(e.to_string())).await;
                    }
                }
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::RestoreBaseline => {
                match restore_baseline(&store) {
                    Ok(items) => {
                        let _ = sync_ide_route_to_active_account(&store, &bridge).await;
                        let msg = if items.is_empty() {
                            "未找到可恢复的基线备份".to_string()
                        } else {
                            format!("已回滚基线状态：{}", items.join("、"))
                        };
                        let _ = evt_tx.send(BackendEvent::ToastOk(msg)).await;
                    }
                    Err(e) => {
                        let _ = evt_tx.send(BackendEvent::ToastErr(e.to_string())).await;
                    }
                }
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::StartGeminiBridgeTunnel => {
                let st = store.clone();
                let br = bridge.clone();
                let art = auto_rt.clone();
                let tx = evt_tx.clone();
                tokio::spawn(async move {
                    let settings = st.load_settings().unwrap_or_default();
                    let tunnel_proxy = resolve_preferred_tunnel_http_proxy(&st, &settings).await;
                    match art
                        .gemini_bridge
                        .start(st.data_dir(), &settings, tunnel_proxy.as_deref())
                        .await
                    {
                        Ok(msg) => {
                            let _ = tx.send(BackendEvent::ToastOk(msg)).await;
                        }
                        Err(e) => {
                            let _ = tx.send(BackendEvent::ToastErr(e.to_string())).await;
                        }
                    }
                    emit_state(&st, &br, &art, &tx).await;
                });
            }
            BackendCmd::StopGeminiBridgeTunnel => {
                auto_rt.gemini_bridge.stop().await;
                let _ = evt_tx
                    .send(BackendEvent::ToastOk("已停止受管 Gemini Bridge 服务".into()))
                    .await;
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::ProbeGeminiBridgeEndpoint => {
                let st = store.clone();
                let art = auto_rt.clone();
                let tx = evt_tx.clone();
                tokio::spawn(async move {
                    let settings = st.load_settings().unwrap_or_default();
                    let snap = art.gemini_bridge.snapshot(st.data_dir()).await;
                    let proxy_opt = resolve_preferred_tunnel_http_proxy(&st, &settings).await;
                    let report = probe_bridge_endpoint(
                        &settings,
                        snap.public_origin.as_deref(),
                        proxy_opt.as_deref(),
                    )
                    .await;
                    let ok = report.local_port_ok && report.public_ok;
                    let summary = report.summary.clone();
                    let _ = tx.send(BackendEvent::GeminiBridgeProbeDone(report)).await;
                    if ok {
                        let _ = tx.send(BackendEvent::ToastOk(format!("Web 桥接检测通过：{summary}"))).await;
                    } else {
                        let _ = tx.send(BackendEvent::ToastErr(format!("Web 桥接检测异常：{summary}"))).await;
                    }
                });
            }
            BackendCmd::InstallOrRepairGeminiBridge => {
                let st = store.clone();
                let br = bridge.clone();
                let art = auto_rt.clone();
                let tx = evt_tx.clone();
                tokio::spawn(async move {
                    let settings = st.load_settings().unwrap_or_default();
                    let need_cf = settings.gemini_bridge_tunnel_mode.requires_cloudflared();
                    let _ = tx
                        .send(BackendEvent::ToastOk(if need_cf {
                            "正在后台检查并安装/修复 Gemini Bridge 与 cloudflared 组件…".into()
                        } else {
                            "正在后台检查并安装/修复 Gemini Bridge 组件（自定义反代模式跳过 cloudflared）…".into()
                        }))
                        .await;
                    let proxy_opt = resolve_preferred_tunnel_http_proxy(&st, &settings).await;
                    match install_or_repair_components(
                        st.data_dir(),
                        proxy_opt.as_deref(),
                        need_cf,
                        &settings.github_download_mirror,
                    )
                    .await
                    {
                        Ok(msg) => {
                            let _ = tx.send(BackendEvent::ToastOk(msg)).await;
                        }
                        Err(e) => {
                            let _ = tx.send(BackendEvent::ToastErr(e.to_string())).await;
                        }
                    }
                    emit_state(&st, &br, &art, &tx).await;
                });
            }
            BackendCmd::ApproveGeminiBridgeCode(code) => {
                let st = store.clone();
                let br = bridge.clone();
                let art = auto_rt.clone();
                let tx = evt_tx.clone();
                tokio::spawn(async move {
                    match approve_pairing_code(st.data_dir(), &code).await {
                        Ok(msg) => {
                            let _ = tx.send(BackendEvent::ToastOk(msg)).await;
                        }
                        Err(e) => {
                            let _ = tx.send(BackendEvent::ToastErr(e.to_string())).await;
                        }
                    }
                    emit_state(&st, &br, &art, &tx).await;
                });
            }
            BackendCmd::AddGeminiBridgeWorkspace { path, make_default } => {
                let st = store.clone();
                let br = bridge.clone();
                let art = auto_rt.clone();
                let tx = evt_tx.clone();
                tokio::spawn(async move {
                    let target_dir = match path.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
                        Some(raw) => Some(PathBuf::from(raw)),
                        None => tokio::task::spawn_blocking(|| {
                            pick_folder_dialog("选择允许 Gemini Bridge 受控访问的本地项目文件夹")
                        })
                        .await
                        .ok()
                        .flatten(),
                    };
                    let Some(folder) = target_dir else {
                        return;
                    };
                    match add_bridge_workspace(st.data_dir(), &folder, None, make_default).await {
                        Ok(msg) => {
                            let _ = tx.send(BackendEvent::ToastOk(msg)).await;
                        }
                        Err(e) => {
                            let _ = tx.send(BackendEvent::ToastErr(e.to_string())).await;
                        }
                    }
                    emit_state(&st, &br, &art, &tx).await;
                });
            }
            BackendCmd::RemoveGeminiBridgeWorkspace(project_id) => {
                let st = store.clone();
                let br = bridge.clone();
                let art = auto_rt.clone();
                let tx = evt_tx.clone();
                tokio::spawn(async move {
                    match remove_bridge_workspace(st.data_dir(), &project_id).await {
                        Ok(msg) => {
                            let _ = tx.send(BackendEvent::ToastOk(msg)).await;
                        }
                        Err(e) => {
                            let _ = tx.send(BackendEvent::ToastErr(e.to_string())).await;
                        }
                    }
                    emit_state(&st, &br, &art, &tx).await;
                });
            }
            BackendCmd::OpenAccountGeminiBridgeWeb(account_id) => {
                let st = store.clone();
                let br = bridge.clone();
                let art = auto_rt.clone();
                let tx = evt_tx.clone();
                tokio::spawn(async move {
                    match open_account_gemini_bridge_web_inner(&st, &br, &account_id).await {
                        Ok(msg) => {
                            let _ = tx.send(BackendEvent::ToastOk(msg)).await;
                        }
                        Err(e) => {
                            let _ = tx.send(BackendEvent::ToastErr(e.to_string())).await;
                        }
                    }
                    emit_state(&st, &br, &art, &tx).await;
                });
            }
            BackendCmd::DownloadMihomoKernel => {
                if mihomo_downloading.swap(true, Ordering::SeqCst) {
                    let _ = evt_tx
                        .send(BackendEvent::ToastOk("内核已在后台下载中…".into()))
                        .await;
                    continue;
                }
                let st = store.clone();
                let br = bridge.clone();
                let art = auto_rt.clone();
                let tx = evt_tx.clone();
                let flag = mihomo_downloading.clone();
                tokio::spawn(async move {
                    art.mihomo.set_downloading(true).await;
                    art.mihomo.set_last_error(None).await;
                    let _ = tx
                        .send(BackendEvent::ToastOk(
                            "正在后台下载官方 Mihomo 稳定版内核…".into(),
                        ))
                        .await;
                    emit_state(&st, &br, &art, &tx).await;

                    let settings = st.load_settings().unwrap_or_default();
                    let primary = ProxyTarget::from_hop_setting(&settings.default_local_hop);
                    let dl_res = match download_mihomo_kernel(
                        st.data_dir(),
                        &primary,
                        &settings.github_download_mirror,
                    )
                    .await
                    {
                        Ok(p) => Ok(p),
                        Err(first_err) if !matches!(primary, ProxyTarget::Direct) => {
                            download_mihomo_kernel(
                                st.data_dir(),
                                &ProxyTarget::Direct,
                                &settings.github_download_mirror,
                            )
                            .await
                            .map_err(|direct_err| {
                                anyhow!(
                                    "下载 Mihomo 内核失败（前置: {first_err}；直连回退: {direct_err}）"
                                )
                            })
                        }
                        Err(e) => Err(e),
                    };

                    art.mihomo.set_downloading(false).await;
                    art.mihomo.clear_version_cache().await;
                    flag.store(false, Ordering::SeqCst);

                    match dl_res {
                        Ok(exe_path) => {
                            if settings.proxy_egress_enabled || settings.is_using_mihomo_hop() {
                                let _ = art.mihomo.sync_with_store(&st, &settings, false).await;
                                if settings.proxy_egress_enabled {
                                    if let Ok(proxies) = st.list_proxies() {
                                        let _ = br.sync_nodes(&proxies).await;
                                        br.refresh_ide_route_from_nodes(&proxies).await;
                                    }
                                }
                            }
                            let _ = tx
                                .send(BackendEvent::ToastOk(format!(
                                    "Mihomo 内核已就绪: {}",
                                    exe_path.display()
                                )))
                                .await;
                        }
                        Err(e) => {
                            art.mihomo.set_last_error(Some(e.to_string())).await;
                            let _ = tx.send(BackendEvent::ToastErr(e.to_string())).await;
                        }
                    }
                    emit_state(&st, &br, &art, &tx).await;
                });
            }
            BackendCmd::DownloadSingboxKernel => {
                if mihomo_downloading.swap(true, Ordering::SeqCst) {
                    let _ = evt_tx
                        .send(BackendEvent::ToastOk("内核已在后台下载中…".into()))
                        .await;
                    continue;
                }
                let st = store.clone();
                let br = bridge.clone();
                let art = auto_rt.clone();
                let tx = evt_tx.clone();
                let flag = mihomo_downloading.clone();
                tokio::spawn(async move {
                    art.mihomo.set_downloading(true).await;
                    art.mihomo.set_last_error(None).await;
                    let _ = tx
                        .send(BackendEvent::ToastOk(
                            "正在后台下载官方 sing-box 稳定版内核…".into(),
                        ))
                        .await;
                    emit_state(&st, &br, &art, &tx).await;

                    let settings = st.load_settings().unwrap_or_default();
                    let primary = ProxyTarget::from_hop_setting(&settings.default_local_hop);
                    let dl_res = match crate::core::singbox::download_singbox_kernel(
                        st.data_dir(),
                        &primary,
                        &settings.github_download_mirror,
                    )
                    .await
                    {
                        Ok(p) => Ok(p),
                        Err(first_err) if !matches!(primary, ProxyTarget::Direct) => {
                            crate::core::singbox::download_singbox_kernel(
                                st.data_dir(),
                                &ProxyTarget::Direct,
                                &settings.github_download_mirror,
                            )
                            .await
                            .map_err(|direct_err| {
                                anyhow!(
                                    "下载 sing-box 内核失败（前置: {first_err}；直连回退: {direct_err}）"
                                )
                            })
                        }
                        Err(e) => Err(e),
                    };

                    art.mihomo.set_downloading(false).await;
                    art.mihomo.clear_version_cache().await;
                    flag.store(false, Ordering::SeqCst);

                    match dl_res {
                        Ok(exe_path) => {
                            if settings.is_singbox_engine()
                                && (settings.proxy_egress_enabled || settings.is_using_mihomo_hop())
                            {
                                let _ = art.mihomo.sync_with_store(&st, &settings, false).await;
                                if settings.proxy_egress_enabled {
                                    if let Ok(proxies) = st.list_proxies() {
                                        let _ = br.sync_nodes(&proxies).await;
                                        br.refresh_ide_route_from_nodes(&proxies).await;
                                    }
                                }
                            }
                            let _ = tx
                                .send(BackendEvent::ToastOk(format!(
                                    "sing-box 内核已就绪: {}",
                                    exe_path.display()
                                )))
                                .await;
                        }
                        Err(e) => {
                            art.mihomo.set_last_error(Some(e.to_string())).await;
                            let _ = tx.send(BackendEvent::ToastErr(e.to_string())).await;
                        }
                    }
                    emit_state(&st, &br, &art, &tx).await;
                });
            }
            BackendCmd::PickSingboxExecutable => {
                let st = store.clone();
                let br = bridge.clone();
                let art = auto_rt.clone();
                let tx = evt_tx.clone();
                tokio::spawn(async move {
                    let picked = tokio::task::spawn_blocking(|| {
                        pick_executable_dialog("选择 sing-box 内核可执行文件", "sing-box 可执行文件", "*.exe")
                    })
                    .await
                    .ok()
                    .flatten();
                    let Some(path_buf) = picked else {
                        return;
                    };
                    let path = path_buf.display().to_string();
                    let mut settings = st.load_settings().unwrap_or_default();
                    settings.singbox_executable = path.clone();
                    if let Err(e) = st.save_settings(&settings) {
                        let _ = tx.send(BackendEvent::ToastErr(e.to_string())).await;
                        return;
                    }
                    art.mihomo.clear_version_cache().await;
                    if settings.is_singbox_engine()
                        && (settings.proxy_egress_enabled || settings.is_using_mihomo_hop())
                    {
                        let _ = art.mihomo.sync_with_store(&st, &settings, false).await;
                    }
                    let _ = tx
                        .send(BackendEvent::ToastOk(format!("已指定 sing-box 内核路径: {path}")))
                        .await;
                    emit_state(&st, &br, &art, &tx).await;
                });
            }
            BackendCmd::SetProxyKernelEngine(engine) => {
                let st = store.clone();
                let br = bridge.clone();
                let art = auto_rt.clone();
                let tx = evt_tx.clone();
                tokio::spawn(async move {
                    let norm = if engine.trim().eq_ignore_ascii_case("singbox") {
                        "singbox"
                    } else {
                        "mihomo"
                    };
                    let mut settings = st.load_settings().unwrap_or_default();
                    let prev_engine = settings.proxy_kernel_engine.clone();
                    settings.proxy_kernel_engine = norm.to_string();
                    if let Err(e) = st.save_settings(&settings) {
                        let _ = tx.send(BackendEvent::ToastErr(e.to_string())).await;
                        return;
                    }

                    let need_run = settings.is_using_mihomo_hop()
                        || (settings.proxy_egress_enabled
                            && st
                                .list_proxies()
                                .unwrap_or_default()
                                .iter()
                                .any(|p| p.enabled && p.is_mihomo()));
                    if need_run {
                        match art.mihomo.sync_with_store(&st, &settings, false).await {
                            Ok(()) => {
                                if settings.proxy_egress_enabled {
                                    if let Ok(proxies) = st.list_proxies() {
                                        let _ = br.sync_nodes(&proxies).await;
                                        br.refresh_ide_route_from_nodes(&proxies).await;
                                    }
                                    let _ = sync_ide_route_to_active_account(&st, &br).await;
                                }
                                let _ = tx
                                    .send(BackendEvent::ToastOk(format!(
                                        "已无缝切换至 {} 内核并保持既有节点与路由在线",
                                        settings.active_kernel_display_name()
                                    )))
                                    .await;
                            }
                            Err(e) => {
                                settings.proxy_kernel_engine = prev_engine;
                                let _ = st.save_settings(&settings);
                                let _ = art.mihomo.sync_with_store(&st, &settings, false).await;
                                let _ = tx
                                    .send(BackendEvent::ToastErr(format!(
                                        "切换内核失败（已自动回退原内核）: {e}"
                                    )))
                                    .await;
                            }
                        }
                    } else {
                        art.mihomo.stop().await;
                        let _ = tx
                            .send(BackendEvent::ToastOk(format!(
                                "已切换默认内嵌内核为 {}",
                                settings.active_kernel_display_name()
                            )))
                            .await;
                    }
                    emit_state(&st, &br, &art, &tx).await;
                });
            }
            BackendCmd::UpdateMihomoSubscriptionMeta {
                sub_id,
                name,
                new_url,
            } => {
                let st = store.clone();
                let br = bridge.clone();
                let art = auto_rt.clone();
                let tx = evt_tx.clone();
                tokio::spawn(async move {
                    let Ok(Some(mut sub)) = st.get_mihomo_subscription(&sub_id) else {
                        let _ = tx.send(BackendEvent::ToastErr("未找到指定订阅".into())).await;
                        return;
                    };
                    let clean_name = name.trim().to_string();
                    if clean_name.is_empty() {
                        let _ = tx.send(BackendEvent::ToastErr("订阅名称不能为空".into())).await;
                        return;
                    }
                    let old_name = sub.name.clone();
                    sub.name = clean_name.clone();

                    let next_url_opt = new_url
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty());

                    let settings = st.load_settings().unwrap_or_default();
                    if let Some(next_url) = next_url_opt {
                        let _ = tx
                            .send(BackendEvent::ToastOk("正在使用新订阅链接拉取节点…".into()))
                            .await;
                        match fetch_subscription_remote(&next_url, &settings.default_local_hop)
                            .await
                        {
                            Ok((nodes, uinfo, _)) => {
                                let count = nodes.len();
                                sub.url = next_url;
                                sub.raw_proxies_json = serde_json::to_string(&nodes)
                                    .unwrap_or_else(|_| "[]".into());
                                sub.node_count = count;
                                sub.upload_bytes = uinfo.upload_bytes.or(sub.upload_bytes);
                                sub.download_bytes = uinfo.download_bytes.or(sub.download_bytes);
                                sub.total_bytes = uinfo.total_bytes.or(sub.total_bytes);
                                sub.expire_unix = uinfo.expire_unix.or(sub.expire_unix);
                                sub.updated_at = chrono::Utc::now().timestamp();
                                sub.last_error = None;
                                if let Err(e) = st.upsert_mihomo_subscription(&sub) {
                                    let _ = tx.send(BackendEvent::ToastErr(e.to_string())).await;
                                    return;
                                }
                                if settings.proxy_egress_enabled || settings.is_using_mihomo_hop() {
                                    let _ = art.mihomo.sync_with_store(&st, &settings, false).await;
                                    if settings.proxy_egress_enabled {
                                        if let Ok(proxies) = st.list_proxies() {
                                            let _ = br.sync_nodes(&proxies).await;
                                            br.refresh_ide_route_from_nodes(&proxies).await;
                                        }
                                    }
                                }
                                let _ = tx
                                    .send(BackendEvent::ToastOk(format!(
                                        "订阅「{clean_name}」已更换链接并更新（共 {count} 个节点，保留既有绑定）"
                                    )))
                                    .await;
                            }
                            Err(e) => {
                                let _ = tx
                                    .send(BackendEvent::ToastErr(format!(
                                        "新订阅链接拉取失败（未覆盖原链接）: {e}"
                                    )))
                                    .await;
                            }
                        }
                    } else {
                        if let Err(e) = st.upsert_mihomo_subscription(&sub) {
                            let _ = tx.send(BackendEvent::ToastErr(e.to_string())).await;
                            return;
                        }
                        if old_name != clean_name {
                            if let Ok(proxies) = st.list_proxies() {
                                for mut p in proxies {
                                    if p.mihomo_ref().is_some_and(|(sid, _)| sid == sub.id) {
                                        p.notes = format!("来自内嵌订阅「{clean_name}」");
                                        let _ = st.upsert_proxy(&p);
                                    }
                                }
                            }
                        }
                        let _ = tx
                            .send(BackendEvent::ToastOk(format!("已将订阅重命名为「{clean_name}」")))
                            .await;
                    }
                    emit_state(&st, &br, &art, &tx).await;
                });
            }
            BackendCmd::SyncMihomoKernel { force_run } => {
                let st = store.clone();
                let br = bridge.clone();
                let art = auto_rt.clone();
                let tx = evt_tx.clone();
                tokio::spawn(async move {
                    let settings = st.load_settings().unwrap_or_default();
                    match art.mihomo.sync_with_store(&st, &settings, force_run).await {
                        Ok(()) => {
                            if settings.proxy_egress_enabled {
                                if let Ok(proxies) = st.list_proxies() {
                                    let _ = br.sync_nodes(&proxies).await;
                                    br.refresh_ide_route_from_nodes(&proxies).await;
                                }
                                let _ = sync_ide_route_to_active_account(&st, &br).await;
                            }
                            let kernel_name = settings.active_kernel_display_name();
                            let _ = tx
                                .send(BackendEvent::ToastOk(format!(
                                    "内嵌 {kernel_name} 内核已同步"
                                )))
                                .await;
                        }
                        Err(e) => {
                            let _ = tx.send(BackendEvent::ToastErr(e.to_string())).await;
                        }
                    }
                    emit_state(&st, &br, &art, &tx).await;
                });
            }
            BackendCmd::StopMihomoKernel => {
                let kernel_name = store
                    .load_settings()
                    .unwrap_or_default()
                    .active_kernel_display_name();
                auto_rt.mihomo.stop().await;
                let _ = evt_tx
                    .send(BackendEvent::ToastOk(format!(
                        "已停止内嵌 {kernel_name} 内核进程"
                    )))
                    .await;
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::AddMihomoSubscription {
                name,
                url,
                raw_content,
            } => {
                let st = store.clone();
                let br = bridge.clone();
                let art = auto_rt.clone();
                let tx = evt_tx.clone();
                tokio::spawn(async move {
                    let settings = st.load_settings().unwrap_or_default();
                    let url_trim = url.trim().to_string();
                    let raw_trim = raw_content.trim().to_string();
                    let name_trim = name.trim().to_string();

                    let parsed = if !url_trim.is_empty() {
                        let _ = tx
                            .send(BackendEvent::ToastOk("正在拉取并解析订阅…".into()))
                            .await;
                        fetch_subscription_remote(&url_trim, &settings.default_local_hop)
                            .await
                            .map(|(nodes, uinfo, suggested)| {
                                let final_name = if !name_trim.is_empty() {
                                    name_trim
                                } else if let Some(s) = suggested {
                                    s
                                } else {
                                    url::Url::parse(&url_trim)
                                        .ok()
                                        .and_then(|u| u.host_str().map(str::to_string))
                                        .unwrap_or_else(|| "远程订阅".into())
                                };
                                (final_name, nodes, uinfo)
                            })
                    } else if !raw_trim.is_empty() {
                        parse_subscription_content(&raw_trim).map(|nodes| {
                            let final_name = if !name_trim.is_empty() {
                                name_trim
                            } else {
                                "本地导入订阅".into()
                            };
                            (final_name, nodes, Default::default())
                        })
                    } else {
                        Err(anyhow!("请输入远程订阅 URL 或粘贴 YAML / 代理分享链接"))
                    };

                    match parsed {
                        Ok((final_name, nodes, uinfo)) => {
                            let now = chrono::Utc::now().timestamp();
                            let count = nodes.len();
                            let sub = MihomoSubscription {
                                id: uuid::Uuid::new_v4().to_string(),
                                name: final_name.clone(),
                                url: url_trim,
                                raw_proxies_json: serde_json::to_string(&nodes)
                                    .unwrap_or_else(|_| "[]".into()),
                                node_count: count,
                                dialer_overrides: HashMap::new(),
                                upload_bytes: uinfo.upload_bytes,
                                download_bytes: uinfo.download_bytes,
                                total_bytes: uinfo.total_bytes,
                                expire_unix: uinfo.expire_unix,
                                updated_at: now,
                                last_error: None,
                            };
                            if let Err(e) = st.upsert_mihomo_subscription(&sub) {
                                let _ = tx.send(BackendEvent::ToastErr(e.to_string())).await;
                            } else {
                                let _ = tx
                                    .send(BackendEvent::ToastOk(format!(
                                        "已导入订阅「{final_name}」，共解析 {count} 个节点"
                                    )))
                                    .await;
                            }
                        }
                        Err(e) => {
                            let _ = tx.send(BackendEvent::ToastErr(e.to_string())).await;
                        }
                    }
                    emit_state(&st, &br, &art, &tx).await;
                });
            }
            BackendCmd::RefreshMihomoSubscription(sub_id) => {
                let st = store.clone();
                let br = bridge.clone();
                let art = auto_rt.clone();
                let tx = evt_tx.clone();
                tokio::spawn(async move {
                    let Ok(Some(mut sub)) = st.get_mihomo_subscription(&sub_id) else {
                        let _ = tx.send(BackendEvent::ToastErr("未找到指定订阅".into())).await;
                        return;
                    };
                    if sub.url.trim().is_empty() {
                        let _ = tx
                            .send(BackendEvent::ToastErr(
                                "该订阅为本地粘贴导入，无远程 URL 可更新".into(),
                            ))
                            .await;
                        return;
                    }
                    let settings = st.load_settings().unwrap_or_default();
                    match fetch_subscription_remote(&sub.url, &settings.default_local_hop).await {
                        Ok((nodes, uinfo, _)) => {
                            let count = nodes.len();
                            sub.raw_proxies_json = serde_json::to_string(&nodes)
                                .unwrap_or_else(|_| "[]".into());
                            sub.node_count = count;
                            sub.upload_bytes = uinfo.upload_bytes.or(sub.upload_bytes);
                            sub.download_bytes = uinfo.download_bytes.or(sub.download_bytes);
                            sub.total_bytes = uinfo.total_bytes.or(sub.total_bytes);
                            sub.expire_unix = uinfo.expire_unix.or(sub.expire_unix);
                            sub.updated_at = chrono::Utc::now().timestamp();
                            sub.last_error = None;
                            let _ = st.upsert_mihomo_subscription(&sub);
                            if settings.proxy_egress_enabled || settings.is_using_mihomo_hop() {
                                let _ = art.mihomo.sync_with_store(&st, &settings, false).await;
                                if settings.proxy_egress_enabled {
                                    if let Ok(proxies) = st.list_proxies() {
                                        let _ = br.sync_nodes(&proxies).await;
                                        br.refresh_ide_route_from_nodes(&proxies).await;
                                    }
                                }
                            }
                            let _ = tx
                                .send(BackendEvent::ToastOk(format!(
                                    "订阅「{}」已更新，共 {count} 个节点（已保留既有账号绑定）",
                                    sub.name
                                )))
                                .await;
                        }
                        Err(e) => {
                            sub.last_error = Some(e.to_string());
                            let _ = st.upsert_mihomo_subscription(&sub);
                            let _ = tx.send(BackendEvent::ToastErr(e.to_string())).await;
                        }
                    }
                    emit_state(&st, &br, &art, &tx).await;
                });
            }
            BackendCmd::DeleteMihomoSubscription(sub_id) => {
                match delete_subscription_and_cleanup(&store, &sub_id) {
                    Ok(removed_ids) => {
                        for pid in &removed_ids {
                            bridge.stop_node(pid).await;
                        }
                        let mut settings = store.load_settings().unwrap_or_default();
                        let mut cleared_hop = false;
                        if settings.mihomo_hop_sub_id == sub_id {
                            settings.mihomo_hop_sub_id.clear();
                            settings.mihomo_hop_node_name.clear();
                            if settings.is_using_mihomo_hop() {
                                settings.default_local_hop.clear();
                                settings.ide_split_fallback = "direct".into();
                                let _ = sync_manual_proxy_hops(
                                    &store,
                                    Some(&AppSettings::mihomo_hop_addr()),
                                    None,
                                );
                                cleared_hop = true;
                            }
                            let _ = store.save_settings(&settings);
                        }
                        bridge
                            .set_ide_split_policy(IdeSplitPolicy::from_settings(&settings))
                            .await;
                        let _ = auto_rt.mihomo.sync_with_store(&store, &settings, false).await;
                        if settings.proxy_egress_enabled {
                            if let Ok(proxies) = store.list_proxies() {
                                let _ = bridge.sync_nodes(&proxies).await;
                                bridge.refresh_ide_route_from_nodes(&proxies).await;
                            }
                        }
                        let _ = sync_ide_route_to_active_account(&store, &bridge).await;
                        let mut msg = if removed_ids.is_empty() {
                            "已删除订阅".to_string()
                        } else {
                            format!("已删除订阅，并同步移出 {} 个已启用出口", removed_ids.len())
                        };
                        if cleared_hop {
                            msg.push_str("（内置前置已安全回退为本机直连）");
                        }
                        let _ = evt_tx.send(BackendEvent::ToastOk(msg)).await;
                    }
                    Err(e) => {
                        let _ = evt_tx.send(BackendEvent::ToastErr(e.to_string())).await;
                    }
                }
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::EnableMihomoNodeAsProxy { sub_id, node_name } => {
                let st = store.clone();
                let br = bridge.clone();
                let art = auto_rt.clone();
                let tx = evt_tx.clone();
                tokio::spawn(async move {
                    match enable_subscription_node_as_proxy(&st, &sub_id, &node_name) {
                        Ok(node) => {
                            let settings = st.load_settings().unwrap_or_default();
                            if settings.proxy_egress_enabled {
                                match art.mihomo.sync_with_store(&st, &settings, false).await {
                                    Ok(()) => {
                                        if let Ok(proxies) = st.list_proxies() {
                                            let _ = br.sync_nodes(&proxies).await;
                                            br.refresh_ide_route_from_nodes(&proxies).await;
                                        }
                                        let _ = sync_ide_route_to_active_account(&st, &br).await;
                                        let _ = tx
                                            .send(BackendEvent::ToastOk(format!(
                                                "已启用账号出口「{}」(127.0.0.1:{})，现可在账号管理中绑定",
                                                node.name, node.local_port
                                            )))
                                            .await;
                                    }
                                    Err(e) => {
                                        let kernel_name = settings.active_kernel_display_name();
                                        let _ = tx
                                            .send(BackendEvent::ToastErr(format!(
                                                "节点已登记为出口 :{}，但拉起 {kernel_name} 内核失败: {e}",
                                                node.local_port
                                            )))
                                            .await;
                                    }
                                }
                            } else {
                                let _ = tx
                                    .send(BackendEvent::ToastOk(format!(
                                        "已登记账号出口「{}」(:{})，开启顶部「代理出口」总开关后生效",
                                        node.name, node.local_port
                                    )))
                                    .await;
                            }
                        }
                        Err(e) => {
                            let _ = tx.send(BackendEvent::ToastErr(e.to_string())).await;
                        }
                    }
                    emit_state(&st, &br, &art, &tx).await;
                });
            }
            BackendCmd::DisableMihomoNodeProxy { sub_id, node_name } => {
                match disable_subscription_node_proxy(&store, &sub_id, &node_name) {
                    Ok(Some(pid)) => {
                        bridge.stop_node(&pid).await;
                        let settings = store.load_settings().unwrap_or_default();
                        if settings.proxy_egress_enabled {
                            let _ = auto_rt.mihomo.sync_with_store(&store, &settings, false).await;
                            if let Ok(proxies) = store.list_proxies() {
                                let _ = bridge.sync_nodes(&proxies).await;
                                bridge.refresh_ide_route_from_nodes(&proxies).await;
                            }
                            let _ = sync_ide_route_to_active_account(&store, &bridge).await;
                        }
                        let _ = evt_tx
                            .send(BackendEvent::ToastOk(format!(
                                "已从账号出口移出节点「{node_name}」"
                            )))
                            .await;
                    }
                    Ok(None) => {
                        let _ = evt_tx
                            .send(BackendEvent::ToastOk("该节点当前未启用为出口".into()))
                            .await;
                    }
                    Err(e) => {
                        let _ = evt_tx.send(BackendEvent::ToastErr(e.to_string())).await;
                    }
                }
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::SetMihomoNodeDialer {
                sub_id,
                node_name,
                dialer,
            } => {
                let st = store.clone();
                let br = bridge.clone();
                let art = auto_rt.clone();
                let tx = evt_tx.clone();
                tokio::spawn(async move {
                    match set_node_dialer_override(&st, &sub_id, &node_name, dialer.clone()) {
                        Ok(()) => {
                            let settings = st.load_settings().unwrap_or_default();
                            if settings.proxy_egress_enabled {
                                let _ = art.mihomo.sync_with_store(&st, &settings, false).await;
                            }
                            let desc = match dialer.as_deref() {
                                None => "已恢复订阅默认前置设置".to_string(),
                                Some(crate::core::models::MIHOMO_DIALER_DIRECT_SENTINEL) => {
                                    "已强制设为直连（取消链式前置）".to_string()
                                }
                                Some(target) => format!("已设链式前置中转 -> {target}"),
                            };
                            let _ = tx
                                .send(BackendEvent::ToastOk(format!("节点「{node_name}」{desc}")))
                                .await;
                        }
                        Err(e) => {
                            let _ = tx.send(BackendEvent::ToastErr(e.to_string())).await;
                        }
                    }
                    emit_state(&st, &br, &art, &tx).await;
                });
            }
            BackendCmd::TestMihomoSubscriptionDelays(sub_id) => {
                let st = store.clone();
                let br = bridge.clone();
                let art = auto_rt.clone();
                let tx = evt_tx.clone();
                tokio::spawn(async move {
                    let settings = st.load_settings().unwrap_or_default();
                    let kernel_name = settings.active_kernel_display_name();
                    let _ = tx
                        .send(BackendEvent::ToastOk(format!(
                            "正在通过内嵌 {kernel_name} 批量测速（最多 12 并发）…"
                        )))
                        .await;
                    match art
                        .mihomo
                        .test_subscription_delays(&st, &settings, &sub_id)
                        .await
                    {
                        Ok((ok_cnt, total)) => {
                            let _ = tx
                                .send(BackendEvent::ToastOk(format!(
                                    "测速完成：{ok_cnt}/{total} 个节点连通"
                                )))
                                .await;
                        }
                        Err(e) => {
                            let _ = tx.send(BackendEvent::ToastErr(e.to_string())).await;
                        }
                    }
                    let _ = tx.send(BackendEvent::MihomoDelayTestFinished).await;
                    emit_state(&st, &br, &art, &tx).await;
                });
            }
            BackendCmd::TestMihomoNodesDelays(targets) => {
                let st = store.clone();
                let br = bridge.clone();
                let art = auto_rt.clone();
                let tx = evt_tx.clone();
                tokio::spawn(async move {
                    let count_hint = if targets.is_empty() {
                        "全部订阅节点".to_string()
                    } else if targets.len() == 1 {
                        format!("节点「{}」", targets[0].1)
                    } else {
                        format!("当前 {} 个节点", targets.len())
                    };
                    let _ = tx
                        .send(BackendEvent::ToastOk(format!(
                            "正在测速 {count_hint}…"
                        )))
                        .await;
                    let settings = st.load_settings().unwrap_or_default();
                    match art.mihomo.test_nodes_delays(&st, &settings, targets).await {
                        Ok((ok_cnt, total)) => {
                            let _ = tx
                                .send(BackendEvent::ToastOk(format!(
                                    "测速完成：{ok_cnt}/{total} 个节点连通（已按延迟排序）"
                                )))
                                .await;
                        }
                        Err(e) => {
                            let _ = tx.send(BackendEvent::ToastErr(e.to_string())).await;
                        }
                    }
                    let _ = tx.send(BackendEvent::MihomoDelayTestFinished).await;
                    emit_state(&st, &br, &art, &tx).await;
                });
            }
            BackendCmd::SetMihomoHopNode { sub_id, node_name } => {
                let st = store.clone();
                let br = bridge.clone();
                let art = auto_rt.clone();
                let tx = evt_tx.clone();
                tokio::spawn(async move {
                    let res: Result<String> = async {
                        let Some(sub) = st.get_mihomo_subscription(&sub_id)? else {
                            anyhow::bail!("未找到指定订阅");
                        };
                        let raw_list: Vec<serde_json::Value> =
                            serde_json::from_str(&sub.raw_proxies_json).unwrap_or_default();
                        let exists = raw_list.iter().any(|v| {
                            v.get("name").and_then(serde_json::Value::as_str) == Some(&node_name)
                        });
                        if !exists {
                            anyhow::bail!("订阅「{}」中不存在节点「{node_name}」", sub.name);
                        }

                        let hop_addr = AppSettings::mihomo_hop_addr();
                        let mut settings = st.load_settings()?;
                        settings.mihomo_hop_sub_id = sub_id;
                        settings.mihomo_hop_node_name = node_name.clone();
                        settings.default_local_hop = hop_addr.clone();
                        settings.ide_split_fallback = "auto".into();
                        st.save_settings(&settings)?;

                        // 自动把原本挂在外部跳板（如 127.0.0.1:7890）上的手动节点统一切到内置前置 :11899，彻底消除残留 7890
                        let migrated = sync_manual_proxy_hops(&st, None, Some(&hop_addr))?;

                        art.mihomo.clear_hop_failover().await;
                        art.mihomo.sync_with_store(&st, &settings, false).await?;
                        br.set_ide_split_policy(IdeSplitPolicy::from_settings(&settings))
                            .await;
                        if settings.proxy_egress_enabled {
                            if let Ok(proxies) = st.list_proxies() {
                                let _ = br.sync_nodes(&proxies).await;
                                br.refresh_ide_route_from_nodes(&proxies).await;
                            }
                        }
                        let _ = sync_ide_route_to_active_account(&st, &br).await;

                        let mig_note = if migrated > 0 {
                            format!("，并已将 {migrated} 个手动节点从旧跳板自动迁至内置前置")
                        } else {
                            String::new()
                        };
                        Ok(format!(
                            "已将「{node_name}」设为内置前置 ({hop_addr}){mig_note}；现在可关闭本机 Clash"
                        ))
                    }
                    .await;

                    match res {
                        Ok(msg) => {
                            let _ = tx.send(BackendEvent::ToastOk(msg)).await;
                        }
                        Err(e) => {
                            let _ = tx.send(BackendEvent::ToastErr(e.to_string())).await;
                        }
                    }
                    emit_state(&st, &br, &art, &tx).await;
                });
            }
            BackendCmd::ClearMihomoHopNode => {
                let mut settings = store.load_settings().unwrap_or_default();
                let was_using = settings.is_using_mihomo_hop();
                settings.mihomo_hop_sub_id.clear();
                settings.mihomo_hop_node_name.clear();
                let mut cleared_nodes = 0usize;
                if was_using {
                    settings.default_local_hop.clear();
                    settings.ide_split_fallback = "direct".into();
                    cleared_nodes = sync_manual_proxy_hops(
                        &store,
                        Some(&AppSettings::mihomo_hop_addr()),
                        None,
                    )
                    .unwrap_or(0);
                }
                let _ = store.save_settings(&settings);
                bridge
                    .set_ide_split_policy(IdeSplitPolicy::from_settings(&settings))
                    .await;
                auto_rt.mihomo.clear_hop_failover().await;
                let _ = auto_rt.mihomo.sync_with_store(&store, &settings, false).await;
                if settings.proxy_egress_enabled {
                    if let Ok(proxies) = store.list_proxies() {
                        let _ = bridge.sync_nodes(&proxies).await;
                        bridge.refresh_ide_route_from_nodes(&proxies).await;
                    }
                }
                let _ = sync_ide_route_to_active_account(&store, &bridge).await;
                let note = if was_using {
                    if cleared_nodes > 0 {
                        format!(
                            "已停用内置前置，分流与 {cleared_nodes} 个手动节点已自动切回本机直连"
                        )
                    } else {
                        "已停用内置前置并切回本机直连".into()
                    }
                } else {
                    "已清除内置前置节点绑定".into()
                };
                let _ = evt_tx.send(BackendEvent::ToastOk(note)).await;
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::SwitchLocalHopMode {
                addr,
                sync_manual_nodes,
            } => {
                let st = store.clone();
                let br = bridge.clone();
                let art = auto_rt.clone();
                let tx = evt_tx.clone();
                tokio::spawn(async move {
                    let res: Result<String> = async {
                        let norm = crate::bridge::normalize_local_hop_input(&addr);
                        let mihomo_addr = AppSettings::mihomo_hop_addr();
                        let mut settings = st.load_settings()?;

                        if norm.is_empty() {
                            // 1. 切为本机直连：联动将分流默认切为本机直连，并清空手动节点残留跳板
                            settings.default_local_hop.clear();
                            settings.ide_split_fallback = "direct".into();
                            st.save_settings(&settings)?;
                            let cleared = if sync_manual_nodes {
                                sync_manual_proxy_hops(&st, None, None)?
                            } else {
                                0
                            };
                            let _ = art.mihomo.sync_with_store(&st, &settings, false).await;
                            br.set_ide_split_policy(IdeSplitPolicy::from_settings(&settings))
                                .await;
                            if settings.proxy_egress_enabled {
                                if let Ok(proxies) = st.list_proxies() {
                                    let _ = br.sync_nodes(&proxies).await;
                                    br.refresh_ide_route_from_nodes(&proxies).await;
                                }
                            }
                            let _ = sync_ide_route_to_active_account(&st, &br).await;
                            let extra = if cleared > 0 {
                                format!("，已自动清理 {cleared} 个手动节点的旧前置跳板")
                            } else {
                                String::new()
                            };
                            Ok(format!(
                                "已切为「本机直连」（分流兜底已联动切为本机直连{extra}）"
                            ))
                        } else if norm.eq_ignore_ascii_case(&mihomo_addr) {
                            // 2. 切为内置 Mihomo 前置 (:11899)
                            if !settings.has_mihomo_hop() {
                                anyhow::bail!(
                                    "尚未选定内置前置节点，请先在「网络 → 订阅内核」中对任意节点点击「设为前置」"
                                );
                            }
                            settings.default_local_hop = mihomo_addr.clone();
                            settings.ide_split_fallback = "auto".into();
                            st.save_settings(&settings)?;
                            let migrated = if sync_manual_nodes {
                                sync_manual_proxy_hops(&st, None, Some(&mihomo_addr))?
                            } else {
                                0
                            };
                            art.mihomo.sync_with_store(&st, &settings, false).await?;
                            br.set_ide_split_policy(IdeSplitPolicy::from_settings(&settings))
                                .await;
                            if settings.proxy_egress_enabled {
                                if let Ok(proxies) = st.list_proxies() {
                                    let _ = br.sync_nodes(&proxies).await;
                                    br.refresh_ide_route_from_nodes(&proxies).await;
                                }
                            }
                            let _ = sync_ide_route_to_active_account(&st, &br).await;
                            let extra = if migrated > 0 {
                                format!("，{migrated} 个手动节点已同步切至内置前置")
                            } else {
                                String::new()
                            };
                            let hop_label = settings.builtin_hop_short_name();
                            Ok(format!(
                                "已切为「{hop_label}前置」({mihomo_addr} · {}){extra}",
                                settings.mihomo_hop_node_name
                            ))
                        } else {
                            // 3. 切为外部本机代理（如本机 Clash :7890）
                            settings.default_local_hop = norm.clone();
                            settings.ide_split_fallback = "auto".into();
                            st.save_settings(&settings)?;
                            let migrated = if sync_manual_nodes {
                                // 将原本挂在已停用内置前置 :11899 或其它旧跳板上的手动节点同步切到新的外部代理
                                sync_manual_proxy_hops(&st, None, Some(&norm))?
                            } else {
                                0
                            };
                            let _ = art.mihomo.sync_with_store(&st, &settings, false).await;
                            br.set_ide_split_policy(IdeSplitPolicy::from_settings(&settings))
                                .await;
                            if settings.proxy_egress_enabled {
                                if let Ok(proxies) = st.list_proxies() {
                                    let _ = br.sync_nodes(&proxies).await;
                                    br.refresh_ide_route_from_nodes(&proxies).await;
                                }
                            }
                            let _ = sync_ide_route_to_active_account(&st, &br).await;
                            let extra = if migrated > 0 {
                                format!("，{migrated} 个手动节点跳板已同步切至 {norm}")
                            } else {
                                String::new()
                            };
                            Ok(format!(
                                "前置跳板已切至外部代理 {norm}（分流兜底走前置{extra}）"
                            ))
                        }
                    }
                    .await;

                    match res {
                        Ok(msg) => {
                            let _ = tx.send(BackendEvent::ToastOk(msg)).await;
                        }
                        Err(e) => {
                            let _ = tx.send(BackendEvent::ToastErr(e.to_string())).await;
                        }
                    }
                    emit_state(&st, &br, &art, &tx).await;
                });
            }
            BackendCmd::ApplyNetworkPreset {
                preset,
                external_addr,
            } => {
                let st = store.clone();
                let br = bridge.clone();
                let art = auto_rt.clone();
                let tx = evt_tx.clone();
                let pt = pt_host.clone();
                tokio::spawn(async move {
                    let res: Result<String> = async {
                        let mut settings = st.load_settings()?;
                        let mihomo_addr = AppSettings::mihomo_hop_addr();

                        let msg = match preset {
                            NetworkPresetKind::MihomoAllInOne => {
                                if !settings.has_mihomo_hop() {
                                    anyhow::bail!(
                                        "尚未选定内置前置节点，请先在「订阅内核」中对任意节点点击「设为全局前置」"
                                    );
                                }
                                settings.proxy_egress_enabled = true;
                                settings.default_local_hop = mihomo_addr.clone();
                                settings.ide_split_fallback = "auto".into();
                                st.save_settings(&settings)?;
                                let migrated =
                                    sync_manual_proxy_hops(&st, None, Some(&mihomo_addr))?;
                                let extra = if migrated > 0 {
                                    format!("，{migrated} 个手动节点已对齐内置前置")
                                } else {
                                    String::new()
                                };
                                let hop_label = settings.builtin_hop_short_name();
                                format!(
                                    "已切换「{hop_label}-家宽落地」模式（账号出口开 · 前置走内置 :{} {}{extra}）",
                                    crate::core::models::MIHOMO_HOP_PORT,
                                    settings.mihomo_hop_node_name
                                )
                            }
                            NetworkPresetKind::DirectEgress => {
                                settings.proxy_egress_enabled = true;
                                settings.default_local_hop.clear();
                                settings.ide_split_fallback = "direct".into();
                                st.save_settings(&settings)?;
                                let cleared = sync_manual_proxy_hops(&st, None, None)?;
                                let extra = if cleared > 0 {
                                    format!("，已清空 {cleared} 个手动节点的旧前置跳板")
                                } else {
                                    String::new()
                                };
                                format!(
                                    "已切换「直连-家宽落地」模式（账号出口开 · 前置与分流兜底均直连{extra}）"
                                )
                            }
                            NetworkPresetKind::ClashPlusEgress => {
                                let chosen = external_addr
                                    .as_deref()
                                    .map(crate::bridge::normalize_local_hop_input)
                                    .filter(|s| {
                                        !s.is_empty() && !s.eq_ignore_ascii_case(&mihomo_addr)
                                    })
                                    .unwrap_or_else(|| "127.0.0.1:7890".into());
                                settings.proxy_egress_enabled = true;
                                settings.default_local_hop = chosen.clone();
                                settings.ide_split_fallback = "auto".into();
                                st.save_settings(&settings)?;
                                let migrated = sync_manual_proxy_hops(&st, None, Some(&chosen))?;
                                let extra = if migrated > 0 {
                                    format!("，{migrated} 个手动节点已对齐至 {chosen}")
                                } else {
                                    String::new()
                                };
                                format!(
                                    "已切换「本机Clash-家宽落地」模式（前置 {chosen}{extra}）"
                                )
                            }
                            NetworkPresetKind::MihomoOnly => {
                                let hop_label = settings.builtin_hop_short_name();
                                if !settings.has_mihomo_hop() {
                                    anyhow::bail!(
                                        "尚未选定内置前置节点，请先选择 1 个订阅节点作为{hop_label}前置"
                                    );
                                }
                                settings.proxy_egress_enabled = false;
                                settings.default_local_hop = mihomo_addr.clone();
                                settings.ide_split_fallback = "auto".into();
                                st.save_settings(&settings)?;
                                format!(
                                    "已切换「仅走{hop_label}」模式（已停用 :109XX 家宽落地，全部走内置 :{} {}）",
                                    crate::core::models::MIHOMO_HOP_PORT,
                                    settings.mihomo_hop_node_name
                                )
                            }
                            NetworkPresetKind::ClashOnly => {
                                let chosen = external_addr
                                    .as_deref()
                                    .map(crate::bridge::normalize_local_hop_input)
                                    .filter(|s| {
                                        !s.is_empty() && !s.eq_ignore_ascii_case(&mihomo_addr)
                                    })
                                    .unwrap_or_else(|| "127.0.0.1:7890".into());
                                settings.proxy_egress_enabled = false;
                                settings.default_local_hop = chosen.clone();
                                settings.ide_split_fallback = "auto".into();
                                st.save_settings(&settings)?;
                                format!(
                                    "已切换「仅走本机Clash」模式（已停用 :109XX 家宽落地，全部走 {chosen}）"
                                )
                            }
                        };

                        br.set_ide_split_policy(IdeSplitPolicy::from_settings(&settings))
                            .await;
                        if let Err(e) = art.mihomo.sync_with_store(&st, &settings, false).await {
                            if !matches!(preset, NetworkPresetKind::DirectEgress) {
                                tracing::warn!("应用网络预设同步 Mihomo 失败: {e}");
                            }
                        }
                        if settings.proxy_egress_enabled {
                            if let Ok(proxies) = st.list_proxies() {
                                let _ = br.sync_nodes(&proxies).await;
                                br.refresh_ide_route_from_nodes(&proxies).await;
                            }
                        } else {
                            br.stop_node_bridges().await;
                        }
                        let _ = sync_ide_route_to_active_account(&st, &br).await;
                        pt.broadcast_settings(st.data_dir(), &settings).await;
                        Ok(msg)
                    }
                    .await;

                    let succeeded = res.is_ok();
                    match res {
                        Ok(msg) => {
                            let _ = tx.send(BackendEvent::ToastOk(msg)).await;
                        }
                        Err(e) => {
                            let _ = tx.send(BackendEvent::ToastErr(e.to_string())).await;
                        }
                    }
                    emit_state(&st, &br, &art, &tx).await;
                    if succeeded
                        && !matches!(
                            preset,
                            NetworkPresetKind::MihomoOnly | NetworkPresetKind::ClashOnly
                        )
                    {
                        if let Ok(settings_now) = st.load_settings() {
                            if let Some(reason) =
                                detect_account_egress_prompt_reason(&st, &settings_now, false)
                            {
                                let _ = tx
                                    .send(BackendEvent::PromptPickAccountEgress { reason })
                                    .await;
                            }
                        }
                    }
                });
            }
            BackendCmd::AlignProxyHopToGlobal { proxy_id } => {
                let st = store.clone();
                let br = bridge.clone();
                let art = auto_rt.clone();
                let tx = evt_tx.clone();
                tokio::spawn(async move {
                    let res: Result<String> = async {
                        let settings = st.load_settings()?;
                        let Some(mut node) = st.get_proxy(&proxy_id)? else {
                            anyhow::bail!("未找到指定代理节点");
                        };
                        let global_hop = settings.default_local_hop.trim();
                        node.local_hop = if global_hop.is_empty() {
                            None
                        } else {
                            Some(global_hop.to_string())
                        };
                        let node_name = node.name.clone();
                        st.upsert_proxy(&node)?;
                        if settings.proxy_egress_enabled {
                            if let Ok(proxies) = st.list_proxies() {
                                let _ = br.sync_nodes(&proxies).await;
                                br.refresh_ide_route_from_nodes(&proxies).await;
                            }
                        }
                        let hop_label = if global_hop.is_empty() {
                            "直连".to_string()
                        } else {
                            global_hop.to_string()
                        };
                        Ok(format!("已将节点「{node_name}」前置跳板对齐为 {hop_label}"))
                    }
                    .await;
                    match res {
                        Ok(msg) => {
                            let _ = tx.send(BackendEvent::ToastOk(msg)).await;
                        }
                        Err(e) => {
                            let _ = tx.send(BackendEvent::ToastErr(e.to_string())).await;
                        }
                    }
                    emit_state(&st, &br, &art, &tx).await;
                });
            }
            BackendCmd::SetAutoHopFailover(enabled) => {
                let mut s = store.load_settings().unwrap_or_default();
                s.auto_hop_failover = enabled;
                if let Err(e) = store.save_settings(&s) {
                    let _ = evt_tx.send(BackendEvent::ToastErr(e.to_string())).await;
                } else {
                    let msg = if enabled {
                        "已开启「前置离线自动接管」：本机 Clash 关闭后将在数秒内自动切至内置前置或直连"
                    } else {
                        "已关闭「前置离线自动接管」"
                    };
                    let _ = evt_tx.send(BackendEvent::ToastOk(msg.into())).await;
                }
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::SetMihomoHopHealthCheck {
                enabled,
                interval_secs,
            } => {
                let mut s = store.load_settings().unwrap_or_default();
                s.mihomo_hop_health_check_enabled = enabled;
                if let Some(secs) = interval_secs {
                    s.mihomo_hop_health_check_interval_secs = secs.clamp(10, 300);
                }
                if let Err(e) = store.save_settings(&s) {
                    let _ = evt_tx.send(BackendEvent::ToastErr(e.to_string())).await;
                } else {
                    let msg = if enabled {
                        format!(
                            "已开启全局前置测活（每 {}s）：主节点失活自动切延迟最低的已加出口，恢复后自动切回",
                            s.mihomo_hop_health_check_interval_secs
                        )
                    } else {
                        "已关闭全局前置定期测活".to_string()
                    };
                    let _ = evt_tx.send(BackendEvent::ToastOk(msg)).await;
                }
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
            BackendCmd::TriggerMihomoHopHealthCheckNow => {
                if hop_health_checking.swap(true, Ordering::SeqCst) {
                    let _ = evt_tx
                        .send(BackendEvent::ToastOk("前置测活正在进行中…".into()))
                        .await;
                    continue;
                }
                let st = store.clone();
                let br = bridge.clone();
                let art = auto_rt.clone();
                let tx = evt_tx.clone();
                let flag = hop_health_checking.clone();
                tokio::spawn(async move {
                    let mut fail_streak: u8 = 0;
                    let mut recover_streak: u8 = 0;
                    let summary = run_mihomo_hop_health_check_step(
                        &st,
                        &br,
                        &art,
                        &tx,
                        true,
                        &mut fail_streak,
                        &mut recover_streak,
                    )
                    .await;
                    flag.store(false, Ordering::SeqCst);
                    match summary {
                        Ok(Some(msg)) => {
                            let _ = tx.send(BackendEvent::ToastOk(msg)).await;
                        }
                        Ok(None) => {}
                        Err(e) => {
                            let _ = tx.send(BackendEvent::ToastErr(e.to_string())).await;
                        }
                    }
                    emit_state(&st, &br, &art, &tx).await;
                });
            }
            BackendCmd::RestorePrimaryMihomoHop => {
                let st = store.clone();
                let br = bridge.clone();
                let art = auto_rt.clone();
                let tx = evt_tx.clone();
                tokio::spawn(async move {
                    let settings = st.load_settings().unwrap_or_default();
                    let primary_name = settings.mihomo_hop_node_name.trim().to_string();
                    art.mihomo.clear_hop_failover().await;
                    match art.mihomo.sync_with_store(&st, &settings, false).await {
                        Ok(()) => {
                            let _ = tx
                                .send(BackendEvent::ToastOk(format!(
                                    "已手动切回主全局前置「{}」",
                                    if primary_name.is_empty() {
                                        "默认前置"
                                    } else {
                                        &primary_name
                                    }
                                )))
                                .await;
                        }
                        Err(e) => {
                            let _ = tx.send(BackendEvent::ToastErr(e.to_string())).await;
                        }
                    }
                    emit_state(&st, &br, &art, &tx).await;
                });
            }
            BackendCmd::SilentRefreshMihomoDelays {
                sub_id,
                only_enabled,
            } => {
                if silent_delay_refreshing.swap(true, Ordering::SeqCst) {
                    continue;
                }
                let st = store.clone();
                let br = bridge.clone();
                let art = auto_rt.clone();
                let tx = evt_tx.clone();
                let flag = silent_delay_refreshing.clone();
                tokio::spawn(async move {
                    let settings = st.load_settings().unwrap_or_default();
                    let targets = build_auto_delay_refresh_targets(
                        &st,
                        &settings,
                        sub_id.as_deref(),
                        only_enabled,
                    );
                    if !targets.is_empty() {
                        let _ = art
                            .mihomo
                            .probe_nodes_delays_raw(&st, &settings, targets, true)
                            .await;
                        let _ = tx.send(BackendEvent::MihomoDelayTestFinished).await;
                        emit_state(&st, &br, &art, &tx).await;
                    }
                    flag.store(false, Ordering::SeqCst);
                });
            }
            BackendCmd::SetMihomoHopNodeAndApply {
                sub_id,
                node_name,
                enable_egress,
            } => {
                let st = store.clone();
                let br = bridge.clone();
                let art = auto_rt.clone();
                let tx = evt_tx.clone();
                let pt = pt_host.clone();
                tokio::spawn(async move {
                    let succeeded = match apply_mihomo_hop_node_inner(
                        &st,
                        &br,
                        &art,
                        &pt,
                        &sub_id,
                        &node_name,
                        enable_egress,
                    )
                    .await
                    {
                        Ok(msg) => {
                            let _ = tx.send(BackendEvent::ToastOk(msg)).await;
                            true
                        }
                        Err(e) => {
                            let _ = tx.send(BackendEvent::ToastErr(e.to_string())).await;
                            false
                        }
                    };
                    emit_state(&st, &br, &art, &tx).await;
                    if succeeded {
                        if let Ok(settings_now) = st.load_settings() {
                            if settings_now.proxy_egress_enabled {
                                if let Some(reason) =
                                    detect_account_egress_prompt_reason(&st, &settings_now, false)
                                {
                                    let _ = tx
                                        .send(BackendEvent::PromptPickAccountEgress { reason })
                                        .await;
                                }
                            }
                        }
                    }
                });
            }
            BackendCmd::RebindAccountEgress {
                account_id,
                target_proxy_id,
                scope,
                cleanup_redundant_mihomo_proxy_id,
            } => {
                let st = store.clone();
                let br = bridge.clone();
                let art = auto_rt.clone();
                let pt = pt_host.clone();
                let tx = evt_tx.clone();
                tokio::spawn(async move {
                    let res: Result<String> = async {
                        let mut settings = st.load_settings()?;
                        let mut settings_changed = false;
                        if !settings.proxy_egress_enabled {
                            settings.proxy_egress_enabled = true;
                            st.save_settings(&settings)?;
                            settings_changed = true;
                        }

                        let Some(mut target_node) = st.get_proxy(&target_proxy_id)? else {
                            anyhow::bail!("未找到目标出口节点");
                        };
                        if target_node.hk_redirected == Some(true) {
                            anyhow::bail!("目标节点「{}」已送中，禁止绑定为账号出口", target_node.name);
                        }

                        // 确保目标节点处于启用状态，且手动节点的前置跳板已对齐当前全局前置，避免选完不通
                        let global_hop = settings.default_local_hop.trim();
                        let desired_hop = if global_hop.is_empty() {
                            None
                        } else {
                            Some(global_hop.to_string())
                        };
                        let mut node_dirty = false;
                        if !target_node.enabled {
                            target_node.enabled = true;
                            node_dirty = true;
                        }
                        if !target_node.is_mihomo() && target_node.local_hop != desired_hop
                        {
                            target_node.local_hop = desired_hop;
                            node_dirty = true;
                        }
                        if node_dirty {
                            st.upsert_proxy(&target_node)?;
                        }

                        let accounts = st.list_accounts()?;
                        let active_acc = resolve_active_account_for_egress(
                            &st,
                            &settings,
                            &accounts,
                            account_id.as_deref(),
                        );

                        let old_proxy_id = active_acc
                            .as_ref()
                            .and_then(|a| a.bound_proxy_id.clone());

                        let mut rebound_count = 0usize;
                        for mut acc in accounts {
                            if acc.disabled {
                                continue;
                            }
                            let should_rebind = match scope {
                                AccountEgressRebindScope::ActiveOnly => {
                                    active_acc.as_ref().is_some_and(|a| a.id == acc.id)
                                }
                                AccountEgressRebindScope::SameProxyAccounts => {
                                    if let Some(ref old_pid) = old_proxy_id {
                                        acc.bound_proxy_id.as_deref() == Some(old_pid.as_str())
                                            || active_acc.as_ref().is_some_and(|a| a.id == acc.id)
                                    } else {
                                        active_acc.as_ref().is_some_and(|a| a.id == acc.id)
                                    }
                                }
                                AccountEgressRebindScope::AllAccounts => true,
                            };
                            if should_rebind {
                                acc.bound_proxy_id = Some(target_node.id.clone());
                                st.upsert_account(&acc)?;
                                rebound_count += 1;
                            }
                        }

                        if rebound_count == 0 {
                            anyhow::bail!("未找到可改绑的启用账号");
                        }

                        // 若勾选清理重复中转出口且已无任何账号占用，安全移出账号出口列表（不影响全局前置）
                        let mut cleaned_name: Option<String> = None;
                        if let Some(cid) = cleanup_redundant_mihomo_proxy_id
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty() && *s != target_node.id)
                        {
                            if let Ok(Some(old_node)) = st.get_proxy(cid) {
                                let still_used = st
                                    .list_accounts()
                                    .unwrap_or_default()
                                    .iter()
                                    .any(|a| a.bound_proxy_id.as_deref() == Some(cid));
                                if old_node.is_mihomo() && !still_used {
                                    let _ = st.delete_proxy(cid);
                                    cleaned_name = Some(old_node.name);
                                }
                            }
                        }

                        br.set_ide_split_policy(IdeSplitPolicy::from_settings(&settings))
                            .await;
                        if cleaned_name.is_some() || settings_changed {
                            let _ = art.mihomo.sync_with_store(&st, &settings, false).await;
                        }
                        if let Ok(proxies) = st.list_proxies() {
                            let _ = br.sync_nodes(&proxies).await;
                            br.refresh_ide_route_from_nodes(&proxies).await;
                        }
                        let _ = sync_ide_route_to_active_account(&st, &br).await;
                        if settings_changed {
                            pt.broadcast_settings(st.data_dir(), &settings).await;
                        }

                        let clean_note = cleaned_name
                            .map(|n| format!("，并已将重复中转「{n}」移出账号出口（仍保留为全局前置）"))
                            .unwrap_or_default();
                        let scope_desc = match scope {
                            AccountEgressRebindScope::ActiveOnly => "当前账号".to_string(),
                            AccountEgressRebindScope::SameProxyAccounts => {
                                format!("{rebound_count} 个同节点账号")
                            }
                            AccountEgressRebindScope::AllAccounts => {
                                format!("全部 {rebound_count} 个启用账号")
                            }
                        };
                        Ok(format!(
                            "已将{scope_desc}切换至「{} (:{} )」并即时刷新 :18921 路由{clean_note}",
                            target_node.name,
                            target_node.effective_port()
                        )
                        .replace(" )", ")"))
                    }
                    .await;

                    match res {
                        Ok(msg) => {
                            let _ = tx.send(BackendEvent::ToastOk(msg)).await;
                        }
                        Err(e) => {
                            let _ = tx.send(BackendEvent::ToastErr(e.to_string())).await;
                        }
                    }
                    emit_state(&st, &br, &art, &tx).await;
                });
            }
            BackendCmd::DistributeAccountsAcrossManualProxies {
                cleanup_redundant_mihomo_proxy_id,
            } => {
                let st = store.clone();
                let br = bridge.clone();
                let art = auto_rt.clone();
                let pt = pt_host.clone();
                let tx = evt_tx.clone();
                tokio::spawn(async move {
                    let res: Result<String> = async {
                        let mut settings = st.load_settings()?;
                        let mut settings_changed = false;
                        if !settings.proxy_egress_enabled {
                            settings.proxy_egress_enabled = true;
                            st.save_settings(&settings)?;
                            settings_changed = true;
                        }

                        let global_hop = settings.default_local_hop.trim();
                        let desired_hop = if global_hop.is_empty() {
                            None
                        } else {
                            Some(global_hop.to_string())
                        };

                        let mut manual_nodes: Vec<ProxyNode> = st
                            .list_proxies()?
                            .into_iter()
                            .filter(|p| !p.is_mihomo() && p.hk_redirected != Some(true))
                            .collect();
                        manual_nodes.sort_by_key(|p| p.effective_port());
                        if manual_nodes.is_empty() {
                            anyhow::bail!("代理池中没有可用的手动家宽节点");
                        }

                        for node in &mut manual_nodes {
                            let mut dirty = false;
                            if !node.enabled {
                                node.enabled = true;
                                dirty = true;
                            }
                            if node.local_hop != desired_hop {
                                node.local_hop = desired_hop.clone();
                                dirty = true;
                            }
                            if dirty {
                                st.upsert_proxy(node)?;
                            }
                        }

                        let accounts = st.list_accounts()?;
                        let mut assigned = 0usize;
                        for (idx, mut acc) in accounts
                            .into_iter()
                            .filter(|a| !a.disabled)
                            .enumerate()
                        {
                            let target = &manual_nodes[idx % manual_nodes.len()];
                            acc.bound_proxy_id = Some(target.id.clone());
                            st.upsert_account(&acc)?;
                            assigned += 1;
                        }
                        if assigned == 0 {
                            anyhow::bail!("没有可分配的启用账号");
                        }

                        let mut cleaned_name: Option<String> = None;
                        if let Some(cid) = cleanup_redundant_mihomo_proxy_id
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            if let Ok(Some(old_node)) = st.get_proxy(cid) {
                                let still_used = st
                                    .list_accounts()
                                    .unwrap_or_default()
                                    .iter()
                                    .any(|a| a.bound_proxy_id.as_deref() == Some(cid));
                                if old_node.is_mihomo() && !still_used {
                                    let _ = st.delete_proxy(cid);
                                    cleaned_name = Some(old_node.name);
                                }
                            }
                        }

                        br.set_ide_split_policy(IdeSplitPolicy::from_settings(&settings))
                            .await;
                        if cleaned_name.is_some() || settings_changed {
                            let _ = art.mihomo.sync_with_store(&st, &settings, false).await;
                        }
                        if let Ok(proxies) = st.list_proxies() {
                            let _ = br.sync_nodes(&proxies).await;
                            br.refresh_ide_route_from_nodes(&proxies).await;
                        }
                        let _ = sync_ide_route_to_active_account(&st, &br).await;
                        if settings_changed {
                            pt.broadcast_settings(st.data_dir(), &settings).await;
                        }

                        let clean_note = cleaned_name
                            .map(|n| format!("，并已将重复中转「{n}」移出账号出口"))
                            .unwrap_or_default();
                        Ok(format!(
                            "已将 {assigned} 个启用账号均匀分配至 {} 个家宽节点，:18921 路由已即时生效{clean_note}",
                            manual_nodes.len()
                        ))
                    }
                    .await;

                    match res {
                        Ok(msg) => {
                            let _ = tx.send(BackendEvent::ToastOk(msg)).await;
                        }
                        Err(e) => {
                            let _ = tx.send(BackendEvent::ToastErr(e.to_string())).await;
                        }
                    }
                    emit_state(&st, &br, &art, &tx).await;
                });
            }
            BackendCmd::CheckAppUpdate { manual } => {
                let st = store.clone();
                let tx = evt_tx.clone();
                tokio::spawn(async move {
                    let settings = st.load_settings().unwrap_or_default();
                    let fallback_ports = collect_active_update_proxy_ports(&st, &settings);
                    match check_for_update(&settings, &fallback_ports).await {
                        Ok(info) => {
                            if manual && !info.has_update {
                                let _ = tx
                                    .send(BackendEvent::ToastOk(format!(
                                        "当前已是最新版本 v{} ({})",
                                        info.current_version, info.current_build_id
                                    )))
                                    .await;
                            }
                            let _ = tx
                                .send(BackendEvent::UpdateChecked(Ok(info), manual))
                                .await;
                        }
                        Err(e) => {
                            let msg = e.to_string();
                            if manual {
                                let _ = tx
                                    .send(BackendEvent::ToastErr(format!("检查更新失败: {msg}")))
                                    .await;
                            }
                            let _ = tx
                                .send(BackendEvent::UpdateChecked(Err(msg), manual))
                                .await;
                        }
                    }
                });
            }
            BackendCmd::DownloadAndInstallUpdate(info) => {
                if app_updating.swap(true, Ordering::SeqCst) {
                    let _ = evt_tx
                        .send(BackendEvent::ToastOk("更新安装包已在后台下载中…".into()))
                        .await;
                    continue;
                }
                let st = store.clone();
                let tx = evt_tx.clone();
                let flag = app_updating.clone();
                tokio::spawn(async move {
                    let settings = st.load_settings().unwrap_or_default();
                    let fallback_ports = collect_active_update_proxy_ports(&st, &settings);
                    let tx_prog = tx.clone();
                    let res = download_update_installer(
                        st.data_dir(),
                        &info,
                        &settings,
                        &fallback_ports,
                        move |prog| {
                            let _ = tx_prog.try_send(BackendEvent::UpdateProgress(prog));
                        },
                    )
                    .await;

                    match res {
                        Ok(installer_path) => match launch_installer_for_self_update(&installer_path)
                        {
                            Ok(()) => {
                                let _ = tx
                                    .send(BackendEvent::ToastOk(
                                        "安装包已验签并启动，正在原目录平滑升级并重启…".into(),
                                    ))
                                    .await;
                                tokio::time::sleep(Duration::from_millis(500)).await;
                                let _ = tx.send(BackendEvent::RequestAppExit).await;
                            }
                            Err(e) => {
                                let msg = e.to_string();
                                let _ = tx
                                    .send(BackendEvent::UpdateProgress(AppUpdateProgress {
                                        active: false,
                                        stage: "启动安装程序失败".into(),
                                        ready_installer_path: Some(
                                            installer_path.display().to_string(),
                                        ),
                                        error: Some(msg.clone()),
                                        ..Default::default()
                                    }))
                                    .await;
                                let _ = tx.send(BackendEvent::ToastErr(msg)).await;
                            }
                        },
                        Err(e) => {
                            let msg = e.to_string();
                            let _ = tx
                                .send(BackendEvent::UpdateProgress(AppUpdateProgress {
                                    active: false,
                                    stage: "下载或校验失败".into(),
                                    error: Some(msg.clone()),
                                    ..Default::default()
                                }))
                                .await;
                            let _ = tx.send(BackendEvent::ToastErr(msg)).await;
                        }
                    }
                    flag.store(false, Ordering::SeqCst);
                });
            }
            BackendCmd::Shutdown => {
                let _ = monitor_stop_tx.send(true);
                pt_host.stop();
                auto_rt.gemini_bridge.stop().await;
                auto_rt.mihomo.stop().await;
                let _ = dispose_page_overlay_surfaces().await;
                bridge.stop_all().await;
                break;
            }
        }
    }
}

/// 收集可用于访问更新服务器的本机备用代理端口（例如已启用的 Mihomo 节点 `:109XX`）。
fn collect_active_update_proxy_ports(store: &Store, settings: &AppSettings) -> Vec<u16> {
    let mut ports = Vec::new();
    if let Ok(proxies) = store.list_proxies() {
        for p in proxies.iter().filter(|p| p.enabled && p.is_mihomo()) {
            ports.push(p.effective_port());
        }
        if settings.proxy_egress_enabled {
            for p in proxies.iter().filter(|p| p.enabled && !p.is_mihomo()).take(2) {
                let port = p.effective_port();
                if !ports.contains(&port) {
                    ports.push(port);
                }
            }
        }
    }
    ports
}

/// 将指定订阅节点设为「内置全局前置 (:11899)」并闭环同步分流、手动节点跳板与内核。
async fn apply_mihomo_hop_node_inner(
    st: &Store,
    br: &BridgeManager,
    art: &Arc<AutoSwitchRuntime>,
    pt: &PowertoolsHostHandle,
    sub_id: &str,
    node_name: &str,
    enable_egress: Option<bool>,
) -> Result<String> {
    let Some(sub) = st.get_mihomo_subscription(sub_id)? else {
        anyhow::bail!("未找到指定订阅");
    };
    let raw_list: Vec<serde_json::Value> =
        serde_json::from_str(&sub.raw_proxies_json).unwrap_or_default();
    let exists = raw_list
        .iter()
        .any(|v| v.get("name").and_then(serde_json::Value::as_str) == Some(node_name));
    if !exists {
        anyhow::bail!("订阅「{}」中不存在节点「{node_name}」", sub.name);
    }

    let hop_addr = AppSettings::mihomo_hop_addr();
    let mut settings = st.load_settings()?;
    settings.mihomo_hop_sub_id = sub_id.to_string();
    settings.mihomo_hop_node_name = node_name.to_string();
    settings.default_local_hop = hop_addr.clone();
    settings.ide_split_fallback = "auto".into();
    if let Some(eg) = enable_egress {
        settings.proxy_egress_enabled = eg;
    }
    st.save_settings(&settings)?;

    let migrated = sync_manual_proxy_hops(st, None, Some(&hop_addr))?;

    art.mihomo.clear_hop_failover().await;
    art.mihomo.sync_with_store(st, &settings, false).await?;
    br.set_ide_split_policy(IdeSplitPolicy::from_settings(&settings))
        .await;
    if settings.proxy_egress_enabled {
        if let Ok(proxies) = st.list_proxies() {
            let _ = br.sync_nodes(&proxies).await;
            br.refresh_ide_route_from_nodes(&proxies).await;
        }
    } else {
        br.stop_node_bridges().await;
    }
    let _ = sync_ide_route_to_active_account(st, br).await;
    pt.broadcast_settings(st.data_dir(), &settings).await;

    let hop_label = settings.builtin_hop_short_name();
    let mode_tag = match enable_egress {
        Some(true) => format!("（已切入「{hop_label}-家宽落地」模式）"),
        Some(false) => format!("（已切入「仅走{hop_label}」模式）"),
        None => String::new(),
    };
    let mig_note = if migrated > 0 {
        format!("，{migrated} 个手动节点已对齐内置前置")
    } else {
        String::new()
    };
    Ok(format!(
        "已将「{node_name}」设为全局前置 ({hop_addr}){mig_note}{mode_tag}"
    ))
}

/// 收集「启动 / 打开订阅内核面板自动测速」的目标节点：
/// - 优先测「当前主/实际全局前置 + 全部已加为账号出口（且启用）的订阅节点」（通常 5-20 个，1-2 秒测完）；
/// - 若尚未添加任何账号出口且非仅启用筛选，则回退测当前订阅（或首个订阅）的前 30 个节点。
fn build_auto_delay_refresh_targets(
    store: &Store,
    settings: &AppSettings,
    sub_id_opt: Option<&str>,
    only_enabled: bool,
) -> Vec<(String, String)> {
    let subs = store.list_mihomo_subscriptions().unwrap_or_default();
    if subs.is_empty() {
        return Vec::new();
    }
    let db_proxies = store.list_proxies().unwrap_or_default();
    let mut targets: Vec<(String, String)> = Vec::new();

    if settings.has_mihomo_hop() {
        let primary = (
            settings.mihomo_hop_sub_id.trim().to_string(),
            settings.mihomo_hop_node_name.trim().to_string(),
        );
        if subs.iter().any(|s| {
            s.id == primary.0
                && serde_json::from_str::<Vec<serde_json::Value>>(&s.raw_proxies_json)
                    .unwrap_or_default()
                    .iter()
                    .any(|v| {
                        v.get("name").and_then(serde_json::Value::as_str)
                            == Some(primary.1.as_str())
                    })
        }) {
            targets.push(primary);
        }
    }

    for item in collect_enabled_mihomo_egress_targets(&subs, &db_proxies) {
        if !targets.iter().any(|t| t == &item) {
            targets.push(item);
        }
    }

    if !targets.is_empty() || only_enabled {
        return targets;
    }

    // 没有任何已加出口节点时，回退测当前/首个订阅的前 30 个节点
    let target_sub = sub_id_opt
        .and_then(|sid| subs.iter().find(|s| s.id == sid))
        .or_else(|| subs.first());
    if let Some(sub) = target_sub {
        let raw: Vec<serde_json::Value> =
            serde_json::from_str(&sub.raw_proxies_json).unwrap_or_default();
        for name in raw
            .iter()
            .filter_map(|v| v.get("name").and_then(serde_json::Value::as_str))
            .take(30)
        {
            targets.push((sub.id.clone(), name.to_string()));
        }
    }
    targets
}

/// 单轮内置全局前置测活状态机：
/// - `manual == true` 时单次失败/恢复立即生效并返回反馈文案；
/// - 后台自动巡检时采用「连续 2 次失活切延迟最低的已加出口、主节点连续 2 次恢复自动切回」防抖策略。
async fn run_mihomo_hop_health_check_step(
    store: &Store,
    bridge: &BridgeManager,
    auto_rt: &Arc<AutoSwitchRuntime>,
    evt_tx: &Sender<BackendEvent>,
    manual: bool,
    active_fail_streak: &mut u8,
    primary_recover_streak: &mut u8,
) -> Result<Option<String>> {
    let settings = store.load_settings().unwrap_or_default();
    if !settings.is_using_mihomo_hop() || !settings.has_mihomo_hop() {
        if manual {
            anyhow::bail!("当前未启用内置全局前置（:11899），无需测活");
        }
        return Ok(None);
    }

    let primary = (
        settings.mihomo_hop_sub_id.trim().to_string(),
        settings.mihomo_hop_node_name.trim().to_string(),
    );
    let override_now = auto_rt.mihomo.hop_failover_override().await;
    let active = override_now.clone().unwrap_or_else(|| primary.clone());
    let in_failover = active != primary;

    let mut probe_list = vec![active.clone()];
    if in_failover {
        probe_list.push(primary.clone());
    }

    let results = auto_rt
        .mihomo
        .probe_nodes_delays_raw(store, &settings, probe_list, manual)
        .await?;

    let active_delay = results.get(&active).copied().flatten().filter(|&d| d > 0);
    let primary_delay = results.get(&primary).copied().flatten().filter(|&d| d > 0);
    let threshold: u8 = if manual { 1 } else { 2 };

    // 1. 若当前处于故障暂切态，先优先检查手动主节点是否已恢复
    if in_failover {
        if let Some(p_ms) = primary_delay {
            *primary_recover_streak = primary_recover_streak.saturating_add(1);
            if *primary_recover_streak >= threshold {
                *primary_recover_streak = 0;
                *active_fail_streak = 0;
                auto_rt.mihomo.clear_hop_failover().await;
                auto_rt.mihomo.sync_with_store(store, &settings, false).await?;
                auto_rt.mihomo.record_hop_health_check(true, None).await;
                let msg = format!(
                    "全局前置主节点「{}」已恢复（{p_ms}ms），已自动切回",
                    primary.1
                );
                if !manual {
                    let _ = evt_tx.send(BackendEvent::ToastOk(msg.clone())).await;
                    emit_state(store, bridge, auto_rt, evt_tx).await;
                }
                return Ok(Some(msg));
            }
        } else {
            *primary_recover_streak = 0;
        }
    }

    // 2. 当前承载 :11899 的节点存活
    if let Some(a_ms) = active_delay {
        *active_fail_streak = 0;
        auto_rt.mihomo.record_hop_health_check(true, None).await;
        if !manual {
            emit_state(store, bridge, auto_rt, evt_tx).await;
            return Ok(None);
        }
        return Ok(Some(if in_failover {
            format!(
                "暂代前置「{}」测活正常（{a_ms}ms）；主节点「{}」仍未恢复",
                active.1, primary.1
            )
        } else {
            format!("全局前置「{}」测活正常（{a_ms}ms）", active.1)
        }));
    }

    // 3. 当前承载 :11899 的节点本次失活
    *active_fail_streak = active_fail_streak.saturating_add(1);
    if *active_fail_streak < threshold {
        let note = format!(
            "节点「{}」单次测活超时，等待下轮复检确认",
            active.1
        );
        auto_rt.mihomo.record_hop_health_check(false, Some(note)).await;
        emit_state(store, bridge, auto_rt, evt_tx).await;
        return Ok(None);
    }

    *active_fail_streak = 0;
    *primary_recover_streak = 0;

    // 4. 并发测活「其他已加为账号出口且启用的订阅节点」，选延迟最低者顶上
    let subs = store.list_mihomo_subscriptions().unwrap_or_default();
    let db_proxies = store.list_proxies().unwrap_or_default();
    let all_egress = collect_enabled_mihomo_egress_targets(&subs, &db_proxies);
    let backup_pool: Vec<(String, String)> = all_egress
        .into_iter()
        .filter(|c| c != &primary && c != &active)
        .collect();

    if backup_pool.is_empty() {
        let reason = format!(
            "全局前置「{}」测活失活，但暂无其他已加为账号出口的备用节点",
            active.1
        );
        auto_rt
            .mihomo
            .record_hop_health_check(false, Some(reason.clone()))
            .await;
        if !manual {
            emit_state(store, bridge, auto_rt, evt_tx).await;
            return Ok(None);
        }
        return Ok(Some(reason));
    }

    let backup_results = auto_rt
        .mihomo
        .probe_nodes_delays_raw(store, &settings, backup_pool.clone(), false)
        .await?;
    let picked = pick_lowest_alive_backup(&backup_pool, &backup_results, &[&primary, &active]);

    if let Some(((bk_sid, bk_name), bk_ms)) = picked {
        let reason = format!(
            "主前置「{}」失活，已暂切至「{}」({bk_ms}ms)，主节点恢复后自动切回",
            primary.1, bk_name
        );
        auto_rt
            .mihomo
            .set_hop_failover_override(Some((bk_sid, bk_name.clone())), Some(reason.clone()))
            .await;
        auto_rt.mihomo.sync_with_store(store, &settings, false).await?;
        auto_rt
            .mihomo
            .record_hop_health_check(true, Some(reason))
            .await;
        let toast = format!(
            "全局前置「{}」失活，已自动暂切至备用出口「{bk_name}」({bk_ms}ms)",
            active.1
        );
        if !manual {
            let _ = evt_tx.send(BackendEvent::ToastOk(toast.clone())).await;
            emit_state(store, bridge, auto_rt, evt_tx).await;
        }
        Ok(Some(toast))
    } else {
        let reason = format!(
            "全局前置「{}」失活，且其余 {} 个已加账号出口均未测通",
            active.1,
            backup_pool.len()
        );
        auto_rt
            .mihomo
            .record_hop_health_check(false, Some(reason.clone()))
            .await;
        if !manual {
            emit_state(store, bridge, auto_rt, evt_tx).await;
            return Ok(None);
        }
        Ok(Some(reason))
    }
}

/// 后台内置全局前置定期测活与启动静默测速守护协程：
/// 1. 启动 3 秒后静默测一次「全局前置 + 全部已加账号出口节点」并持久化落盘；
/// 2. 按 `mihomo_hop_health_check_interval_secs` 定期测活内置全局前置，挂了自动切延迟最低的已加出口，主节点恢复连续 2 次后自动切回。
fn spawn_mihomo_hop_health_monitor(
    store: Store,
    bridge: BridgeManager,
    auto_rt: Arc<AutoSwitchRuntime>,
    evt_tx: Sender<BackendEvent>,
    mut stop_rx: watch::Receiver<bool>,
) {
    tokio::spawn(async move {
        // 启动 3 秒后静默测一次已加出口节点，确保打开界面和拓扑图立刻看到最新延迟
        tokio::select! {
            _ = stop_rx.changed() => {
                if *stop_rx.borrow() {
                    return;
                }
            }
            _ = tokio::time::sleep(Duration::from_secs(3)) => {}
        }
        if *stop_rx.borrow() {
            return;
        }
        if let Ok(settings) = store.load_settings() {
            let targets = build_auto_delay_refresh_targets(&store, &settings, None, false);
            if !targets.is_empty() {
                let snap = auto_rt.mihomo.snapshot(&store, &settings).await;
                if snap.kernel_available && (snap.running || settings.is_using_mihomo_hop()) {
                    if let Ok(res) = auto_rt
                        .mihomo
                        .probe_nodes_delays_raw(&store, &settings, targets, false)
                        .await
                    {
                        if settings.is_using_mihomo_hop() && settings.has_mihomo_hop() {
                            let primary = (
                                settings.mihomo_hop_sub_id.trim().to_string(),
                                settings.mihomo_hop_node_name.trim().to_string(),
                            );
                            if let Some(opt_ms) = res.get(&primary) {
                                auto_rt
                                    .mihomo
                                    .record_hop_health_check(opt_ms.is_some(), None)
                                    .await;
                            }
                        }
                        emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
                    }
                }
            }
        }

        let mut active_fail_streak: u8 = 0;
        let mut primary_recover_streak: u8 = 0;
        let mut last_primary: Option<(String, String)> = None;
        let mut elapsed_secs: u64 = 0;

        loop {
            tokio::select! {
                _ = stop_rx.changed() => {
                    if *stop_rx.borrow() {
                        break;
                    }
                }
                _ = tokio::time::sleep(Duration::from_secs(5)) => {}
            }
            if *stop_rx.borrow() {
                break;
            }
            elapsed_secs = elapsed_secs.saturating_add(5);

            let Ok(settings) = store.load_settings() else {
                continue;
            };
            let interval = settings.mihomo_hop_health_check_interval_secs.clamp(10, 300);
            if elapsed_secs < interval {
                continue;
            }
            elapsed_secs = 0;

            if !settings.mihomo_hop_health_check_enabled
                || !settings.is_using_mihomo_hop()
                || !settings.has_mihomo_hop()
            {
                active_fail_streak = 0;
                primary_recover_streak = 0;
                continue;
            }

            let cur_primary = (
                settings.mihomo_hop_sub_id.trim().to_string(),
                settings.mihomo_hop_node_name.trim().to_string(),
            );
            if last_primary.as_ref() != Some(&cur_primary) {
                last_primary = Some(cur_primary);
                active_fail_streak = 0;
                primary_recover_streak = 0;
            }

            let _ = run_mihomo_hop_health_check_step(
                &store,
                &bridge,
                &auto_rt,
                &evt_tx,
                false,
                &mut active_fail_streak,
                &mut primary_recover_streak,
            )
            .await;
        }
    });
}

/// 后台 3 秒前置跳板离线自动接管守护循环（窗口最小化至托盘时同样生效）：
/// 当外部本机前置（如 Clash :7890）连续 2 次检测离线时：
/// 1. 已选过内置全局前置节点 -> 无缝切至内置 :11899 并同步手动节点跳板；
/// 2. 未选过内置全局前置但有订阅与内核 -> 自动选延迟最低（或首个）节点临时兜底不断网，并弹出选节点弹窗交用户确认/改选；
/// 3. 无订阅或无内核 -> 自动切回本机直连并清掉死跳板，防止反重力卡死无限重启。
fn spawn_hop_failover_monitor(
    store: Store,
    bridge: BridgeManager,
    auto_rt: Arc<AutoSwitchRuntime>,
    pt_host: PowertoolsHostHandle,
    evt_tx: Sender<BackendEvent>,
    mut stop_rx: watch::Receiver<bool>,
) {
    tokio::spawn(async move {
        let mut offline_streak: u8 = 0;
        let mut last_checked_hop = String::new();

        loop {
            tokio::select! {
                _ = stop_rx.changed() => {
                    if *stop_rx.borrow() {
                        break;
                    }
                }
                _ = tokio::time::sleep(Duration::from_secs(3)) => {}
            }
            if *stop_rx.borrow() {
                break;
            }

            let Ok(settings) = store.load_settings() else {
                continue;
            };
            if !settings.auto_hop_failover {
                offline_streak = 0;
                continue;
            }
            let hop_raw = settings.default_local_hop.trim().to_string();
            if hop_raw.is_empty() || settings.is_using_mihomo_hop() {
                offline_streak = 0;
                last_checked_hop.clear();
                continue;
            }
            if hop_raw != last_checked_hop {
                last_checked_hop = hop_raw.clone();
                offline_streak = 0;
            }

            let st = probe_hop_status(&hop_raw).await;
            if st.online {
                offline_streak = 0;
                continue;
            }

            offline_streak = offline_streak.saturating_add(1);
            if offline_streak < 2 {
                continue;
            }
            offline_streak = 0;

            // 触发自动接管：先检查是否已配置有效内置全局前置，或可从订阅自动挑一个临时顶上
            let snap = auto_rt.mihomo.snapshot(&store, &settings).await;
            let configured_valid = settings.has_mihomo_hop()
                && snap.subscriptions.iter().any(|sub| {
                    sub.id == settings.mihomo_hop_sub_id
                        && sub
                            .nodes
                            .iter()
                            .any(|n| n.name == settings.mihomo_hop_node_name)
                });

            if snap.kernel_available && configured_valid {
                let sid = settings.mihomo_hop_sub_id.clone();
                let nname = settings.mihomo_hop_node_name.clone();
                if apply_mihomo_hop_node_inner(&store, &bridge, &auto_rt, &pt_host, &sid, &nname, None)
                    .await
                    .is_ok()
                {
                    let _ = evt_tx
                        .send(BackendEvent::ToastOk(format!(
                            "检测到外部前置 {hop_raw} 已关闭，已自动切换至内置全局前置「{nname}」（不断网）"
                        )))
                        .await;
                    emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
                    if let Ok(s_now) = store.load_settings() {
                        if let Some(reason) =
                            detect_account_egress_prompt_reason(&store, &s_now, true)
                        {
                            let _ = evt_tx
                                .send(BackendEvent::PromptPickAccountEgress { reason })
                                .await;
                        }
                    }
                    continue;
                }
            }

            // 未选过前置但有订阅与内核：先自动选延迟最低（或首个）节点顶上，再弹选节点窗口让用户确认/改选
            if snap.kernel_available {
                let best_node = snap
                    .subscriptions
                    .iter()
                    .flat_map(|s| s.nodes.iter())
                    .min_by_key(|n| n.delay_ms.unwrap_or(u64::MAX))
                    .map(|n| (n.sub_id.clone(), n.name.clone()));

                if let Some((best_sid, best_name)) = best_node {
                    if apply_mihomo_hop_node_inner(
                        &store, &bridge, &auto_rt, &pt_host, &best_sid, &best_name, None,
                    )
                    .await
                    .is_ok()
                    {
                        let reason = format!(
                            "检测到外部前置 {hop_raw} 已关闭，已自动切至「{best_name}」保底不断网；你可在此直接改选其他全局前置节点："
                        );
                        let _ = evt_tx
                            .send(BackendEvent::ToastOk(format!(
                                "检测到 {hop_raw} 离线，已自动启用内置前置「{best_name}」接管"
                            )))
                            .await;
                        let _ = evt_tx
                            .send(BackendEvent::PromptPickMihomoHop {
                                reason,
                                enable_egress_after_pick: None,
                            })
                            .await;
                        emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
                        continue;
                    }
                }
            }

            // 无订阅或无法启动内置内核：安全回退至本机直连并清掉死跳板
            let mut next = settings.clone();
            next.default_local_hop.clear();
            next.ide_split_fallback = "direct".into();
            if store.save_settings(&next).is_ok() {
                let cleared = sync_manual_proxy_hops(&store, None, None).unwrap_or(0);
                bridge
                    .set_ide_split_policy(IdeSplitPolicy::from_settings(&next))
                    .await;
                if next.proxy_egress_enabled {
                    if let Ok(proxies) = store.list_proxies() {
                        let _ = bridge.sync_nodes(&proxies).await;
                        bridge.refresh_ide_route_from_nodes(&proxies).await;
                    }
                }
                let _ = sync_ide_route_to_active_account(&store, &bridge).await;
                pt_host.broadcast_settings(store.data_dir(), &next).await;
                let extra = if cleared > 0 {
                    format!("并清空 {cleared} 个手动节点死跳板")
                } else {
                    String::new()
                };
                let _ = evt_tx
                    .send(BackendEvent::ToastOk(format!(
                        "检测到外部前置 {hop_raw} 已关闭，已自动切回本机直连{extra}"
                    )))
                    .await;
                emit_state(&store, &bridge, &auto_rt, &evt_tx).await;
            }
        }
    });
}

/// 启动后延迟 15 秒静默检查新版本（仅在有新版本时推送前端显示顶栏提醒，绝不打扰日常使用）。
fn spawn_startup_update_check(
    store: Store,
    evt_tx: Sender<BackendEvent>,
    mut stop_rx: watch::Receiver<bool>,
) {
    tokio::spawn(async move {
        tokio::select! {
            _ = stop_rx.changed() => {
                if *stop_rx.borrow() {
                    return;
                }
            }
            _ = tokio::time::sleep(Duration::from_secs(15)) => {}
        }
        if *stop_rx.borrow() {
            return;
        }
        let Ok(settings) = store.load_settings() else {
            return;
        };
        if !settings.auto_check_update {
            return;
        }
        let fallback_ports = collect_active_update_proxy_ports(&store, &settings);
        if let Ok(info) = check_for_update(&settings, &fallback_ports).await {
            if info.has_update {
                let _ = evt_tx
                    .send(BackendEvent::UpdateChecked(Ok(info), false))
                    .await;
            }
        }
    });
}

/// 同步更新非 Mihomo 手动节点的 `local_hop`：
/// - `only_if_matches == Some(old)`：仅更新当前 `local_hop` 等于 `old` 的手动节点（用于停用/删除内置前置时的精准清理）；
/// - `only_if_matches == None`：对所有非 Mihomo、非 `local_proxy` 的手动落地节点统一应用 `new_hop`
///   （即使之前因切换「直连」被清空为 `None`，切回「内置 :11899」或「外部 :7890」时也能立即重新接上前置，彻底闭环）。
fn sync_manual_proxy_hops(
    store: &Store,
    only_if_matches: Option<&str>,
    new_hop: Option<&str>,
) -> Result<usize> {
    let proxies = store.list_proxies()?;
    let target_hop = new_hop.map(str::trim).filter(|s| !s.is_empty());
    let mut changed = 0usize;
    for mut p in proxies {
        if p.is_mihomo() || p.source == "local_proxy" {
            continue;
        }
        let cur = p.local_hop.as_deref().map(str::trim).unwrap_or("");
        if let Some(expected) = only_if_matches {
            if !cur.eq_ignore_ascii_case(expected.trim()) {
                continue;
            }
        }
        let already_same = match target_hop {
            Some(t) => cur.eq_ignore_ascii_case(t),
            None => cur.is_empty(),
        };
        if already_same {
            continue;
        }
        p.local_hop = target_hop.map(str::to_string);
        store.upsert_proxy(&p)?;
        changed += 1;
    }
    Ok(changed)
}

async fn ensure_or_reuse_proxy_port(
    bridge: &BridgeManager,
    proxy: &ProxyNode,
) -> Result<u16> {
    let eff_port = proxy.effective_port();
    if crate::bridge::check_local_port_open("127.0.0.1", eff_port, 150)
        .await
        .is_some()
    {
        return Ok(eff_port);
    }
    bridge.ensure_node_running(proxy).await
}

fn build_local_proxy_node_name(port: u16, detected_label: Option<&str>) -> String {
    if let Some(lbl) = detected_label.map(str::trim).filter(|s| !s.is_empty()) {
        let short = lbl.split('/').next().unwrap_or(lbl).trim();
        format!("本机代理 ({short} :{port})")
    } else {
        format!("本机代理 (:{port})")
    }
}

/// 一键基于本机代理（Clash / FlClash / v2rayN / Xray 等）创建或复用托管双协议桥接节点。
/// 自动支持 SOCKS5 / HTTP 混合端口，绝不发生前置 hop 套娃自环，让无独立住宅 IP 的用户 10 秒开箱即用。
async fn create_or_reuse_local_proxy_node(
    store: &Store,
    bridge: &BridgeManager,
    explicit_addr: Option<&str>,
    bind_unbound_accounts: bool,
) -> Result<String> {
    let settings = store.load_settings().unwrap_or_default();
    let detected = crate::bridge::detect_local_proxy_candidates().await;

    let raw_addr = explicit_addr
        .map(crate::bridge::normalize_local_hop_input)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let h = crate::bridge::normalize_local_hop_input(&settings.default_local_hop);
            if h.is_empty() { None } else { Some(h) }
        })
        .or_else(|| detected.first().map(|h| h.addr.clone()))
        .ok_or_else(|| {
            anyhow!(
                "未检测到本机代理端口（Clash / FlClash / v2rayN / Xray），请先启动本机代理或在「设置 → 代理与协议」填写本机跳板端口"
            )
        })?;

    let (host, port) = if raw_addr.contains("://") {
        let parsed = crate::bridge::upstream::parse_upstream_url(&raw_addr)?;
        (parsed.host, parsed.port)
    } else {
        let sa: std::net::SocketAddr = raw_addr
            .parse()
            .map_err(|_| anyhow!("无效本机代理地址: {raw_addr}"))?;
        (sa.ip().to_string(), sa.port())
    };

    let upstream_url = format!("socks5://{host}:{port}");
    let mut proxies = store.list_proxies().unwrap_or_default();

    let target_node = if let Some(existing) = proxies.iter_mut().find(|p| {
        crate::bridge::upstream::parse_upstream_url(&p.upstream_url)
            .ok()
            .is_some_and(|u| {
                (u.host.eq_ignore_ascii_case(&host)
                    || (u.host == "localhost" && host == "127.0.0.1"))
                    && u.port == port
            })
    }) {
        existing.enabled = true;
        existing.local_hop = None;
        if existing.nature.trim().is_empty() {
            existing.nature = "本机代理".to_string();
        }
        let cloned = existing.clone();
        store.upsert_proxy(&cloned)?;
        cloned
    } else {
        let used_ports: std::collections::HashSet<u16> =
            proxies.iter().map(|p| p.local_port).collect();
        let local_port = (10900u16..=10999u16)
            .find(|p| !used_ports.contains(p))
            .ok_or_else(|| anyhow!("本地桥接端口池 10900-10999 已满"))?;
        let detected_label = detected
            .iter()
            .find(|h| h.addr.ends_with(&format!(":{port}")))
            .map(|h| h.label.as_str());
        let node = ProxyNode {
            id: uuid::Uuid::new_v4().to_string(),
            name: build_local_proxy_node_name(port, detected_label),
            local_port,
            upstream_url: upstream_url.clone(),
            local_hop: None,
            prefer_ipv6_local_dns: false,
            nature: "本机代理".to_string(),
            enabled: true,
            bridge_mode: BridgeMode::Managed,
            external_port: None,
            country_code: None,
            isp: None,
            external_relay: None,
            source: "local_proxy".to_string(),
            last_egress_ip: None,
            last_latency_ms: None,
            hk_redirected: None,
            last_checked_at: None,
            last_error: None,
            notes: format!("复用本机代理 {host}:{port}（如需防多号连坐，可随时改绑独立节点）"),
        };
        store.upsert_proxy(&node)?;
        node
    };

    if settings.proxy_egress_enabled {
        if let Ok(all_proxies) = store.list_proxies() {
            let _ = bridge.sync_nodes(&all_proxies).await;
            bridge.refresh_ide_route_from_nodes(&all_proxies).await;
        }
    }

    let mut bound_cnt = 0usize;
    if bind_unbound_accounts {
        if let Ok(accs) = store.list_accounts() {
            for mut a in accs {
                if a.bound_proxy_id.is_none() {
                    a.bound_proxy_id = Some(target_node.id.clone());
                    if store.upsert_account(&a).is_ok() {
                        bound_cnt += 1;
                    }
                }
            }
        }
        let _ = sync_ide_route_to_active_account(store, bridge).await;
    }

    let bind_note = if bound_cnt > 0 {
        format!("，已自动绑定 {bound_cnt} 个待绑账号")
    } else {
        String::new()
    };
    Ok(format!(
        "已就绪 {}（本地监听 :{} → {host}:{port}{bind_note}）",
        target_node.name, target_node.local_port
    ))
}

/// 判断 Token 刷新错误是否属于 OAuth 授权永久失效（`invalid_grant` / Token 已过期或被撤销）。
pub(crate) fn is_invalid_grant_error(err: &anyhow::Error) -> bool {
    let msg = format!("{err:#}").to_ascii_lowercase();
    msg.contains("invalid_grant")
        || msg.contains("token has been expired or revoked")
        || msg.contains("token has been revoked")
}

pub async fn refresh_single_quota_inner(
    store: &Store,
    bridge: &BridgeManager,
    account_id: &str,
) -> Result<String> {
    let settings = store.load_settings()?;
    let mut acc = store
        .get_account(account_id)?
        .ok_or_else(|| anyhow::anyhow!("账号不存在"))?;
    let (target, _proxy_opt) = resolve_account_http_target(store, bridge, &settings, &acc).await?;
    let target_label = target.display_label();

    let (fresh, refreshed) = match ensure_fresh_token_via_target(&acc.token, &target).await {
        Ok(pair) => pair,
        Err(e) => {
            if is_invalid_grant_error(&e) {
                let mut snap = acc.quota.clone().unwrap_or_default();
                snap.ineligible_reason_code = Some("AUTH_EXPIRED".into());
                snap.ineligible_reason_message = Some(
                    "OAuth Token 已过期或被撤销 (invalid_grant)，请点击「重新授权」恢复".into(),
                );
                snap.fetched_at = chrono::Utc::now().timestamp();
                acc.quota = Some(snap.clone());
                let _ = store.upsert_account(&acc);
                let _ = store.save_quota_snapshot(&acc.id, &snap);
                anyhow::bail!(
                    "授权已失效 (invalid_grant)：{} 的 Token 已过期或被撤销，请点「重新授权」恢复",
                    acc.email
                );
            }
            return Err(e);
        }
    };
    if refreshed {
        acc.token = fresh;
        if let Some(ref mut q) = acc.quota {
            q.clear_auth_expired();
        }
        store.upsert_account(&acc)?;
    }

    let was_banned = acc.quota.as_ref().is_some_and(|q| q.is_banned());
    // 正常账号刷额度保持零推理探针（遵循防风控策略）；
    // 仅当账号当前已标 TOS 封禁、用户主动点单号「刷额度」时，自动附带一次数据面复检，
    // 防止申诉解封后一直卡死在历史 banned 状态洗不白。
    let (mut snap, pid) = fetch_single_account_quota_with_options(
        &acc.token.access_token,
        acc.token.project_id.as_deref(),
        &target,
        &settings.hub_user_agent(),
        was_banned,
    )
    .await?;

    crate::core::quota::preserve_tier_if_lca_missing(&mut snap, acc.quota.as_ref());
    crate::core::quota::preserve_cached_gemini_group_if_missing(&mut snap, acc.quota.as_ref());
    // 若本次数据面探针因网络抖动/限流返回 Unknown（ban_probe_status 为 None），保留上次探针状态；
    // 且若上次已确认 TOS 封禁，对齐 Antigravity Tools 绝不允许被控制面 200 反向洗白。
    if let Some(ref old) = acc.quota {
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
    store.upsert_account(&acc)?;
    store.save_quota_snapshot(&acc.id, &snap)?;

    let tier = snap.subscription_tier.as_deref().unwrap_or("UNKNOWN");
    if was_banned && !snap.has_ide_issue() && snap.ban_probe_status.as_deref() == Some("ok") {
        return Ok(format!(
            "{} 解封复检通过，已恢复可用 [{tier}]（{} 模型）",
            acc.email,
            snap.models.len()
        ));
    }
    if snap.has_ide_issue() {
        let badge = snap.short_issue_badge().unwrap_or("受限");
        let summary = snap.issue_summary().unwrap_or_else(|| badge.to_string());
        let url_hint = snap
            .validation_url
            .as_deref()
            .map(|u| {
                if snap.is_banned() {
                    format!(" | 申诉链接: {u}")
                } else {
                    format!(" | 验证链接: {u}")
                }
            })
            .unwrap_or_default();
        Ok(format!(
            "{} [{tier}] 异常 ({badge} · {summary})，经 {target_label} 完成查询{url_hint}",
            acc.email
        ))
    } else {
        Ok(format!(
            "{} [{tier}] 额度与数据面验封已刷新（{} 个模型 / {} 配额组，未封禁，经 {target_label}）",
            acc.email,
            snap.models.len(),
            snap.quota_groups.len()
        ))
    }
}

/// 后台定时错峰巡检调度器：
/// - 启动后等待 30 秒让代理桥接稳定，立即执行首轮过期补检；
/// - 之后每 60 秒扫描本地 `fetched_at` 与配额重置点，只串行刷新到期账号，每号随机错峰 8~18 秒。
fn spawn_quota_auto_refresh_loop(
    store: Store,
    bridge: BridgeManager,
    auto_rt: Arc<AutoSwitchRuntime>,
    evt_tx: Sender<BackendEvent>,
    pass_lock: Arc<Mutex<()>>,
    backoff: Arc<Mutex<HashMap<String, i64>>>,
    mut stop_rx: watch::Receiver<bool>,
) {
    tokio::spawn(async move {
        // 启动宽限 30 秒，避免与启动同步桥接争抢
        tokio::select! {
            _ = stop_rx.changed() => {
                if *stop_rx.borrow() {
                    return;
                }
            }
            _ = tokio::time::sleep(Duration::from_secs(30)) => {}
        }

        let mut tick = tokio::time::interval(Duration::from_secs(60));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = stop_rx.changed() => {
                    if *stop_rx.borrow() {
                        break;
                    }
                }
                _ = tick.tick() => {
                    run_staggered_quota_refresh_pass(
                        &store,
                        &bridge,
                        &auto_rt,
                        &evt_tx,
                        &pass_lock,
                        &backoff,
                        stop_rx.clone(),
                        false,
                    )
                    .await;
                }
            }
        }
    });
}

fn jitter_delay_secs(account_id: &str) -> u64 {
    let now_ms = chrono::Utc::now().timestamp_millis() as u64;
    let mut h: u64 = 14695981039346656037;
    for b in account_id.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(1099511628211);
    }
    8 + ((now_ms ^ h) % 11)
}

#[allow(clippy::too_many_arguments)]
async fn run_staggered_quota_refresh_pass(
    store: &Store,
    bridge: &BridgeManager,
    auto_rt: &Arc<AutoSwitchRuntime>,
    evt_tx: &Sender<BackendEvent>,
    pass_lock: &Arc<Mutex<()>>,
    backoff: &Arc<Mutex<HashMap<String, i64>>>,
    mut stop_rx: watch::Receiver<bool>,
    force_all: bool,
) {
    let Ok(_guard) = pass_lock.try_lock() else {
        if force_all {
            let _ = evt_tx
                .send(BackendEvent::ToastOk("后台巡检正在进行中，请稍候".into()))
                .await;
        }
        return;
    };

    let settings = store.load_settings().unwrap_or_default();
    if !force_all && !settings.quota_auto_refresh_enabled {
        return;
    }
    let accounts = store.list_accounts().unwrap_or_default();
    let proxies = store.list_proxies().unwrap_or_default();
    let now = chrono::Utc::now().timestamp();
    let backoff_snap = backoff.lock().await.clone();

    let due_ids = select_due_accounts_for_refresh(
        &accounts,
        &proxies,
        &settings,
        now,
        &backoff_snap,
        force_all,
    );
    if due_ids.is_empty() {
        if force_all {
            let _ = evt_tx
                .send(BackendEvent::ToastOk(
                    "无可巡检账号（已跳过禁用、封禁及异常出口）".into(),
                ))
                .await;
        }
        return;
    }

    if force_all {
        let _ = evt_tx
            .send(BackendEvent::ToastOk(format!(
                "已启动错峰巡检（{} 个账号，串行低频检测）",
                due_ids.len()
            )))
            .await;
    }

    let total = due_ids.len();
    let mut ok_cnt = 0usize;
    let mut fail_cnt = 0usize;
    let mut change_cnt = 0usize;

    for (idx, aid) in due_ids.into_iter().enumerate() {
        if *stop_rx.borrow() {
            break;
        }
        if !force_all {
            let cur_enabled = store
                .load_settings()
                .map(|s| s.quota_auto_refresh_enabled)
                .unwrap_or(true);
            if !cur_enabled {
                break;
            }
        }

        match refresh_single_quota_light_with_diff(store, bridge, &aid).await {
            Ok((email, proxy_id_opt, port_opt, alert_opt)) => {
                ok_cnt += 1;
                backoff.lock().await.remove(&aid);
                if let Some(alert) = alert_opt {
                    change_cnt += 1;
                    let _ = store.record_switch_event(
                        &aid,
                        &email,
                        "auto-check",
                        proxy_id_opt.as_deref(),
                        port_opt,
                        !alert.severe,
                        &alert.summary,
                    );
                    let evt = if alert.severe {
                        BackendEvent::ToastErr(format!("状态巡检：{}", alert.summary))
                    } else {
                        BackendEvent::ToastOk(format!("状态巡检：{}", alert.summary))
                    };
                    let _ = evt_tx.send(evt).await;
                }
                emit_state(store, bridge, auto_rt, evt_tx).await;
            }
            Err(_) => {
                fail_cnt += 1;
                // 单号失败静默退避 30 分钟，避免网络波动时反复重打
                let until = chrono::Utc::now().timestamp() + 1800;
                backoff.lock().await.insert(aid.clone(), until);
            }
        }

        if idx + 1 < total {
            let delay = if force_all {
                jitter_delay_secs(&aid).min(10).max(4)
            } else {
                jitter_delay_secs(&aid)
            };
            tokio::select! {
                _ = stop_rx.changed() => {
                    if *stop_rx.borrow() {
                        break;
                    }
                }
                _ = tokio::time::sleep(Duration::from_secs(delay)) => {}
            }
        }
    }

    if force_all {
        let summary = if change_cnt > 0 {
            format!("巡检完成：成功 {ok_cnt} / 失败 {fail_cnt}（发现 {change_cnt} 项状态变更）")
        } else {
            format!("巡检完成：成功 {ok_cnt} / 失败 {fail_cnt}，状态无异常变更")
        };
        let _ = evt_tx.send(BackendEvent::ToastOk(summary)).await;
    }
}

async fn refresh_single_quota_light_with_diff(
    store: &Store,
    bridge: &BridgeManager,
    account_id: &str,
) -> Result<(String, Option<String>, Option<u16>, Option<StatusChangeAlert>)> {
    let settings = store.load_settings()?;
    let mut acc = store
        .get_account(account_id)?
        .ok_or_else(|| anyhow!("账号不存在"))?;
    let (target, proxy_opt) = resolve_account_http_target(store, bridge, &settings, &acc).await?;

    let (fresh, refreshed) = match ensure_fresh_token_via_target(&acc.token, &target).await {
        Ok(pair) => pair,
        Err(e) => {
            if is_invalid_grant_error(&e) {
                let mut snap = acc.quota.clone().unwrap_or_default();
                snap.ineligible_reason_code = Some("AUTH_EXPIRED".into());
                snap.ineligible_reason_message = Some(
                    "OAuth Token 已过期或被撤销 (invalid_grant)，请点击「重新授权」恢复".into(),
                );
                snap.fetched_at = chrono::Utc::now().timestamp();
                acc.quota = Some(snap.clone());
                let _ = store.upsert_account(&acc);
                let _ = store.save_quota_snapshot(&acc.id, &snap);
                anyhow::bail!(
                    "授权已失效 (invalid_grant)：{} 的 Token 已过期或被撤销，请点「重新授权」恢复",
                    acc.email
                );
            }
            return Err(e);
        }
    };
    if refreshed {
        acc.token = fresh;
        if let Some(ref mut q) = acc.quota {
            q.clear_auth_expired();
        }
        store.upsert_account(&acc)?;
    }

    let old_quota = acc.quota.clone();
    let (mut snap, pid) = fetch_single_account_quota_light_via_target(
        &acc.token.access_token,
        acc.token.project_id.as_deref(),
        &target,
        &settings.hub_user_agent(),
    )
    .await?;

    crate::core::quota::preserve_tier_if_lca_missing(&mut snap, old_quota.as_ref());
    crate::core::quota::preserve_cached_gemini_group_if_missing(&mut snap, old_quota.as_ref());
    // 保留上次数据面探针状态与确认封禁标记（绝不被控制面 200 反向洗白）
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
    let alert = detect_account_status_change(&acc.email, old_quota.as_ref(), &snap);
    acc.quota = Some(snap.clone());
    store.upsert_account(&acc)?;
    store.save_quota_snapshot(&acc.id, &snap)?;

    let port_opt = match target {
        ProxyTarget::LocalPort(p) => Some(p),
        _ => None,
    };
    Ok((acc.email, proxy_opt.map(|p| p.id), port_opt, alert))
}

pub async fn probe_single_ban_inner(
    store: &Store,
    bridge: &BridgeManager,
    account_id: &str,
) -> Result<String> {
    let settings = store.load_settings()?;
    let mut acc = store
        .get_account(account_id)?
        .ok_or_else(|| anyhow::anyhow!("账号不存在"))?;
    let (target, _proxy_opt) = resolve_account_http_target(store, bridge, &settings, &acc).await?;
    let target_label = target.display_label();

    let (fresh, refreshed) = match ensure_fresh_token_via_target(&acc.token, &target).await {
        Ok(pair) => pair,
        Err(e) => {
            if is_invalid_grant_error(&e) {
                let mut snap = acc.quota.clone().unwrap_or_default();
                snap.ineligible_reason_code = Some("AUTH_EXPIRED".into());
                snap.ineligible_reason_message = Some(
                    "OAuth Token 已过期或被撤销 (invalid_grant)，请点击「重新授权」恢复".into(),
                );
                snap.fetched_at = chrono::Utc::now().timestamp();
                acc.quota = Some(snap.clone());
                let _ = store.upsert_account(&acc);
                let _ = store.save_quota_snapshot(&acc.id, &snap);
                anyhow::bail!(
                    "授权已失效 (invalid_grant)：{} 的 Token 已过期或被撤销，请点「重新授权」恢复",
                    acc.email
                );
            }
            return Err(e);
        }
    };
    if refreshed {
        acc.token = fresh;
        if let Some(ref mut q) = acc.quota {
            q.clear_auth_expired();
        }
        store.upsert_account(&acc)?;
    }

    let outcome = probe_single_account_ban_via_target(
        &acc.token.access_token,
        acc.token.project_id.as_deref(),
        &target,
        &settings.hub_user_agent(),
    )
    .await?;

    let mut snap = acc.quota.clone().unwrap_or_default();
    let now = chrono::Utc::now().timestamp();
    snap.ban_probe_at = Some(now);
    let was_banned = snap.is_banned();
    let msg = match outcome {
        BanProbeResult::NotBanned => {
            snap.ban_probe_status = Some("ok".into());
            if was_banned {
                snap.is_forbidden = false;
                snap.ide_ineligible = false;
                snap.validation_required = false;
                snap.validation_url = None;
                snap.ineligible_reason_code = None;
                snap.ineligible_reason_message = None;
                snap.forbidden_reason = None;
            }
            format!("{} 推理探活通过（未封禁，经 {target_label}）", acc.email)
        }
        BanProbeResult::ValidationRequired(url) => {
            snap.ban_probe_status = Some("validation".into());
            if was_banned {
                snap.is_forbidden = false;
                snap.forbidden_reason = None;
                snap.ineligible_reason_code = Some("VALIDATION_REQUIRED".into());
                snap.ineligible_reason_message = None;
                snap.validation_url = None;
            }
            snap.validation_required = true;
            snap.ide_ineligible = true;
            if snap.ineligible_reason_code.is_none() {
                snap.ineligible_reason_code = Some("VALIDATION_REQUIRED".into());
            }
            if url.is_some() {
                snap.validation_url = url;
            }
            format!("{} 需要身份验证 (verify-account)", acc.email)
        }
        BanProbeResult::Banned(info) => {
            let summary = format!("{}: {}", info.code, info.message);
            snap.ban_probe_status = Some("banned".into());
            snap.is_forbidden = true;
            snap.ide_ineligible = true;
            snap.validation_required = false;
            snap.ineligible_reason_code = Some(info.code);
            snap.ineligible_reason_message = Some(info.message);
            if info.appeal_url.is_some() {
                snap.validation_url = info.appeal_url;
            }
            snap.forbidden_reason = Some(info.raw_body);
            format!("{} 推理入口返回 403 TOS 封禁 ({summary})", acc.email)
        }
        BanProbeResult::Unknown(note) => {
            snap.ban_probe_status = Some("unknown".into());
            format!("{} 探活结果未知 ({note})", acc.email)
        }
    };
    acc.quota = Some(snap.clone());
    store.upsert_account(&acc)?;
    store.save_quota_snapshot(&acc.id, &snap)?;
    Ok(msg)
}

pub async fn open_account_browser_inner(
    store: &Store,
    bridge: &BridgeManager,
    account_id: &str,
    url: Option<&str>,
) -> Result<String> {
    let settings = store.load_settings()?;
    let acc = store
        .get_account(account_id)?
        .ok_or_else(|| anyhow!("账号不存在"))?;
    let (http_target, proxy_opt) =
        resolve_account_http_target(store, bridge, &settings, &acc).await?;
    let browser_target = if proxy_opt.is_some() {
        http_target.clone()
    } else if !settings.default_local_hop.trim().is_empty()
        && crate::bridge::check_local_port_open("127.0.0.1", settings.ide_router_port, 120)
            .await
            .is_some()
    {
        ProxyTarget::LocalPort(settings.ide_router_port)
    } else {
        http_target.clone()
    };
    let outcome = launch_account_browser_for_target(
        store,
        &settings,
        &acc,
        proxy_opt.as_ref(),
        &browser_target,
        url,
        None,
    )?;
    let action = if outcome.reused_running {
        "已复用运行中窗口"
    } else if outcome.created_profile {
        "已自动创建并拉起独立窗口"
    } else {
        "已拉起隔离窗口"
    };
    let route_desc = if let Some(ref proxy) = proxy_opt {
        format!("127.0.0.1:{} ({})", outcome.local_port, proxy.name)
    } else {
        http_target.display_label()
    };
    Ok(format!("{action} {} -> {route_desc}", acc.email))
}

/// 优先选择可用的本地 HTTP 代理供下载组件或可选 `cloudflared` 隧道出站复用。
async fn resolve_preferred_tunnel_http_proxy(
    store: &Store,
    settings: &AppSettings,
) -> Option<String> {
    let hop = settings.default_local_hop.trim();
    if !hop.is_empty() {
        let probe = probe_hop_status(hop).await;
        if probe.online {
            return Some(if hop.contains("://") {
                hop.to_string()
            } else {
                format!("http://{hop}")
            });
        }
    }
    if let Ok(proxies) = store.list_proxies() {
        for p in proxies {
            if p.enabled && p.hk_redirected != Some(true) {
                let port = p.effective_port();
                if crate::bridge::check_local_port_open("127.0.0.1", port, 150)
                    .await
                    .is_some()
                {
                    return Some(format!("http://127.0.0.1:{port}"));
                }
            }
        }
    }
    None
}

/// 为指定账号经专属出口（或关闭代理出口时的前置代理/直连，含 Google TLS 连通预检）拉起预挂载 Gemini Bridge 扩展的隔离 Camoufox 直达 `gemini.google.com/app`。
pub async fn open_account_gemini_bridge_web_inner(
    store: &Store,
    bridge: &BridgeManager,
    account_id: &str,
) -> Result<String> {
    let settings = store.load_settings()?;
    let addon_dir = detect_firefox_addon_dir(store.data_dir()).ok_or_else(|| {
        anyhow!("未检测到 Gemini Bridge Firefox 隔离扩展（dist/firefox），请先在「Web 桥接」页点击一键安装/修复")
    })?;
    let acc = store
        .get_account(account_id)?
        .ok_or_else(|| anyhow!("账号不存在"))?;
    let (http_target, proxy_opt) =
        resolve_account_http_target(store, bridge, &settings, &acc).await?;

    // 预检出站目标到 Google API 的真实 TLS 可达性，防止打开黑洞窗口触发重连异常
    if let Err(e) =
        preflight_google_api_for_target(&http_target, DEFAULT_PREFLIGHT_TIMEOUT_SECS).await
    {
        if let Some(ref proxy) = proxy_opt {
            let port = proxy.effective_port();
            let now = chrono::Utc::now().timestamp();
            let err_msg = format!("出口预检失败: {e}");
            let _ = store.update_proxy_probe(&ProbeResult {
                proxy_id: proxy.id.clone(),
                local_port: port,
                ok: false,
                egress_ip: proxy.last_egress_ip.clone(),
                latency_ms: None,
                hk_redirected: proxy.hk_redirected,
                google_oauth_ok: false,
                socks5_ok: None,
                detail: err_msg,
                checked_at: now,
            });
            anyhow::bail!(
                "已拦截打开隔离窗口：账号 {} 绑定的出口「{}」(127.0.0.1:{port}) 无法完成 Google TLS 握手（{e}）。请更换节点或改绑健康出口后再打开，以免触发 Google 异常会话风控",
                acc.email,
                proxy.name
            );
        }
        anyhow::bail!(
            "已拦截打开隔离窗口：当前出站链路（{}）无法完成 Google TLS 握手（{e}）。请检查前置代理或本机网络状态后重试",
            http_target.display_label()
        );
    }

    let browser_target = if proxy_opt.is_some() {
        http_target.clone()
    } else if !settings.default_local_hop.trim().is_empty()
        && crate::bridge::check_local_port_open("127.0.0.1", settings.ide_router_port, 120)
            .await
            .is_some()
    {
        ProxyTarget::LocalPort(settings.ide_router_port)
    } else {
        http_target.clone()
    };

    let outcome = launch_account_browser_for_target(
        store,
        &settings,
        &acc,
        proxy_opt.as_ref(),
        &browser_target,
        Some(GEMINI_WEB_APP_URL),
        Some(std::slice::from_ref(&addon_dir)),
    )?;
    let action = if outcome.reused_running {
        "已在运行中隔离窗口新开 Gemini 标签页"
    } else if outcome.created_profile {
        "已初始化独立指纹 Profile、挂载 Bridge 扩展并拉起隔离窗口"
    } else {
        "已挂载 Bridge 扩展并拉起同出口隔离窗口"
    };
    let route_desc = if let Some(ref proxy) = proxy_opt {
        format!("127.0.0.1:{} ({})", outcome.local_port, proxy.name)
    } else {
        http_target.display_label()
    };
    Ok(format!("{action}：{} -> {route_desc}", acc.email))
}

/// 一键过验证闭环：先经专属桥接刷新最新未过期 `validation_url`，再拉起同出口 Camoufox 打开。
pub async fn verify_account_in_browser_inner(
    store: &Store,
    bridge: &BridgeManager,
    account_id: &str,
) -> Result<String> {
    let refresh_msg = refresh_single_quota_inner(store, bridge, account_id).await?;
    let acc = store
        .get_account(account_id)?
        .ok_or_else(|| anyhow!("账号不存在"))?;
    let snap = acc.quota.as_ref();
    let fresh_url = snap
        .and_then(|q| q.validation_url.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    if let Some(url) = fresh_url {
        let open_msg = open_account_browser_inner(store, bridge, account_id, Some(&url)).await?;
        Ok(format!("已刷取最新验证链接并打开浏览器：{open_msg}"))
    } else if snap.map(|q| !q.has_ide_issue()).unwrap_or(false) {
        Ok(format!("{} 刷新后已恢复健康，无需验证", acc.email))
    } else {
        Ok(format!("刷新完成但未返回验证链接：{refresh_msg}"))
    }
}

/// 纯 Refresh Token 直录：经所选代理端口（或关闭代理出口时的前置代理/直连）自动换票、反查邮箱并刷新首轮配额。
pub async fn import_refresh_token_via_proxy_inner(
    store: &Store,
    bridge: &BridgeManager,
    proxy_id: &str,
    raw_input: &str,
    evt_tx: Option<&Sender<BackendEvent>>,
) -> Result<String> {
    let settings = store.load_settings().unwrap_or_default();
    let rt = extract_refresh_token_input(raw_input)?;

    let (target, proxy_opt, route_label) =
        if settings.proxy_egress_enabled || !proxy_id.trim().is_empty() {
            let proxy = store
                .get_proxy(proxy_id)?
                .ok_or_else(|| anyhow!("所选出口代理不存在"))?;
            if !proxy.enabled {
                anyhow::bail!("所选出口 {} 已被禁用", proxy.name);
            }
            if proxy.hk_redirected == Some(true) {
                anyhow::bail!("所选出口 {} 已送中，禁止用于凭证导入", proxy.name);
            }
            let port = ensure_or_reuse_proxy_port(bridge, &proxy).await?;
            let label = format!("127.0.0.1:{port} ({})", proxy.name);
            (ProxyTarget::LocalPort(port), Some(proxy), label)
        } else {
            let t = ProxyTarget::from_hop_setting(&settings.default_local_hop);
            let label = t.display_label();
            (t, None, label)
        };

    if let Some(tx) = evt_tx {
        let _ = tx
            .send(BackendEvent::OAuthProgress(format!(
                "正在经 {route_label} 验证 refresh_token 并换取令牌..."
            )))
            .await;
    }

    let seed = OAuthToken {
        access_token: String::new(),
        refresh_token: rt,
        expiry_timestamp: 0,
        id_token: None,
        project_id: None,
        oauth_client_key: None,
    };
    let fresh = refresh_access_token_via_target(&seed, &target).await?;

    if let Some(tx) = evt_tx {
        let _ = tx
            .send(BackendEvent::OAuthProgress(format!(
                "令牌有效，正在经 {route_label} 自动识别邮箱与档位..."
            )))
            .await;
    }
    let userinfo = fetch_userinfo_via_target(&fresh.access_token, &target).await?;
    let now = chrono::Utc::now().timestamp();
    let bound_pid = proxy_opt.as_ref().map(|p| p.id.clone());

    let acc_id = if let Some(mut existing) = store.find_account_by_email(&userinfo.email)? {
        existing.token = fresh;
        existing.name = userinfo.display_name().or(existing.name);
        if bound_pid.is_some() {
            existing.bound_proxy_id = bound_pid.clone();
        }
        if let Some(ref mut q) = existing.quota {
            q.clear_auth_expired();
        }
        existing.disabled = false;
        existing.disabled_reason = None;
        store.upsert_account(&existing)?;
        if let Some(ref q) = existing.quota {
            let _ = store.save_quota_snapshot(&existing.id, q);
        }
        existing.id
    } else {
        let id = uuid::Uuid::new_v4().to_string();
        let rec = AccountRecord {
            id: id.clone(),
            email: userinfo.email.clone(),
            name: userinfo.display_name(),
            token: fresh,
            bound_proxy_id: bound_pid,
            browser_profile_dir: None,
            device_profile: DeviceProfile::generate(),
            quota: None,
            disabled: false,
            disabled_reason: None,
            created_at: now,
            last_used_at: None,
            notes: String::new(),
            cli_alias: String::new(),
            starred: false,
        };
        store.upsert_account(&rec)?;
        id
    };

    // 顺手拉一次额度与档位，失败也不阻断导入成功
    let tier_note = match refresh_single_quota_inner(store, bridge, &acc_id).await {
        Ok(_) => store
            .get_account(&acc_id)
            .ok()
            .flatten()
            .map(|a| format!(" [{}]", a.tier_label()))
            .unwrap_or_default(),
        Err(_) => String::new(),
    };

    let suffix = proxy_opt
        .as_ref()
        .map(|p| p.name.clone())
        .unwrap_or(route_label);
    Ok(format!("{}{tier_note} ({suffix})", userinfo.email))
}

async fn run_oauth_task(
    store: &Store,
    bridge: &BridgeManager,
    proxy_id: &str,
    client_key: Option<&str>,
    evt_tx: &Sender<BackendEvent>,
    cancel_slot: &Arc<tokio::sync::Mutex<Option<watch::Sender<bool>>>>,
    profile_slot: &Arc<tokio::sync::Mutex<Option<PathBuf>>>,
) -> Result<String> {
    let settings = store.load_settings().unwrap_or_default();

    // 1. 解析 OAuth 出站目标：开启代理出口时校验所选节点并拉起桥接；关闭代理出口时直接走前置代理/直连
    let (target, proxy_opt, local_port, route_label) =
        if settings.proxy_egress_enabled || !proxy_id.trim().is_empty() {
            let proxy = store
                .get_proxy(proxy_id)?
                .ok_or_else(|| anyhow::anyhow!("所选出口代理不存在"))?;
            if !proxy.enabled {
                anyhow::bail!("所选出口 {} 已被禁用", proxy.name);
            }
            if proxy.hk_redirected == Some(true) {
                anyhow::bail!("所选出口 {} 已送中，禁止用于 OAuth 授权", proxy.name);
            }
            let port = bridge.ensure_node_running(&proxy).await?;
            let label = format!("127.0.0.1:{port} ({})", proxy.name);
            (ProxyTarget::LocalPort(port), Some(proxy), port, label)
        } else {
            let t = ProxyTarget::from_hop_setting(&settings.default_local_hop);
            let label = t.display_label();
            (t, None, 0u16, label)
        };

    // 2. 启动双栈回调服务
    let flow = prepare_oauth_flow(client_key).await?;
    let auth_url = flow.auth_url.clone();
    let redirect_uri = flow.redirect_uri.clone();
    let resolved_client_key = flow.client_key;

    {
        let mut guard = cancel_slot.lock().await;
        if let Some(prev) = guard.take() {
            let _ = prev.send(true);
        }
        *guard = Some(flow.cancel_tx.clone());
    }

    let _ = evt_tx
        .send(BackendEvent::OAuthReady {
            proxy_id: proxy_opt
                .as_ref()
                .map(|p| p.id.clone())
                .unwrap_or_default(),
            local_port,
            auth_url,
        })
        .await;

    let code = flow.wait_for_code().await?;
    let _ = evt_tx
        .send(BackendEvent::OAuthProgress(format!(
            "已收到授权码，正在经 {route_label} 换取令牌..."
        )))
        .await;

    let token = exchange_code_via_target(&code, &redirect_uri, Some(resolved_client_key), &target).await?;
    let _ = evt_tx
        .send(BackendEvent::OAuthProgress(format!(
            "令牌换取成功，正在经 {route_label} 拉取账号信息..."
        )))
        .await;

    let userinfo = fetch_userinfo_via_target(&token.access_token, &target).await?;
    let now = chrono::Utc::now().timestamp();
    let oauth_profile = profile_slot
        .lock()
        .await
        .take()
        .map(|p| p.display().to_string());
    let bound_pid = proxy_opt.as_ref().map(|p| p.id.clone());

    if let Some(mut existing) = store.find_account_by_email(&userinfo.email)? {
        existing.token = token;
        existing.name = userinfo.display_name().or(existing.name);
        if existing.bound_proxy_id.is_none() && bound_pid.is_some() {
            existing.bound_proxy_id = bound_pid;
        }
        if existing.browser_profile_dir.is_none() {
            existing.browser_profile_dir = oauth_profile;
        }
        if let Some(ref mut q) = existing.quota {
            q.clear_auth_expired();
        }
        existing.disabled = false;
        existing.disabled_reason = None;
        store.upsert_account(&existing)?;
        if let Some(ref q) = existing.quota {
            let _ = store.save_quota_snapshot(&existing.id, q);
        }
        // 重新授权成功后顺手刷新一次最新额度，失败不阻断授权结果
        let _ = refresh_single_quota_inner(store, bridge, &existing.id).await;
        Ok(existing.email)
    } else {
        let rec = AccountRecord {
            id: uuid::Uuid::new_v4().to_string(),
            email: userinfo.email.clone(),
            name: userinfo.display_name(),
            token,
            bound_proxy_id: bound_pid,
            browser_profile_dir: oauth_profile,
            device_profile: DeviceProfile::generate(),
            quota: None,
            disabled: false,
            disabled_reason: None,
            created_at: now,
            last_used_at: None,
            notes: String::new(),
            cli_alias: String::new(),
            starred: false,
        };
        store.upsert_account(&rec)?;
        Ok(rec.email)
    }
}

/// 解析当前应被改绑的活跃账号（优先显式 account_id，其次系统 Keyring 当前登录账号，兜底首个启用账号）。
fn resolve_active_account_for_egress(
    store: &Store,
    settings: &AppSettings,
    accounts: &[AccountRecord],
    explicit_account_id: Option<&str>,
) -> Option<AccountRecord> {
    if let Some(aid) = explicit_account_id.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(acc) = accounts.iter().find(|a| a.id == aid) {
            return Some(acc.clone());
        }
    }
    let (active_email, _) =
        crate::core::switcher::detect_active_system_state_with_store(Some(store), settings);
    if let Some(email) = active_email {
        if let Some(acc) = accounts
            .iter()
            .find(|a| !a.disabled && a.email.eq_ignore_ascii_case(&email))
        {
            return Some(acc.clone());
        }
    }
    accounts.iter().find(|a| !a.disabled).cloned()
}

/// 纯函数判断是否需要主动弹出「选择账号出口节点」窗口（绝不在已绑定正常家宽时多余打扰）：
/// - `strict_only_broken = true`：仅在未绑出口或绑定节点停用/送中（会导致断网）时提示；
/// - `strict_only_broken = false`：额外检测「当前账号绑的是订阅中转节点或与全局前置同名，而池中有可用手动家宽」。
fn evaluate_account_egress_prompt(
    settings: &AppSettings,
    active_acc: Option<&AccountRecord>,
    proxies: &[ProxyNode],
    strict_only_broken: bool,
) -> Option<String> {
    if !settings.proxy_egress_enabled {
        return None;
    }
    let acc = active_acc?;
    if acc.disabled {
        return None;
    }
    let healthy_any = proxies.iter().any(|p| p.hk_redirected != Some(true));
    if !healthy_any {
        return None;
    }

    let bound = acc
        .bound_proxy_id
        .as_deref()
        .and_then(|pid| proxies.iter().find(|p| p.id == pid));

    match bound {
        None => Some(format!(
            "当前账号 {} 尚未绑定出口节点，请直接选择要走的代理节点：",
            acc.email
        )),
        Some(p) if !p.enabled || p.hk_redirected == Some(true) => {
            let has_other = proxies
                .iter()
                .any(|cand| cand.id != p.id && cand.hk_redirected != Some(true));
            if has_other {
                Some(format!(
                    "当前账号绑定的出口「{}」已停用或送中，请改选其他可用节点：",
                    p.name
                ))
            } else {
                None
            }
        }
        Some(p) => {
            if strict_only_broken {
                return None;
            }
            let same_as_hop = settings.has_mihomo_hop()
                && !settings.mihomo_hop_node_name.trim().is_empty()
                && p.name.trim() == settings.mihomo_hop_node_name.trim();
            if p.is_mihomo() || same_as_hop {
                let manual_count = proxies
                    .iter()
                    .filter(|cand| {
                        cand.id != p.id
                            && !cand.is_mihomo()
                            && cand.hk_redirected != Some(true)
                    })
                    .count();
                if manual_count > 0 {
                    if same_as_hop {
                        return Some(format!(
                            "当前账号绑定的是「{}」（与全局前置重复，未走家宽），可直接切换至你的 {manual_count} 个家宽节点：",
                            p.name
                        ));
                    }
                    return Some(format!(
                        "当前账号走的是订阅节点「{}」，代理池中有 {manual_count} 个手动家宽节点可直接切换：",
                        p.name
                    ));
                }
            }
            None
        }
    }
}

/// 读取当前持久化状态并判断是否需要弹窗引导切换账号出口。
fn detect_account_egress_prompt_reason(
    store: &Store,
    settings: &AppSettings,
    strict_only_broken: bool,
) -> Option<String> {
    if !settings.proxy_egress_enabled {
        return None;
    }
    let proxies = store.list_proxies().ok()?;
    let accounts = store.list_accounts().ok()?;
    let active_acc = resolve_active_account_for_egress(store, settings, &accounts, None);
    evaluate_account_egress_prompt(settings, active_acc.as_ref(), &proxies, strict_only_broken)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_req(first_line: &str, headers: &[(&str, &str)], body: &str) -> ParsedHttpRequest {
        ParsedHttpRequest {
            first_line: first_line.to_string(),
            headers: headers
                .iter()
                .map(|(k, v)| (k.to_ascii_lowercase(), (*v).to_string()))
                .collect(),
            body: body.to_string(),
        }
    }

    #[test]
    fn control_api_rejects_csrf_rebinding_missing_token_and_non_json() {
        let tok = "abcdef0123456789abcdef0123456789";

        // 1. 缺失或错误 Token -> 401
        let r_no_tok = mk_req("POST /api/ide/launch HTTP/1.1", &[("Host", "127.0.0.1:18920")], "");
        assert_eq!(
            validate_control_request(&r_no_tok, 18920, tok, true).unwrap_err().0,
            "401 Unauthorized"
        );

        // 2. 跨站 Origin -> 403
        let r_origin = mk_req(
            "POST /api/ide/launch HTTP/1.1",
            &[
                ("Host", "127.0.0.1:18920"),
                ("Origin", "https://evil.example"),
                ("X-Agy-Token", tok),
            ],
            "",
        );
        assert_eq!(
            validate_control_request(&r_origin, 18920, tok, true).unwrap_err().0,
            "403 Forbidden"
        );

        // 3. DNS Rebinding 非 loopback Host -> 403
        let r_host = mk_req(
            "GET /api/ide/status HTTP/1.1",
            &[("Host", "rebind.evil.example:18920"), ("X-Agy-Token", tok)],
            "",
        );
        assert_eq!(
            validate_control_request(&r_host, 18920, tok, true).unwrap_err().0,
            "403 Forbidden"
        );

        // 4. text/plain POST 简单请求 -> 415
        let r_plain = mk_req(
            "POST /api/ide/launch HTTP/1.1",
            &[
                ("Host", "127.0.0.1:18920"),
                ("X-Agy-Token", tok),
                ("Content-Type", "text/plain"),
            ],
            r#"{"args":["C:\\work"]}"#,
        );
        assert_eq!(
            validate_control_request(&r_plain, 18920, tok, true).unwrap_err().0,
            "415 Unsupported Media Type"
        );

        // 5. 合法请求放行
        let r_ok = mk_req(
            "POST /api/ide/launch HTTP/1.1",
            &[
                ("Host", "127.0.0.1:18920"),
                ("X-Agy-Token", tok),
                ("Content-Type", "application/json"),
            ],
            r#"{"args":["C:\\work"]}"#,
        );
        assert!(validate_control_request(&r_ok, 18920, tok, true).is_ok());
    }

    fn mk_proxy_for_egress_test(id: &str, name: &str, port: u16, source: &str) -> ProxyNode {
        ProxyNode {
            id: id.into(),
            name: name.into(),
            local_port: port,
            upstream_url: "socks5://127.0.0.1:1".into(),
            local_hop: None,
            prefer_ipv6_local_dns: false,
            nature: String::new(),
            enabled: true,
            bridge_mode: BridgeMode::Managed,
            external_port: None,
            country_code: None,
            isp: None,
            external_relay: None,
            source: source.into(),
            last_egress_ip: None,
            last_latency_ms: None,
            hk_redirected: Some(false),
            last_checked_at: None,
            last_error: None,
            notes: String::new(),
        }
    }

    fn mk_acc_for_egress_test(bound_proxy_id: Option<&str>) -> AccountRecord {
        AccountRecord {
            id: "acc-1".into(),
            email: "demo@gmail.com".into(),
            name: None,
            token: OAuthToken::default(),
            bound_proxy_id: bound_proxy_id.map(str::to_string),
            browser_profile_dir: None,
            device_profile: DeviceProfile::generate(),
            quota: None,
            disabled: false,
            disabled_reason: None,
            created_at: 0,
            last_used_at: None,
            notes: String::new(),
            cli_alias: String::new(),
            starred: false,
        }
    }

    #[test]
    fn account_egress_prompt_triggers_when_bound_to_hop_duplicate_or_unbound_and_stays_quiet_on_manual() {
        let mut settings = AppSettings::default();
        settings.proxy_egress_enabled = true;
        settings.mihomo_hop_sub_id = "sub-1".into();
        settings.mihomo_hop_node_name = "JP-软银".into();

        let proxies = vec![
            mk_proxy_for_egress_test("p-manual", "日本动态家宽", 10902, "manual"),
            mk_proxy_for_egress_test("p-mihomo", "JP-软银", 10904, "mihomo:sub-1:JP-软银"),
        ];

        // 1. 当前账号绑的是与全局前置同名的订阅节点，且池中有手动家宽 -> 应弹窗引导切家宽
        let acc_sub = mk_acc_for_egress_test(Some("p-mihomo"));
        let msg = evaluate_account_egress_prompt(&settings, Some(&acc_sub), &proxies, false)
            .expect("should prompt when bound to duplicate hop node");
        assert!(msg.contains("与全局前置重复"));

        // 后台静默接管模式（strict_only_broken=true）不应在已有可用节点时打扰
        assert!(evaluate_account_egress_prompt(&settings, Some(&acc_sub), &proxies, true).is_none());

        // 2. 当前账号未绑定出口 -> 无论主动还是后台均应弹窗
        let acc_unbound = mk_acc_for_egress_test(None);
        assert!(evaluate_account_egress_prompt(&settings, Some(&acc_unbound), &proxies, false).is_some());
        assert!(evaluate_account_egress_prompt(&settings, Some(&acc_unbound), &proxies, true).is_some());

        // 3. 当前账号已绑定正常手动家宽 -> 绝不多余弹窗
        let acc_manual = mk_acc_for_egress_test(Some("p-manual"));
        assert!(evaluate_account_egress_prompt(&settings, Some(&acc_manual), &proxies, false).is_none());

        // 4. 出口总开关关闭时 -> 不弹窗
        settings.proxy_egress_enabled = false;
        assert!(evaluate_account_egress_prompt(&settings, Some(&acc_sub), &proxies, false).is_none());
    }
}
