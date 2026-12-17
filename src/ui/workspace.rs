use std::collections::HashSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use gpui_kit::StatefulInteractiveElement as _;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::bridge::LocalProxyCandidate;
use crate::bridge::listener::{BridgeStatusSnapshot, IdeRouterSnapshot};
use crate::bridge::probe::ProxyTarget;
use crate::bridge::split::{
    RouteRuleTarget, add_domain_rule, is_core_protected_domain, normalize_custom_domain,
    remove_domain_rule,
};
use crate::core::autoswitch::{AutoSwitchCandidate, AutoSwitchStatus};
use crate::core::browser::{CamoufoxInstallProgress, normalize_profile_dir_key};
use crate::core::discovery::DetectedInstall;
use crate::core::acp_config::AcpConfigStatus;
use crate::core::gemini_bridge::{
    GeminiBridgeProbeReport, GeminiBridgeSnapshot, normalize_public_origin, validate_ssh_target,
};
use crate::core::mcp_config::McpConfigStatus;
use crate::core::models::{
    AccountRecord, AcpLiveSessionSnapshot, AcpSelfTestReport, AppSettings, AppUpdateInfo,
    AppUpdateProgress, BRIDGE_PORT_MAX, BRIDGE_PORT_MIN, BridgeMode, BrowserRegistrySummary,
    CamoufoxStatus, CliShimStatus, DEFAULT_GEMINI_BRIDGE_SSH_PORT,
    DEFAULT_GEMINI_BRIDGE_SSH_REMOTE_PORT, GeminiBridgeTunnelMode, HopStatus,
    MihomoStatusSnapshot, ProxyNode, SwitchEvent, SwitchTarget,
};
use crate::core::privacy;
use crate::core::process::{IdeRuntimeStatus, open_url_in_browser};
use crate::core::switcher::SwitchOptions;
use crate::daemon::{
    AccountEgressRebindScope, BackendCmd, BackendEvent, BackendHandle, FullStateSnapshot,
    NetworkPresetKind,
};
use crate::ui::assets::{CatalogIcon, lucide_icon};
use crate::ui::palette::Palette;
use crate::ui::tray::{self, TrayAction};
use crate::ui::widgets::{
    brand_logo, pill_btn_base, pill_track, raised_nav_btn, round_icon_btn_base, status_dot,
};
use crate::ui::{
    accounts_view, acp_view, dashboard_view, events_settings_view, gemini_bridge_view,
    ide_enhance_view, mcp_view, mihomo_view, modals, proxies_view, routing_view, theme, topology,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavTab {
    Dashboard,
    Accounts,
    Proxies,
    Mihomo,
    Routing,
    Mcp,
    Acp,
    GeminiBridge,
    IdeEnhance,
    Cli,
    Settings,
    Events,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsSection {
    General,
    Proxy,
    Browser,
    Sync,
    Security,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventsViewTab {
    Account,
    Proxy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProxyLogFilter {
    All,
    Account,
    Hop,
    Direct,
    Blocked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccountStatusFilter {
    All,
    Healthy,
    Unbound,
    Issue,
    Validation,
    Location,
    Banned,
    Disabled,
}

impl AccountStatusFilter {
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "全部状态",
            Self::Healthy => "可用健康",
            Self::Unbound => "待绑桥接",
            Self::Issue => "全部异常 / 受限",
            Self::Validation => "需验证",
            Self::Location => "地区受限（待改区）",
            Self::Banned => "TOS 封禁",
            Self::Disabled => "已停用",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::All => "全部",
            Self::Healthy => "可用健康",
            Self::Unbound => "待绑桥接",
            Self::Issue => "全部异常",
            Self::Validation => "需验证",
            Self::Location => "地区受限",
            Self::Banned => "TOS 封禁",
            Self::Disabled => "已停用",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccountModelFilter {
    All,
    /// 任意高级模型（Gemini 4 旗舰或 Claude）—— 一键排除 Free 与残血 Pro
    Advanced,
    /// Gemini 4 旗舰（Argon / Carbon / Neon，排除仅 Hydrogen）
    G4Flagship,
    G4Carbon,
    G4Neon,
    G4Argon,
    Claude,
    /// 无高级模型（仅 G4 Hydrogen / Flash / Free / 未开放）
    NoAdvanced,
}

impl AccountModelFilter {
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "全部模型",
            Self::Advanced => "含高级模型（G4 旗舰 / Claude）",
            Self::G4Flagship => "G4 旗舰（Carbon / Neon / Argon）",
            Self::G4Carbon => "G4 Carbon",
            Self::G4Neon => "G4 Neon",
            Self::G4Argon => "G4 Argon",
            Self::Claude => "Claude（Opus / Sonnet）",
            Self::NoAdvanced => "无高级模型（仅基础 / Free）",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::All => "全部",
            Self::Advanced => "高级模型",
            Self::G4Flagship => "G4 旗舰",
            Self::G4Carbon => "G4 Carbon",
            Self::G4Neon => "G4 Neon",
            Self::G4Argon => "G4 Argon",
            Self::Claude => "Claude",
            Self::NoAdvanced => "无高级模型",
        }
    }

    pub fn matches(self, caps: crate::ui::widgets::AccountModelCaps) -> bool {
        match self {
            Self::All => true,
            Self::Advanced => caps.has_advanced(),
            Self::G4Flagship => caps.has_g4_flagship(),
            Self::G4Carbon => caps.g4_carbon,
            Self::G4Neon => caps.g4_neon,
            Self::G4Argon => caps.g4_argon,
            Self::Claude => caps.claude,
            Self::NoAdvanced => !caps.has_advanced(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccountTierFilter {
    All,
    Ultra,
    Pro,
    Free,
}

impl AccountTierFilter {
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "全部等级",
            Self::Ultra => "Ultra",
            Self::Pro => "Pro",
            Self::Free => "Free",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::All => "全部",
            Self::Ultra => "Ultra",
            Self::Pro => "Pro",
            Self::Free => "Free",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccountFilterMenu {
    Model,
    Status,
    Tier,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccountViewMode {
    Grid,
    Table,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccountsSubTab {
    List,
    AutoRelay,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProxyFilter {
    All,
    Healthy,
    Bound,
    Crowded,
    Free,
    Risky,
}

/// 代理节点的真实负载拆分：区分「真正在用（健康可用）」与「历史总绑定（含已封禁/停用/异常）」。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProxyBindStats {
    /// 真正有效使用中的账号数（未停用，且无封禁 / 需验证 / 地区受限等异常）
    pub active: usize,
    /// 绑定到该节点的全部账号数
    pub total: usize,
    /// 其中已停用或 TOS 永久封禁、可一键解绑清理的失效账号数
    pub cleanable_dead: usize,
}

impl ProxyBindStats {
    pub fn inactive(self) -> usize {
        self.total.saturating_sub(self.active)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToastKind {
    Ok,
    Err,
}

#[derive(Clone, Debug)]
pub struct Toast {
    pub text: String,
    pub kind: ToastKind,
    pub created_at: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddAccountMode {
    OAuth,
    RefreshToken,
}

pub struct OAuthModalState {
    pub mode: AddAccountMode,
    pub selected_proxy_id: Option<String>,
    pub proxy_search_input: Entity<InputState>,
    pub proxy_search_query: String,
    pub _proxy_search_sub: Subscription,
    pub rt_input: Entity<InputState>,
    pub auth_url: Option<String>,
    pub local_port: Option<u16>,
    pub status_text: String,
    pub in_progress: bool,
    pub error: Option<String>,
    /// 若为已有账号重新授权，记录其 account_id / email / 原 oauth_client_key，自动复用原出口与隔离浏览器。
    pub reauth_account_id: Option<String>,
    pub reauth_email: Option<String>,
    pub reauth_client_key: Option<String>,
}

pub struct ImportModalState {
    pub path_input: Entity<InputState>,
    pub paste_input: Entity<InputState>,
    pub error: Option<String>,
}

/// 添加或编辑内嵌订阅（Mihomo / sing-box 共用）弹窗状态。
pub struct MihomoSubModalState {
    pub editing_sub_id: Option<String>,
    pub existing_masked_url: Option<String>,
    pub name_input: Entity<InputState>,
    pub url_input: Entity<InputState>,
    pub raw_input: Entity<InputState>,
    pub error: Option<String>,
}

/// 为 Mihomo 订阅内指定节点选择链式前置中转（`dialer-proxy`）弹窗状态。
pub struct MihomoDialerModalState {
    pub sub_id: String,
    pub node_name: String,
    pub search_input: Entity<InputState>,
    pub search_query: String,
    pub _search_sub: Subscription,
}

/// 居中弹窗：搜索并选择 1 个订阅节点作为「全局前置 (:11899)」替代本机 Clash。
pub struct MihomoHopPickerModalState {
    pub reason: Option<String>,
    pub enable_egress_after_pick: Option<bool>,
    pub search_input: Entity<InputState>,
    pub search_query: String,
    pub _search_sub: Subscription,
}

/// 居中弹窗：选择并切换当前/同源/全部账号的代理出口节点（手动家宽优先，支持一键均分与顺手清理重复中转）。
pub struct AccountEgressPickerModalState {
    pub reason: Option<String>,
    pub scope: AccountEgressRebindScope,
    pub cleanup_redundant_mihomo: bool,
    pub search_input: Entity<InputState>,
    pub search_query: String,
    pub _search_sub: Subscription,
}

/// 轻量账号凭据导出弹窗状态（单号导出 & 批量筛选导出共用）。
pub struct ExportModalState {
    pub account_ids: Vec<String>,
    pub title: String,
    pub format: crate::core::importer::ExportCredentialFormat,
}

pub struct AccountManageModalState {
    pub account_id: String,
    pub notes_input: Entity<InputState>,
    pub cli_alias_input: Entity<InputState>,
    pub profile_dir_input: Entity<InputState>,
    pub proxy_search_input: Entity<InputState>,
    pub proxy_search_query: String,
    pub _proxy_search_sub: Subscription,
}

/// 账号顺位双层点选编排弹窗状态（草稿态，点击「保存编排」后一次性生效）。
pub struct RelayOrderModalState {
    pub draft_order: Vec<String>,
    pub fallback_pool: bool,
    pub search_input: Entity<InputState>,
    pub search_query: String,
    pub tier_filter: String,
    pub model_filter: AccountModelFilter,
    pub model_menu_open: bool,
    pub _search_sub: Subscription,
}

pub struct ProxyModalState {
    pub editing_id: Option<String>,
    pub smart_input: Entity<InputState>,
    pub smart_hint: Option<(bool, String)>,
    pub auto_filled_name: Option<String>,
    pub scheme: crate::bridge::upstream::UpstreamScheme,
    pub host: Entity<InputState>,
    pub port: Entity<InputState>,
    pub username: Entity<InputState>,
    pub password: Entity<InputState>,
    pub name: Entity<InputState>,
    pub local_port: Entity<InputState>,
    pub external_port: Entity<InputState>,
    pub local_hop: Entity<InputState>,
    pub nature: Entity<InputState>,
    pub batch_text: Entity<InputState>,
    pub batch_mode: bool,
    pub bridge_mode: BridgeMode,
    pub prefer_ipv6_local_dns: bool,
    pub error: Option<String>,
    pub _smart_sub: Subscription,
}

pub struct SettingsFormState {
    pub default_local_hop: Entity<InputState>,
    pub browser_registry_path: Entity<InputState>,
    pub hub_version: Entity<InputState>,
    pub hub_cl: Entity<InputState>,
    pub agy_executable: Entity<InputState>,
    pub antigravity_classic_executable: Entity<InputState>,
    pub antigravity_ide_executable: Entity<InputState>,
    pub camoufox_executable: Entity<InputState>,
    pub browser_profiles_dir: Entity<InputState>,
    pub default_workspace_dir: Entity<InputState>,
    pub switch_cooldown_minutes: Entity<InputState>,
    pub ide_router_port: Entity<InputState>,
    pub auto_switch_cooldown_secs: Entity<InputState>,
    pub update_feed_url: Entity<InputState>,
    pub github_download_mirror: Entity<InputState>,
}

pub struct OnboardingModalState {
    pub default_local_hop: String,
    pub hop_input_synced: bool,
    pub create_local_proxy: bool,
    pub install_shortcut: bool,
    pub enable_autostart: bool,
    pub install_cli_shims: bool,
    pub enable_cli_statusline: bool,
    pub capture_keyring: bool,
}

pub struct Workspace {
    pub backend: Option<BackendHandle>,
    pub tab: NavTab,
    pub last_main_tab: NavTab,
    pub last_network_tab: NavTab,
    pub last_client_tab: NavTab,
    pub last_protocol_tab: NavTab,
    pub settings_section: SettingsSection,
    pub events_tab: EventsViewTab,
    pub proxy_log_filter: ProxyLogFilter,
    pub account_starred_only: bool,
    pub account_status_filter: AccountStatusFilter,
    pub account_model_filter: AccountModelFilter,
    pub account_tier_filter: AccountTierFilter,
    pub account_filter_menu: Option<AccountFilterMenu>,
    pub account_view_mode: AccountViewMode,
    pub accounts_sub_tab: AccountsSubTab,
    pub proxy_filter: ProxyFilter,
    pub proxy_filter_menu_open: bool,
    pub proxy_view_mode: AccountViewMode,
    pub routing_show_builtin: bool,
    pub expanded_proxy_bindings: HashSet<String>,
    pub search_input: Entity<InputState>,
    pub search_query: String,
    pub rule_domain_input: Entity<InputState>,
    pub rule_domain_draft: String,
    pub onboarding_hop_input: Entity<InputState>,
    pub gb_pairing_code_input: Entity<InputState>,
    pub gb_workspace_path_input: Entity<InputState>,
    pub mihomo_search_input: Entity<InputState>,
    pub mihomo_search_query: String,
    pub mihomo_selected_sub_id: Option<String>,
    pub mihomo_only_enabled: bool,
    pub mihomo_sort_by_delay: bool,
    pub last_mihomo_panel_refresh: Option<std::time::Instant>,
    pub mihomo_logs_expanded: bool,
    pub mihomo_delay_testing: bool,
    pub network_topology_expanded: bool,
    pub gb_named_origin_input: Entity<InputState>,
    pub gb_tunnel_token_input: Entity<InputState>,
    pub gb_custom_origin_input: Entity<InputState>,
    pub gb_ssh_target_input: Entity<InputState>,
    pub gb_ssh_port_input: Entity<InputState>,
    pub gb_ssh_remote_port_input: Entity<InputState>,
    pub gb_ssh_key_input: Entity<InputState>,
    pub gb_form_initialized: bool,
    pub gb_probe_report: Option<GeminiBridgeProbeReport>,
    pub gb_probing: bool,
    pub gb_templates_expanded: bool,
    pub gb_template_tab: usize,
    pub bundle_export_pass_input: Entity<InputState>,
    pub bundle_import_pass_input: Entity<InputState>,
    pub bundle_export_with_profiles: bool,
    pub bundle_import_replace: bool,
    pub bundle_import_sync_hop: bool,
    pub bundle_busy: bool,

    pub accounts: Vec<AccountRecord>,
    pub proxies: Vec<ProxyNode>,
    pub bridges: Vec<BridgeStatusSnapshot>,
    pub ide_router: IdeRouterSnapshot,
    pub auto_switch: AutoSwitchStatus,
    pub recommended_next: Option<AutoSwitchCandidate>,
    pub ide_shortcut_installed: bool,
    pub autostart_enabled: bool,
    pub cli_shims: CliShimStatus,
    pub cli_statusline: crate::core::cli_statusline::StatuslineConfigStatus,
    pub mcp_config: McpConfigStatus,
    pub mcp_snippet_tab: usize,
    pub mcp_order_expanded: bool,
    pub acp_config: AcpConfigStatus,
    pub acp_live_sessions: Vec<AcpLiveSessionSnapshot>,
    pub acp_self_test: Option<AcpSelfTestReport>,
    pub acp_self_testing: bool,
    pub acp_snippet_tab: usize,
    pub acp_order_expanded: bool,
    pub hop_status: HopStatus,
    pub browser_registry: BrowserRegistrySummary,
    pub camoufox: CamoufoxStatus,
    pub gemini_bridge: GeminiBridgeSnapshot,
    pub mihomo: MihomoStatusSnapshot,
    pub running_browser_profiles: HashSet<String>,
    pub existing_browser_profiles: HashSet<String>,
    pub camoufox_install: Option<CamoufoxInstallProgress>,
    pub detected_antigravity: DetectedInstall,
    pub detected_agy_cli: Option<String>,
    pub ide_runtime: IdeRuntimeStatus,
    pub detected_local_hops: Vec<LocalProxyCandidate>,
    pub events: Vec<SwitchEvent>,
    pub settings: AppSettings,
    pub active_keyring_email: Option<String>,
    pub active_agy_installation_id: Option<String>,

    pub refreshing_accounts: HashSet<String>,
    pub probing_proxies: HashSet<String>,
    pub switching_account: Option<String>,

    pub account_manage_modal: Option<AccountManageModalState>,
    pub relay_order_modal: Option<RelayOrderModalState>,
    pub onboarding_modal: Option<OnboardingModalState>,
    pub onboarding_auto_prompted: bool,
    pub relay_chain_expanded: bool,
    pub oauth_modal: Option<OAuthModalState>,
    pub import_modal: Option<ImportModalState>,
    pub export_modal: Option<ExportModalState>,
    pub mihomo_sub_modal: Option<MihomoSubModalState>,
    pub mihomo_dialer_modal: Option<MihomoDialerModalState>,
    pub mihomo_hop_picker_modal: Option<MihomoHopPickerModalState>,
    pub account_egress_picker_modal: Option<AccountEgressPickerModalState>,
    pub update_info: Option<AppUpdateInfo>,
    pub update_checking: bool,
    pub update_progress: Option<AppUpdateProgress>,
    pub update_modal_open: bool,
    pub proxy_modal: Option<ProxyModalState>,
    pub settings_form: SettingsFormState,
    pub toast: Option<Toast>,
    pub ban_probe_confirm_account_id: Option<String>,
    pub ide_switch_confirm: Option<(String, Instant)>,
    pub delete_proxy_confirm: Option<(String, Instant)>,
    pub delete_account_confirm: Option<(String, Instant)>,
    pub confirm_action: Option<(String, Instant)>,
    pub settings_form_initialized: bool,
    focus_handle: FocusHandle,

    _subs: Vec<Subscription>,
}

impl Workspace {
    pub fn new(
        backend: Option<BackendHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("搜索账号 / 节点"));
        let sub_search = cx.subscribe(&search_input, |this, state, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.search_query = state.read(cx).value().trim().to_ascii_lowercase();
                cx.notify();
            }
        });
        let rule_domain_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("输入域名检测或加入规则，如 aliyun.com、github.com、claude.ai")
        });
        let sub_rule = cx.subscribe(&rule_domain_input, |this, state, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.rule_domain_draft = state.read(cx).value().trim().to_string();
                cx.notify();
            }
        });
        let onboarding_hop_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("填端口号或地址，如 7890 / 127.0.0.1:10808（留空为直连）")
        });
        let gb_pairing_code_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("粘贴隔离浏览器 Gemini 网页弹出的首次配对码（配对后自动点亮灵动岛）")
        });
        let gb_workspace_path_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("输入允许 Gemini 受控读写的本地目录（如 ~/Code/my-demo），或点击右上角选择文件夹")
        });
        let mihomo_search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("搜索订阅节点（名称 / 地区 / 协议 / 服务器 / 前置）")
        });
        let sub_mihomo_search =
            cx.subscribe(&mihomo_search_input, |this, state, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.mihomo_search_query = state.read(cx).value().trim().to_ascii_lowercase();
                    cx.notify();
                }
            });
        let gb_named_origin_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("固定 HTTPS 域名，例如 https://bridge.example.com")
        });
        let gb_tunnel_token_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("粘贴 Cloudflare Zero Trust Tunnel Token（仅存本机，不回显明文）")
        });
        let gb_custom_origin_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("自建公网 HTTPS 域名，例如 https://mcp.example.com")
        });
        let gb_ssh_target_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("SSH 目标，如 my-vps 或 root@1.2.3.4")
        });
        let gb_ssh_port_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("22")
                .default_value(DEFAULT_GEMINI_BRIDGE_SSH_PORT.to_string())
        });
        let gb_ssh_remote_port_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("14764")
                .default_value(DEFAULT_GEMINI_BRIDGE_SSH_REMOTE_PORT.to_string())
        });
        let gb_ssh_key_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("可选私钥路径，如 ~/.ssh/id_ed25519（留空用系统默认）")
        });
        let bundle_export_pass_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("设置加密口令（至少 4 位，跨端导入时需输入同一口令）")
                .masked(true)
        });
        let bundle_import_pass_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("输入同步包解密口令")
                .masked(true)
        });
        let sub_onboarding_hop =
            cx.subscribe(&onboarding_hop_input, |this, state, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    if let Some(ref mut om) = this.onboarding_modal {
                        om.default_local_hop = state.read(cx).value().trim().to_string();
                        cx.notify();
                    }
                }
            });

        let settings = AppSettings::default();
        let settings_form = Self::build_settings_form(&settings, window, cx);

        let mut ws = Self {
            backend: backend.clone(),
            tab: NavTab::Dashboard,
            last_main_tab: NavTab::Dashboard,
            last_network_tab: NavTab::Proxies,
            last_client_tab: NavTab::IdeEnhance,
            last_protocol_tab: NavTab::Acp,
            settings_section: SettingsSection::General,
            events_tab: EventsViewTab::Account,
            proxy_log_filter: ProxyLogFilter::All,
            account_starred_only: false,
            account_status_filter: AccountStatusFilter::All,
            account_model_filter: AccountModelFilter::All,
            account_tier_filter: AccountTierFilter::All,
            account_filter_menu: None,
            account_view_mode: AccountViewMode::Grid,
            accounts_sub_tab: AccountsSubTab::List,
            proxy_filter: ProxyFilter::All,
            proxy_filter_menu_open: false,
            proxy_view_mode: AccountViewMode::Grid,
            routing_show_builtin: false,
            expanded_proxy_bindings: HashSet::new(),
            search_input,
            search_query: String::new(),
            rule_domain_input,
            rule_domain_draft: String::new(),
            onboarding_hop_input,
            gb_pairing_code_input,
            gb_workspace_path_input,
            mihomo_search_input,
            mihomo_search_query: String::new(),
            mihomo_selected_sub_id: None,
            mihomo_only_enabled: false,
            mihomo_sort_by_delay: true,
            last_mihomo_panel_refresh: None,
            mihomo_logs_expanded: false,
            mihomo_delay_testing: false,
            network_topology_expanded: false,
            gb_named_origin_input,
            gb_tunnel_token_input,
            gb_custom_origin_input,
            gb_ssh_target_input,
            gb_ssh_port_input,
            gb_ssh_remote_port_input,
            gb_ssh_key_input,
            gb_form_initialized: false,
            gb_probe_report: None,
            gb_probing: false,
            gb_templates_expanded: false,
            gb_template_tab: 0,
            bundle_export_pass_input,
            bundle_import_pass_input,
            bundle_export_with_profiles: false,
            bundle_import_replace: false,
            bundle_import_sync_hop: false,
            bundle_busy: false,
            accounts: Vec::new(),
            proxies: Vec::new(),
            bridges: Vec::new(),
            ide_router: IdeRouterSnapshot {
                port: settings.ide_router_port,
                ..Default::default()
            },
            auto_switch: AutoSwitchStatus::default(),
            recommended_next: None,
            ide_shortcut_installed: false,
            autostart_enabled: false,
            cli_shims: CliShimStatus::default(),
            cli_statusline: crate::core::cli_statusline::StatuslineConfigStatus::default(),
            mcp_config: McpConfigStatus::default(),
            mcp_snippet_tab: 0,
            mcp_order_expanded: false,
            acp_config: AcpConfigStatus::default(),
            acp_live_sessions: Vec::new(),
            acp_self_test: None,
            acp_self_testing: false,
            acp_snippet_tab: 0,
            acp_order_expanded: false,
            hop_status: HopStatus {
                addr: settings.default_local_hop.clone(),
                online: false,
                latency_ms: None,
                checked_at: 0,
            },
            browser_registry: BrowserRegistrySummary::default(),
            camoufox: CamoufoxStatus::default(),
            gemini_bridge: GeminiBridgeSnapshot::default(),
            mihomo: MihomoStatusSnapshot::default(),
            running_browser_profiles: HashSet::new(),
            existing_browser_profiles: HashSet::new(),
            camoufox_install: None,
            detected_antigravity: DetectedInstall::default(),
            detected_agy_cli: None,
            ide_runtime: IdeRuntimeStatus::default(),
            detected_local_hops: Vec::new(),
            events: Vec::new(),
            settings,
            active_keyring_email: None,
            active_agy_installation_id: None,
            refreshing_accounts: HashSet::new(),
            probing_proxies: HashSet::new(),
            switching_account: None,
            account_manage_modal: None,
            relay_order_modal: None,
            onboarding_modal: None,
            onboarding_auto_prompted: false,
            relay_chain_expanded: false,
            oauth_modal: None,
            import_modal: None,
            export_modal: None,
            mihomo_sub_modal: None,
            mihomo_dialer_modal: None,
            mihomo_hop_picker_modal: None,
            account_egress_picker_modal: None,
            update_info: None,
            update_checking: false,
            update_progress: None,
            update_modal_open: false,
            proxy_modal: None,
            settings_form,
            toast: None,
            ban_probe_confirm_account_id: None,
            ide_switch_confirm: None,
            delete_proxy_confirm: None,
            delete_account_confirm: None,
            confirm_action: None,
            settings_form_initialized: false,
            focus_handle: cx.focus_handle(),
            _subs: vec![sub_search, sub_rule, sub_onboarding_hop, sub_mihomo_search],
        };

        if let Some(handle) = backend {
            handle.send(BackendCmd::LoadAll);
            ws.spawn_event_pump(handle, window, cx);
        }
        ws.spawn_tray_pump(window, cx);
        ws
    }

    fn build_settings_form(
        s: &AppSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SettingsFormState {
        SettingsFormState {
            default_local_hop: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("127.0.0.1:10808（留空直连）")
                    .default_value(s.default_local_hop.clone())
            }),
            browser_registry_path: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("registry.json 路径（可选）")
                    .default_value(s.browser_registry_path.clone())
            }),
            hub_version: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("2.33.0")
                    .default_value(s.hub_version.clone())
            }),
            hub_cl: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("1023160026")
                    .default_value(s.hub_cl.clone())
            }),
            agy_executable: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(if cfg!(target_os = "macos") {
                        "自动探测 ~/.local/bin/agy 或 /opt/homebrew/bin/agy"
                    } else {
                        "自动探测 %LOCALAPPDATA%\\agy\\bin\\agy.exe"
                    })
                    .default_value(s.agy_executable.clone())
            }),
            antigravity_classic_executable: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(if cfg!(target_os = "macos") {
                        "自动探测 /Applications/Antigravity.app"
                    } else {
                        "自动探测 %LOCALAPPDATA%\\Programs\\antigravity\\Antigravity.exe"
                    })
                    .default_value(s.antigravity_classic_executable.clone())
            }),
            antigravity_ide_executable: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(if cfg!(target_os = "macos") {
                        "可选 /Applications/Antigravity IDE.app"
                    } else {
                        "可选 Antigravity IDE 路径"
                    })
                    .default_value(s.antigravity_ide_executable.clone())
            }),
            camoufox_executable: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(if cfg!(target_os = "macos") {
                        "留空自动探测 ~/.agy-route/camoufox/Camoufox.app"
                    } else {
                        "留空自动探测 %LOCALAPPDATA%\\camoufox\\...\\camoufox.exe"
                    })
                    .default_value(s.camoufox_executable.clone())
            }),
            browser_profiles_dir: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("留空默认落盘在数据目录 browser-profiles")
                    .default_value(s.browser_profiles_dir.clone())
            }),
            default_workspace_dir: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(if cfg!(target_os = "macos") {
                        "如 ~/Code（启动 agy 终端的默认目录）"
                    } else {
                        "如 E:\\projects（启动 agy 终端的默认目录）"
                    })
                    .default_value(s.default_workspace_dir.clone())
            }),
            switch_cooldown_minutes: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("30")
                    .default_value(s.switch_cooldown_minutes.to_string())
            }),
            ide_router_port: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("18921")
                    .default_value(s.ide_router_port.to_string())
            }),
            auto_switch_cooldown_secs: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("120")
                    .default_value(s.auto_switch_cooldown_secs.to_string())
            }),
            update_feed_url: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(crate::core::models::DEFAULT_UPDATE_FEED_URL)
                    .default_value(s.update_feed_url.clone())
            }),
            github_download_mirror: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("留空=自动（直连优先，慢/败自动切镜像）；或填 https://你的镜像/")
                    .default_value(s.github_download_mirror.clone())
            }),
        }
    }

    fn spawn_event_pump(
        &mut self,
        handle: BackendHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rx = handle.evt_rx.clone();
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(evt) = rx.recv().await {
                let updated = this.update_in(cx, |ws, window, cx| {
                    ws.handle_backend_event(evt, window, cx);
                });
                if updated.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn spawn_tray_pump(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            let mut ticks: u32 = 0;
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(160))
                    .await;
                ticks = ticks.wrapping_add(1);
                let actions = tray::try_recv();
                let res = this.update_in(cx, |ws, window, cx| {
                    if let Some(ref t) = ws.toast {
                        if t.created_at.elapsed() > Duration::from_secs(6) {
                            ws.toast = None;
                            cx.notify();
                        }
                    }
                    if let Some((_, at)) = ws.ide_switch_confirm {
                        if at.elapsed() > Duration::from_secs(5) {
                            ws.ide_switch_confirm = None;
                            cx.notify();
                        }
                    }
                    if let Some((_, at)) = ws.delete_proxy_confirm {
                        if at.elapsed() > Duration::from_secs(5) {
                            ws.delete_proxy_confirm = None;
                            cx.notify();
                        }
                    }
                    if let Some((_, at)) = ws.delete_account_confirm {
                        if at.elapsed() > Duration::from_secs(5) {
                            ws.delete_account_confirm = None;
                            cx.notify();
                        }
                    }
                    // 每 ~2.5s 做一次纯本机桥接遥测刷新（0 外网请求，实时显示连接数/字节/最近命中域名与 hop/ACP 状态）
                    if ticks % 16 == 0
                        && matches!(
                            ws.tab,
                            NavTab::Dashboard
                                | NavTab::Proxies
                                | NavTab::Acp
                                | NavTab::GeminiBridge
                                | NavTab::Events
                        )
                        && ws.backend.is_some()
                    {
                        ws.send_cmd(BackendCmd::RefreshLiveTelemetry);
                    }
                    for action in actions {
                        match action {
                            TrayAction::ShowMainWindow => tray::show_window(window, cx),
                            TrayAction::LaunchIde => {
                                ws.send_cmd(BackendCmd::LaunchIdeWithActiveRoute);
                            }
                            TrayAction::Quit => {
                                if let Some(ref b) = ws.backend {
                                    b.send(BackendCmd::Shutdown);
                                }
                                cx.quit();
                            }
                        }
                    }
                });
                if res.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn handle_backend_event(
        &mut self,
        evt: BackendEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match evt {
            BackendEvent::StateLoaded(snap) => {
                self.apply_snapshot(*snap, window, cx);
            }
            BackendEvent::TelemetryUpdated {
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
            } => {
                self.bridges = bridges;
                self.ide_router = ide_router;
                self.auto_switch = auto_switch;
                self.hop_status = hop_status;
                self.browser_registry = browser_registry;
                self.ide_runtime = ide_runtime;
                self.running_browser_profiles = running_browser_profiles;
                self.acp_live_sessions = acp_live_sessions;
                self.gemini_bridge = gemini_bridge;
                self.mihomo = mihomo;
                self.sync_selected_mihomo_sub();
            }
            BackendEvent::AcpSelfTestDone(report) => {
                self.acp_self_testing = false;
                self.acp_self_test = Some(report);
            }
            BackendEvent::GeminiBridgeProbeDone(report) => {
                self.gb_probing = false;
                self.gb_probe_report = Some(report);
            }
            BackendEvent::CamoufoxInstallProgress(prog) => {
                if prog.active {
                    self.camoufox_install = Some(prog);
                } else {
                    self.camoufox_install = None;
                }
            }
            BackendEvent::ProxyProbed(res) => {
                self.probing_proxies.remove(&res.proxy_id);
                if res.ok {
                    self.set_toast(ToastKind::Ok, res.detail);
                } else {
                    self.set_toast(ToastKind::Err, res.detail);
                }
            }
            BackendEvent::OAuthReady {
                proxy_id,
                local_port,
                auth_url,
            } => {
                let via = self.egress_fallback_label();
                if let Some(m) = self.oauth_modal.as_mut() {
                    if !proxy_id.is_empty() {
                        m.selected_proxy_id = Some(proxy_id);
                    }
                    m.local_port = (local_port > 0).then_some(local_port);
                    m.auth_url = Some(auth_url);
                    m.status_text = if local_port > 0 {
                        format!(
                            "本地回环回调已就绪，换码将强制走专属端口 127.0.0.1:{local_port}。请在对应出口浏览器打开链接完成授权。"
                        )
                    } else {
                        format!(
                            "本地回环回调已就绪，换码将经 {via} 执行（代理出口已关闭）。请在浏览器打开链接完成授权。"
                        )
                    };
                    m.in_progress = true;
                    m.error = None;
                }
            }
            BackendEvent::OAuthProgress(msg) => {
                if let Some(m) = self.oauth_modal.as_mut() {
                    m.status_text = msg;
                }
            }
            BackendEvent::OAuthFinished(res) => match res {
                Ok(email) => {
                    self.oauth_modal = None;
                    let msg = if self.settings.proxy_egress_enabled {
                        format!("账号添加成功并已绑定出口：{email}")
                    } else {
                        format!("账号添加成功：{email}")
                    };
                    self.set_toast(ToastKind::Ok, msg);
                }
                Err(err) => {
                    if let Some(m) = self.oauth_modal.as_mut() {
                        m.in_progress = false;
                        m.error = Some(err.clone());
                    }
                    self.set_toast(ToastKind::Err, err);
                }
            },
            BackendEvent::SwitchCompleted(res) => {
                self.switching_account = None;
                match res {
                    Ok(out) => {
                        let port_label = if out.local_port > 0 {
                            if let Some(rp) = out.ide_router_port {
                                format!(
                                    "动态路由 127.0.0.1:{rp} -> {} :{}",
                                    out.proxy_name, out.local_port
                                )
                            } else {
                                format!("127.0.0.1:{}", out.local_port)
                            }
                        } else if let Some(rp) = out.ide_router_port {
                            format!("前置分流 127.0.0.1:{rp} -> {}", out.proxy_name)
                        } else {
                            out.proxy_name.clone()
                        };
                        let mut text = format!(
                            "已切换 {} -> {} ({port_label})",
                            out.target.as_str(),
                            out.email
                        );
                        if out.launched {
                            text.push_str(if out.local_port > 0 {
                                "，已通过独立路由启动"
                            } else {
                                "，已启动客户端"
                            });
                        }
                        if let Some(w) = out.warning {
                            text.push_str(&format!(" · 注意: {w}"));
                        }
                        self.set_toast(ToastKind::Ok, text);
                    }
                    Err(e) => self.set_toast(ToastKind::Err, e),
                }
            }
            BackendEvent::ToastOk(msg) => {
                self.refreshing_accounts.clear();
                self.set_toast(ToastKind::Ok, msg);
            }
            BackendEvent::ToastErr(msg) => {
                self.refreshing_accounts.clear();
                self.set_toast(ToastKind::Err, msg);
            }
            BackendEvent::SyncBundleFinished => {
                self.bundle_busy = false;
            }
            BackendEvent::ShowMainWindow => {
                tray::show_window(window, cx);
            }
            BackendEvent::PromptPickMihomoHop {
                reason,
                enable_egress_after_pick,
            } => {
                self.open_mihomo_hop_picker_modal(
                    Some(reason),
                    enable_egress_after_pick,
                    window,
                    cx,
                );
            }
            BackendEvent::PromptPickAccountEgress { reason } => {
                self.open_account_egress_picker_modal(Some(reason), window, cx);
            }
            BackendEvent::UpdateChecked(res, manual) => {
                self.update_checking = false;
                if let Ok(info) = res {
                    let has_new = info.has_update;
                    self.update_info = Some(info);
                    if manual && has_new {
                        self.update_modal_open = true;
                    }
                }
            }
            BackendEvent::UpdateProgress(prog) => {
                self.update_progress = Some(prog);
            }
            BackendEvent::RequestAppExit => {
                self.send_cmd(BackendCmd::Shutdown);
                cx.quit();
            }
            BackendEvent::MihomoDelayTestFinished => {
                self.mihomo_delay_testing = false;
            }
        }
        cx.notify();
    }

    pub fn apply_snapshot(
        &mut self,
        snap: FullStateSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let theme_changed = self.settings.theme != snap.settings.theme;
        let path_or_hop_changed = self.settings.antigravity_classic_executable
            != snap.settings.antigravity_classic_executable
            || self.settings.camoufox_executable != snap.settings.camoufox_executable
            || self.settings.default_local_hop != snap.settings.default_local_hop;
        self.accounts = snap.accounts;
        self.proxies = snap.proxies;
        // 若“添加账号”弹窗正处于无代理空态，且代理出口已开启，自动帮选首个可用节点
        if snap.settings.proxy_egress_enabled {
            if let Some(ref mut om) = self.oauth_modal {
                if om.selected_proxy_id.is_none() {
                    if let Some(first_ok) = self
                        .proxies
                        .iter()
                        .find(|p| p.enabled && p.hk_redirected != Some(true))
                    {
                        om.selected_proxy_id = Some(first_ok.id.clone());
                    }
                }
            }
        }
        self.bridges = snap.bridges;
        self.ide_router = snap.ide_router;
        self.auto_switch = snap.auto_switch;
        self.recommended_next = snap.recommended_next;
        self.ide_shortcut_installed = snap.ide_shortcut_installed;
        self.autostart_enabled = snap.autostart_enabled;
        self.cli_shims = snap.cli_shims;
        self.cli_statusline = snap.cli_statusline;
        self.mcp_config = snap.mcp_config;
        self.acp_config = snap.acp_config;
        self.acp_live_sessions = snap.acp_live_sessions;
        self.hop_status = snap.hop_status;
        self.browser_registry = snap.browser_registry;
        self.camoufox = snap.camoufox;
        self.gemini_bridge = snap.gemini_bridge;
        self.mihomo = snap.mihomo;
        self.sync_selected_mihomo_sub();
        self.running_browser_profiles = snap.running_browser_profiles;
        self.existing_browser_profiles = self
            .accounts
            .iter()
            .filter_map(|a| a.browser_profile_dir.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty() && std::path::Path::new(s).is_dir())
            .map(normalize_profile_dir_key)
            .collect();
        // 自动清理指向已删除账号/节点的悬空弹窗，避免打开空壳或静默新建节点
        if let Some(ref m) = self.account_manage_modal {
            if !self.accounts.iter().any(|a| a.id == m.account_id) {
                self.account_manage_modal = None;
            }
        }
        if let Some(ref m) = self.proxy_modal {
            if let Some(ref eid) = m.editing_id {
                if !self.proxies.iter().any(|p| p.id == *eid) {
                    self.proxy_modal = None;
                }
            }
        }
        if let Some(ref mut m) = self.relay_order_modal {
            m.draft_order
                .retain(|id| self.accounts.iter().any(|a| a.id == *id));
        }
        if let Some(ref mut m) = self.export_modal {
            m.account_ids
                .retain(|id| self.accounts.iter().any(|a| a.id == *id));
            if m.account_ids.is_empty() {
                self.export_modal = None;
            }
        }
        if let Some(ref mut m) = self.oauth_modal {
            if let Some(ref pid) = m.selected_proxy_id {
                if !self.proxies.iter().any(|p| p.id == *pid) {
                    m.selected_proxy_id = None;
                }
            }
        }
        self.detected_antigravity = snap.detected_antigravity;
        self.detected_agy_cli = snap.detected_agy_cli;
        self.ide_runtime = snap.ide_runtime;
        self.detected_local_hops = snap.detected_local_hops;
        self.events = snap.events;
        self.active_keyring_email = snap.active_keyring_email;
        self.active_agy_installation_id = snap.active_agy_installation_id;
        self.settings = snap.settings;
        if !self.settings_form_initialized
            || !matches!(self.tab, NavTab::Settings | NavTab::IdeEnhance | NavTab::Cli)
            || path_or_hop_changed
        {
            self.settings_form = Self::build_settings_form(&self.settings, window, cx);
            self.settings_form_initialized = true;
        }
        if !self.gb_form_initialized || self.tab != NavTab::GeminiBridge {
            self.sync_gb_inputs_from_settings(window, cx);
            self.gb_form_initialized = true;
        }
        if !self.onboarding_auto_prompted
            && !self.settings.onboarding_completed
            && self.accounts.is_empty()
            && self.proxies.is_empty()
            && self.onboarding_modal.is_none()
        {
            self.onboarding_auto_prompted = true;
            self.open_onboarding_modal(cx);
        }
        if theme_changed {
            theme::install(self.is_dark(), cx);
        }
        cx.notify();
    }

    pub fn is_dark(&self) -> bool {
        self.settings.theme.eq_ignore_ascii_case("dark")
    }

    /// 将持久化 `settings` 同步回填到 Web 桥接配置表单（Token 永不明文回显）。
    pub fn sync_gb_inputs_from_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let named_origin = self.settings.gemini_bridge_named_origin.clone();
        let custom_origin = self.settings.gemini_bridge_custom_origin.clone();
        let ssh_target = self.settings.gemini_bridge_ssh_target.clone();
        let ssh_port = if self.settings.gemini_bridge_ssh_port == 0 {
            DEFAULT_GEMINI_BRIDGE_SSH_PORT
        } else {
            self.settings.gemini_bridge_ssh_port
        }
        .to_string();
        let ssh_remote_port = if (1024..=65535).contains(&self.settings.gemini_bridge_ssh_remote_port)
        {
            self.settings.gemini_bridge_ssh_remote_port
        } else {
            DEFAULT_GEMINI_BRIDGE_SSH_REMOTE_PORT
        }
        .to_string();
        let ssh_key = self.settings.gemini_bridge_ssh_identity_file.clone();

        self.gb_named_origin_input
            .update(cx, |st, cx| st.set_value(named_origin, window, cx));
        self.gb_custom_origin_input
            .update(cx, |st, cx| st.set_value(custom_origin, window, cx));
        self.gb_ssh_target_input
            .update(cx, |st, cx| st.set_value(ssh_target, window, cx));
        self.gb_ssh_port_input
            .update(cx, |st, cx| st.set_value(ssh_port, window, cx));
        self.gb_ssh_remote_port_input
            .update(cx, |st, cx| st.set_value(ssh_remote_port, window, cx));
        self.gb_ssh_key_input
            .update(cx, |st, cx| st.set_value(ssh_key, window, cx));
    }

    pub fn set_gemini_bridge_mode(
        &mut self,
        mode: GeminiBridgeTunnelMode,
        cx: &mut Context<Self>,
    ) {
        if self.settings.gemini_bridge_tunnel_mode != mode {
            self.settings.gemini_bridge_tunnel_mode = mode;
            self.gb_probe_report = None;
            self.send_cmd(BackendCmd::SaveSettings(self.settings.clone()));
            cx.notify();
        }
    }

    /// 校验并持久化当前 Web 桥接隧道/反代表单配置；失败时弹错误 Toast 并返回 false。
    pub fn save_gemini_bridge_config(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        quiet_toast: bool,
    ) -> bool {
        match self.settings.gemini_bridge_tunnel_mode {
            GeminiBridgeTunnelMode::CloudflareQuick => {}
            GeminiBridgeTunnelMode::CloudflareNamed => {
                let raw_origin = self.gb_named_origin_input.read(cx).value().trim().to_string();
                let origin = match normalize_public_origin(&raw_origin) {
                    Ok(o) => o,
                    Err(e) => {
                        self.set_toast(ToastKind::Err, e.to_string());
                        cx.notify();
                        return false;
                    }
                };
                let typed_tok = self.gb_tunnel_token_input.read(cx).value().trim().to_string();
                if typed_tok.is_empty() && self.settings.gemini_bridge_tunnel_token.trim().is_empty()
                {
                    self.set_toast(ToastKind::Err, "请填写 Cloudflare Tunnel Token");
                    cx.notify();
                    return false;
                }
                self.settings.gemini_bridge_named_origin = origin.clone();
                if !typed_tok.is_empty() {
                    self.settings.gemini_bridge_tunnel_token = typed_tok;
                    // 保存后立即清空输入框，不在界面保留明文 Token
                    self.gb_tunnel_token_input
                        .update(cx, |st, cx| st.set_value(String::new(), window, cx));
                }
                self.gb_named_origin_input
                    .update(cx, |st, cx| st.set_value(origin, window, cx));
            }
            GeminiBridgeTunnelMode::CustomReverseProxy => {
                let raw_origin = self
                    .gb_custom_origin_input
                    .read(cx)
                    .value()
                    .trim()
                    .to_string();
                let origin = match normalize_public_origin(&raw_origin) {
                    Ok(o) => o,
                    Err(e) => {
                        self.set_toast(ToastKind::Err, e.to_string());
                        cx.notify();
                        return false;
                    }
                };
                self.settings.gemini_bridge_custom_origin = origin.clone();
                self.gb_custom_origin_input
                    .update(cx, |st, cx| st.set_value(origin, window, cx));

                let raw_target = self.gb_ssh_target_input.read(cx).value().trim().to_string();
                let raw_ssh_port = self.gb_ssh_port_input.read(cx).value().trim().to_string();
                let raw_remote_port = self
                    .gb_ssh_remote_port_input
                    .read(cx)
                    .value()
                    .trim()
                    .to_string();
                let raw_key = self.gb_ssh_key_input.read(cx).value().trim().to_string();

                let parsed_ssh_port = if raw_ssh_port.is_empty() {
                    DEFAULT_GEMINI_BRIDGE_SSH_PORT
                } else {
                    match raw_ssh_port.parse::<u16>().ok().filter(|&p| p >= 1) {
                        Some(p) => p,
                        None => {
                            self.set_toast(ToastKind::Err, "SSH 端口需为 1~65535 之间的整数");
                            cx.notify();
                            return false;
                        }
                    }
                };
                let parsed_remote_port = if raw_remote_port.is_empty() {
                    DEFAULT_GEMINI_BRIDGE_SSH_REMOTE_PORT
                } else {
                    match raw_remote_port
                        .parse::<u16>()
                        .ok()
                        .filter(|p| (1024..=65535).contains(p))
                    {
                        Some(p) => p,
                        None => {
                            self.set_toast(
                                ToastKind::Err,
                                "VPS 远端回环端口需为 1024~65535 之间的整数",
                            );
                            cx.notify();
                            return false;
                        }
                    }
                };

                if self.settings.gemini_bridge_ssh_tunnel_enabled {
                    if let Err(e) = validate_ssh_target(&raw_target) {
                        self.set_toast(ToastKind::Err, e.to_string());
                        cx.notify();
                        return false;
                    }
                }
                self.settings.gemini_bridge_ssh_target = raw_target;
                self.settings.gemini_bridge_ssh_port = parsed_ssh_port;
                self.settings.gemini_bridge_ssh_remote_port = parsed_remote_port;
                self.settings.gemini_bridge_ssh_identity_file = raw_key;
            }
        }
        self.send_cmd(BackendCmd::SaveSettings(self.settings.clone()));
        if !quiet_toast {
            self.set_toast(ToastKind::Ok, "已保存 Web 桥接接入配置");
        }
        cx.notify();
        true
    }

    /// 先自动校验并保存表单配置，再启动/重启受管 Web 桥接服务。
    pub fn start_gemini_bridge_with_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.save_gemini_bridge_config(window, cx, true) {
            return;
        }
        self.gb_probe_report = None;
        self.send_cmd(BackendCmd::StartGeminiBridgeTunnel);
        cx.notify();
    }

    pub fn trigger_gemini_bridge_probe(&mut self, cx: &mut Context<Self>) {
        if self.gb_probing {
            return;
        }
        self.gb_probing = true;
        self.send_cmd(BackendCmd::ProbeGeminiBridgeEndpoint);
        cx.notify();
    }

    /// 是否已开启账号一键遮蔽（隐私模式）。
    pub fn is_privacy_masked(&self) -> bool {
        self.settings.privacy_mask_accounts
    }

    /// 一键切换账号隐私遮蔽状态并轻量持久化至本地 SQLite。
    pub fn toggle_privacy_mask(&mut self, cx: &mut Context<Self>) {
        let next = !self.settings.privacy_mask_accounts;
        self.settings.privacy_mask_accounts = next;
        let shortcut_hint = if cfg!(target_os = "macos") {
            "⌘⇧M"
        } else {
            "Ctrl+Shift+M"
        };
        self.set_toast(
            ToastKind::Ok,
            if next {
                format!("已开启账号一键遮蔽（快捷键 {shortcut_hint}）")
            } else {
                "已关闭账号遮蔽，恢复明文显示".to_string()
            },
        );
        self.send_cmd(BackendCmd::SetPrivacyMask(next));
        cx.notify();
    }

    /// 按当前隐私遮蔽状态格式化账号邮箱。
    pub fn display_email(&self, email: &str) -> String {
        if self.is_privacy_masked() {
            privacy::mask_email(email)
        } else {
            email.to_string()
        }
    }

    /// 按当前隐私遮蔽状态格式化紧凑短标签（优先短别名，未设别名回退邮箱前缀时自动脱敏）。
    pub fn display_short_label(&self, cli_alias: &str, email: &str) -> String {
        if self.is_privacy_masked() {
            privacy::mask_short_label(cli_alias, email)
        } else {
            let alias = cli_alias.trim();
            if !alias.is_empty() {
                alias.to_string()
            } else {
                email
                    .split('@')
                    .next()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(email)
                    .to_string()
            }
        }
    }

    /// 按当前隐私遮蔽状态对日志/Toast 等可读正文中的内嵌邮箱自动脱敏。
    pub fn display_text_redacted(&self, text: &str) -> String {
        if self.is_privacy_masked() {
            privacy::mask_emails_in_text(text)
        } else {
            text.to_string()
        }
    }

    /// 按当前隐私遮蔽状态脱敏 Project ID / 设备指纹 UUID。
    pub fn display_sensitive_id(&self, raw: &str) -> String {
        if self.is_privacy_masked() {
            privacy::mask_sensitive_id(raw)
        } else {
            raw.to_string()
        }
    }

    /// 按当前隐私遮蔽状态格式化账号备注胶囊。
    pub fn display_account_notes(&self, notes: &str) -> String {
        let trimmed = notes.trim();
        if trimmed.is_empty() {
            String::new()
        } else if self.is_privacy_masked() {
            "••••••".to_string()
        } else {
            trimmed.to_string()
        }
    }

    pub fn is_account_browser_running(&self, acc: &AccountRecord) -> bool {
        let Some(dir) = acc.browser_profile_dir.as_deref() else {
            return false;
        };
        let key = normalize_profile_dir_key(dir);
        !key.is_empty() && self.running_browser_profiles.contains(&key)
    }

    pub fn has_bound_browser_dir(&self, acc: &AccountRecord) -> bool {
        let Some(dir) = acc.browser_profile_dir.as_deref() else {
            return false;
        };
        let key = normalize_profile_dir_key(dir);
        !key.is_empty() && self.existing_browser_profiles.contains(&key)
    }

    /// 通用 5 秒二段确认检查（不触发状态变更，用于渲染高亮提示）。
    pub fn is_confirm_armed(&self, key: &str) -> bool {
        self.confirm_action
            .as_ref()
            .is_some_and(|(k, at)| k == key && at.elapsed() < Duration::from_secs(5))
    }

    /// 通用 5 秒二段高危确认：首次点击进入武装态并弹提示，5 秒内二次点击返回 `true` 并清空武装态。
    pub fn arm_or_confirm(&mut self, key: &str, hint: &str, cx: &mut Context<Self>) -> bool {
        if self.is_confirm_armed(key) {
            self.confirm_action = None;
            cx.notify();
            true
        } else {
            self.confirm_action = Some((key.to_string(), Instant::now()));
            self.set_toast(ToastKind::Err, hint);
            cx.notify();
            false
        }
    }

    pub fn set_toast(&mut self, kind: ToastKind, text: impl Into<String>) {
        self.toast = Some(Toast {
            text: text.into(),
            kind,
            created_at: Instant::now(),
        });
    }

    pub fn send_cmd(&self, cmd: BackendCmd) {
        if let Some(ref b) = self.backend {
            b.send(cmd);
        }
    }

    pub fn proxy_for(&self, proxy_id: Option<&str>) -> Option<&ProxyNode> {
        let pid = proxy_id?;
        self.proxies.iter().find(|p| p.id == pid)
    }

    pub fn bridge_snapshot(&self, proxy_id: &str) -> Option<&BridgeStatusSnapshot> {
        self.bridges.iter().find(|b| b.proxy_id == proxy_id)
    }

    pub fn is_bridge_listening(&self, proxy_id: &str) -> bool {
        self.bridge_snapshot(proxy_id)
            .map(|b| b.listening)
            .unwrap_or(false)
    }

    pub fn occupant_for_proxy(&self, proxy_id: &str) -> Option<&AccountRecord> {
        self.accounts
            .iter()
            .find(|a| a.bound_proxy_id.as_deref() == Some(proxy_id))
    }

    pub fn occupants_for_proxy(&self, proxy_id: &str) -> Vec<&AccountRecord> {
        let mut list: Vec<&AccountRecord> = self
            .accounts
            .iter()
            .filter(|a| a.bound_proxy_id.as_deref() == Some(proxy_id))
            .collect();
        // 排序：真正在用排前 -> 需验证/地区受限次之 -> TOS 封禁 -> 已停用
        list.sort_by(|a, b| {
            let rank = |acc: &AccountRecord| -> (u8, String) {
                let bucket = if acc.disabled {
                    3
                } else if acc.quota.as_ref().is_some_and(|q| q.is_banned()) {
                    2
                } else if acc.quota.as_ref().is_some_and(|q| q.has_ide_issue()) {
                    1
                } else {
                    0
                };
                (bucket, acc.email.to_ascii_lowercase())
            };
            rank(a).cmp(&rank(b))
        });
        list
    }

    pub fn proxy_bind_stats(&self, proxy_id: &str) -> ProxyBindStats {
        let mut stats = ProxyBindStats::default();
        for acc in self
            .accounts
            .iter()
            .filter(|a| a.bound_proxy_id.as_deref() == Some(proxy_id))
        {
            stats.total += 1;
            let is_banned = acc.quota.as_ref().is_some_and(|q| q.is_banned());
            let has_issue = acc.quota.as_ref().is_some_and(|q| q.has_ide_issue());
            if !acc.disabled && !has_issue {
                stats.active += 1;
            }
            if acc.disabled || is_banned {
                stats.cleanable_dead += 1;
            }
        }
        stats
    }

    pub fn proxy_bind_count(&self, proxy_id: &str) -> usize {
        self.proxy_bind_stats(proxy_id).total
    }

    /// 获取所有已启用且未送中的可用出口列表（支持多号共用，优先按真正在用数、其次总绑定数从少到多排序）。
    pub fn available_free_proxies(&self, include_proxy_id: Option<&str>) -> Vec<&ProxyNode> {
        let mut list: Vec<&ProxyNode> = self
            .proxies
            .iter()
            .filter(|p| {
                if include_proxy_id == Some(p.id.as_str()) {
                    return true;
                }
                p.enabled && p.hk_redirected != Some(true)
            })
            .collect();
        list.sort_by_key(|p| {
            let st = self.proxy_bind_stats(&p.id);
            (st.active, st.total, p.effective_port())
        });
        list
    }

    /// 代理出口关闭时实际使用的出站目标展示文本（前置代理或本机直连）。
    pub fn egress_fallback_label(&self) -> String {
        if self.settings.is_using_mihomo_hop() && self.settings.has_mihomo_hop() {
            return format!(
                "{} 前置 :{} ({})",
                self.settings.builtin_hop_short_name(),
                crate::core::models::MIHOMO_HOP_PORT,
                self.settings.mihomo_hop_node_name
            );
        }
        ProxyTarget::from_hop_setting(&self.settings.default_local_hop).display_label()
    }

    /// 一键开启或关闭账号代理出口（关闭时清理 :109XX 节点桥接并走前置代理与现存分流规则）。
    pub fn toggle_proxy_egress(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.settings.proxy_egress_enabled = enabled;
        self.send_cmd(BackendCmd::SetProxyEgressEnabled(enabled));
        cx.notify();
    }

    /// 判断账号是否处于“真正可用健康”状态（未禁用、无封禁/需验证/地区受限异常；代理出口开启时还需绑定健康节点）。
    pub fn is_account_healthy(&self, a: &AccountRecord) -> bool {
        if a.disabled {
            return false;
        }
        if a.quota.as_ref().is_some_and(|q| q.has_ide_issue()) {
            return false;
        }
        if !self.settings.proxy_egress_enabled {
            return true;
        }
        self.proxy_for(a.bound_proxy_id.as_deref())
            .is_some_and(|p| p.enabled && p.hk_redirected != Some(true))
    }

    pub fn healthy_account_count(&self) -> usize {
        self.accounts
            .iter()
            .filter(|a| self.is_account_healthy(a))
            .count()
    }

    pub fn has_active_account_filters(&self) -> bool {
        self.account_starred_only
            || self.account_status_filter != AccountStatusFilter::All
            || self.account_model_filter != AccountModelFilter::All
            || self.account_tier_filter != AccountTierFilter::All
            || !self.search_query.is_empty()
    }

    pub fn is_flagship_preset_active(&self) -> bool {
        !self.account_starred_only
            && self.account_status_filter == AccountStatusFilter::Healthy
            && self.account_model_filter == AccountModelFilter::Advanced
            && self.account_tier_filter == AccountTierFilter::All
    }

    pub fn starred_account_count(&self) -> usize {
        self.accounts.iter().filter(|a| a.starred).count()
    }

    pub fn account_matches_filters(
        &self,
        a: &AccountRecord,
        starred_only: bool,
        status: AccountStatusFilter,
        model: AccountModelFilter,
        tier: AccountTierFilter,
    ) -> bool {
        if starred_only && !a.starred {
            return false;
        }
        let status_ok = match status {
            AccountStatusFilter::All => true,
            AccountStatusFilter::Healthy => self.is_account_healthy(a),
            AccountStatusFilter::Unbound => a.bound_proxy_id.is_none(),
            AccountStatusFilter::Issue => {
                !a.disabled && a.quota.as_ref().is_some_and(|q| q.has_ide_issue())
            }
            AccountStatusFilter::Validation => {
                !a.disabled && a.quota.as_ref().is_some_and(|q| q.is_validation_required())
            }
            AccountStatusFilter::Location => {
                !a.disabled && a.quota.as_ref().is_some_and(|q| q.is_location_restricted())
            }
            AccountStatusFilter::Banned => {
                !a.disabled && a.quota.as_ref().is_some_and(|q| q.is_banned())
            }
            AccountStatusFilter::Disabled => a.disabled,
        };
        if !status_ok {
            return false;
        }
        let tier_ok = match tier {
            AccountTierFilter::All => true,
            AccountTierFilter::Ultra => a.tier_label() == "ULTRA",
            AccountTierFilter::Pro => a.tier_label() == "PRO",
            AccountTierFilter::Free => a.tier_label() == "FREE",
        };
        if !tier_ok {
            return false;
        }
        if model != AccountModelFilter::All {
            let caps = crate::ui::widgets::account_model_caps(a);
            if !model.matches(caps) {
                return false;
            }
        }
        if self.search_query.is_empty() {
            return true;
        }
        let q = &self.search_query;
        if a.email.to_ascii_lowercase().contains(q) || a.notes.to_ascii_lowercase().contains(q) {
            return true;
        }
        if let Some(p) = self.proxy_for(a.bound_proxy_id.as_deref()) {
            if p.name.to_ascii_lowercase().contains(q)
                || p.effective_port().to_string().contains(q)
                || p.last_egress_ip
                    .as_deref()
                    .unwrap_or("")
                    .to_ascii_lowercase()
                    .contains(q)
            {
                return true;
            }
        }
        false
    }

    pub fn count_accounts_for(
        &self,
        starred_only: bool,
        status: AccountStatusFilter,
        model: AccountModelFilter,
        tier: AccountTierFilter,
    ) -> usize {
        self.accounts
            .iter()
            .filter(|a| self.account_matches_filters(a, starred_only, status, model, tier))
            .count()
    }

    pub fn filtered_accounts(&self) -> Vec<&AccountRecord> {
        let mut list: Vec<&AccountRecord> = self
            .accounts
            .iter()
            .filter(|a| {
                self.account_matches_filters(
                    a,
                    self.account_starred_only,
                    self.account_status_filter,
                    self.account_model_filter,
                    self.account_tier_filter,
                )
            })
            .collect();

        // 智能排序：生效中置顶 -> 同状态分组内收藏优先 -> 满血模型/高等级优先 -> 邮箱字母序
        let active_email = self.active_keyring_email.as_deref();
        list.sort_by(|a, b| {
            let rank = |acc: &AccountRecord| -> (u8, u8, u8, u8, String) {
                let is_active = active_email
                    .map(|e| e.eq_ignore_ascii_case(&acc.email))
                    .unwrap_or(false);
                let health_bucket = if is_active {
                    0
                } else if self.is_account_healthy(acc) {
                    1
                } else if acc.disabled {
                    5
                } else if acc.quota.as_ref().is_some_and(|q| q.is_banned()) {
                    4
                } else if acc.quota.as_ref().is_some_and(|q| q.has_ide_issue()) {
                    3
                } else {
                    2 // 无异常但未绑/出口离线
                };
                let starred_rank = if acc.starred { 0 } else { 1 };
                let caps = crate::ui::widgets::account_model_caps(acc);
                let model_rank = if caps.is_full_flagship() {
                    0
                } else if caps.has_advanced() {
                    1
                } else {
                    2
                };
                let tier_rank = match acc.tier_label() {
                    "ULTRA" => 0,
                    "PRO" => 1,
                    "FREE" => 2,
                    _ => 3,
                };
                (
                    health_bucket,
                    starred_rank,
                    model_rank,
                    tier_rank,
                    acc.email.to_ascii_lowercase(),
                )
            };
            rank(a).cmp(&rank(b))
        });
        list
    }

    pub fn open_oauth_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let first_free = if self.settings.proxy_egress_enabled {
            self.available_free_proxies(None).first().map(|p| p.id.clone())
        } else {
            None
        };
        let proxy_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("搜索代理：名称 / 地区 / IP / 端口")
        });
        let proxy_search_sub =
            cx.subscribe(&proxy_search_input, |this, state, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let q = state.read(cx).value().trim().to_ascii_lowercase();
                    if let Some(ref mut m) = this.oauth_modal {
                        m.proxy_search_query = q;
                        cx.notify();
                    }
                }
            });
        let rt_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("粘贴 refresh_token (1//...) 或 JSON，无需填邮箱")
        });
        let init_status = if self.settings.proxy_egress_enabled {
            "选择代理出口后，可选择浏览器 OAuth 登录或直接粘贴 Refresh Token 导入。".to_string()
        } else {
            format!(
                "当前已关闭账号代理出口，将直接经 {} 完成浏览器 OAuth 登录或 Refresh Token 导入。",
                self.egress_fallback_label()
            )
        };
        self.oauth_modal = Some(OAuthModalState {
            mode: AddAccountMode::OAuth,
            selected_proxy_id: first_free,
            proxy_search_input,
            proxy_search_query: String::new(),
            _proxy_search_sub: proxy_search_sub,
            rt_input,
            auth_url: None,
            local_port: None,
            status_text: init_status,
            in_progress: false,
            error: None,
            reauth_account_id: None,
            reauth_email: None,
            reauth_client_key: None,
        });
        cx.notify();
    }

    /// 针对已有账号发起「重新授权」：自动复用其原绑定出口、原 OAuth 通道与原 Camoufox Profile，
    /// 直接打开授权弹窗并启动回调监听；授权成功后原位覆盖 Token 并清除失效标记。
    pub fn open_reauth_modal_for_account(
        &mut self,
        account_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(acc) = self.accounts.iter().find(|a| a.id == account_id).cloned() else {
            return;
        };
        // 关闭账号管理抽屉避免双弹窗叠加
        self.account_manage_modal = None;

        let chosen_proxy = if self.settings.proxy_egress_enabled {
            acc.bound_proxy_id
                .clone()
                .filter(|pid| {
                    self.proxies
                        .iter()
                        .any(|p| p.id == *pid && p.enabled && p.hk_redirected != Some(true))
                })
                .or_else(|| {
                    self.available_free_proxies(None)
                        .first()
                        .map(|p| p.id.clone())
                })
        } else {
            None
        };
        let proxy_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("搜索代理：名称 / 地区 / IP / 端口")
        });
        let proxy_search_sub =
            cx.subscribe(&proxy_search_input, |this, state, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let q = state.read(cx).value().trim().to_ascii_lowercase();
                    if let Some(ref mut m) = this.oauth_modal {
                        m.proxy_search_query = q;
                        cx.notify();
                    }
                }
            });
        let rt_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("也可直接粘贴该账号的新 refresh_token (1//...) 覆写")
        });
        let has_profile = acc
            .browser_profile_dir
            .as_deref()
            .map(str::trim)
            .is_some_and(|p| !p.is_empty() && std::path::Path::new(p).is_dir());
        let profile_hint = if has_profile {
            "将自动复用该账号已绑定的隔离浏览器窗口，"
        } else {
            ""
        };
        let init_status = format!(
            "正在为 {} 重新授权：{profile_hint}完成后原位更新令牌并保留原备注、别名与出口绑定。",
            self.display_email(&acc.email)
        );
        self.oauth_modal = Some(OAuthModalState {
            mode: AddAccountMode::OAuth,
            selected_proxy_id: chosen_proxy.clone(),
            proxy_search_input,
            proxy_search_query: String::new(),
            _proxy_search_sub: proxy_search_sub,
            rt_input,
            auth_url: None,
            local_port: None,
            status_text: init_status,
            in_progress: false,
            error: None,
            reauth_account_id: Some(acc.id.clone()),
            reauth_email: Some(acc.email.clone()),
            reauth_client_key: acc.token.oauth_client_key.clone(),
        });
        // 若出口就绪（或已关闭代理出口），直接自动拉起回调监听，用户一步即可点「打开授权」
        if !self.settings.proxy_egress_enabled || chosen_proxy.is_some() {
            self.start_oauth(cx);
        } else {
            cx.notify();
        }
    }

    pub fn close_oauth_modal(&mut self, cx: &mut Context<Self>) {
        self.send_cmd(BackendCmd::CancelOAuth);
        self.oauth_modal = None;
        cx.notify();
    }

    pub fn start_oauth(&mut self, cx: &mut Context<Self>) {
        let egress_on = self.settings.proxy_egress_enabled;
        let fallback_label = self.egress_fallback_label();
        let Some(ref mut m) = self.oauth_modal else {
            return;
        };
        let pid = if egress_on {
            let Some(p) = m.selected_proxy_id.clone() else {
                m.error = Some("请先添加并选择一条可用代理出口".into());
                cx.notify();
                return;
            };
            p
        } else {
            m.selected_proxy_id.clone().unwrap_or_default()
        };
        m.in_progress = true;
        m.error = None;
        m.status_text = if pid.is_empty() {
            format!("正在启动 OAuth 回调监听（将经 {fallback_label} 换码）...")
        } else {
            "正在启动本地桥接与 OAuth 回调监听...".into()
        };
        let reauth_aid = m.reauth_account_id.clone();
        let reauth_ck = m.reauth_client_key.clone();
        self.send_cmd(BackendCmd::StartOAuth {
            proxy_id: pid,
            client_key: reauth_ck,
            reauth_account_id: reauth_aid,
        });
        cx.notify();
    }

    pub fn submit_rt_via_proxy(&mut self, cx: &mut Context<Self>) {
        let egress_on = self.settings.proxy_egress_enabled;
        let fallback_label = self.egress_fallback_label();
        let Some(ref mut m) = self.oauth_modal else {
            return;
        };
        let pid = if egress_on {
            let Some(p) = m.selected_proxy_id.clone() else {
                m.error = Some("请先选择此账号绑定的代理出口".into());
                cx.notify();
                return;
            };
            p
        } else {
            m.selected_proxy_id.clone().unwrap_or_default()
        };
        let raw_input = m.rt_input.read(cx).value().trim().to_string();
        if raw_input.is_empty() {
            m.error = Some("请粘贴 refresh_token (1//...) 或含 refresh_token 的 JSON".into());
            cx.notify();
            return;
        }
        m.in_progress = true;
        m.error = None;
        m.status_text = if pid.is_empty() {
            format!("正在经 {fallback_label} 验证 refresh_token 并自动识别邮箱...")
        } else {
            "正在经所选出口验证 refresh_token 并自动识别邮箱...".into()
        };
        self.send_cmd(BackendCmd::ImportRefreshTokenViaProxy {
            proxy_id: pid,
            raw_input,
        });
        cx.notify();
    }

    pub fn is_ide_switch_armed(&self, account_id: &str) -> bool {
        self.ide_switch_confirm
            .as_ref()
            .is_some_and(|(id, at)| id == account_id && at.elapsed() < Duration::from_secs(5))
    }

    pub fn request_ide_switch_with_confirm(
        &mut self,
        account_id: String,
        cx: &mut Context<Self>,
    ) {
        if self.is_ide_switch_armed(&account_id) {
            self.ide_switch_confirm = None;
            self.trigger_switch(account_id, SwitchTarget::Classic, true, false, cx);
        } else {
            self.ide_switch_confirm = Some((account_id, Instant::now()));
            self.set_toast(
                ToastKind::Ok,
                "再次点击确认切换并重启 Antigravity（5 秒内有效）",
            );
            cx.notify();
        }
    }

    pub fn is_delete_proxy_armed(&self, proxy_id: &str) -> bool {
        self.delete_proxy_confirm
            .as_ref()
            .is_some_and(|(id, at)| id == proxy_id && at.elapsed() < Duration::from_secs(5))
    }

    pub fn request_delete_proxy_with_confirm(
        &mut self,
        proxy_id: String,
        cx: &mut Context<Self>,
    ) {
        if self.is_delete_proxy_armed(&proxy_id) {
            self.delete_proxy_confirm = None;
            self.send_cmd(BackendCmd::DeleteProxy(proxy_id));
            cx.notify();
        } else {
            self.delete_proxy_confirm = Some((proxy_id, Instant::now()));
            self.set_toast(ToastKind::Err, "再次点击确认删除该代理节点（5 秒内有效）");
            cx.notify();
        }
    }

    pub fn is_delete_account_armed(&self, account_id: &str) -> bool {
        self.delete_account_confirm
            .as_ref()
            .is_some_and(|(id, at)| id == account_id && at.elapsed() < Duration::from_secs(5))
    }

    pub fn open_account_manage_modal(
        &mut self,
        account_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(acc) = self.accounts.iter().find(|a| a.id == account_id) else {
            return;
        };
        let notes_val = acc.notes.clone();
        let cli_alias_val = acc.cli_alias.clone();
        let profile_val = acc.browser_profile_dir.clone().unwrap_or_default();
        let notes_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("如：主力自续 / 2027-06到期")
                .default_value(notes_val)
        });
        let cli_alias_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("如：a、b、1（生成 agyr-a）")
                .default_value(cli_alias_val)
        });
        let profile_dir_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("留空则首次打开自动创建独立 Profile")
                .default_value(profile_val)
        });
        let proxy_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("搜索代理：名称 / 地区 / IP / 端口")
        });
        let proxy_search_sub =
            cx.subscribe(&proxy_search_input, |this, state, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let q = state.read(cx).value().trim().to_ascii_lowercase();
                    if let Some(ref mut m) = this.account_manage_modal {
                        m.proxy_search_query = q;
                        cx.notify();
                    }
                }
            });
        self.ban_probe_confirm_account_id = None;
        self.delete_account_confirm = None;
        self.account_manage_modal = Some(AccountManageModalState {
            account_id,
            notes_input,
            cli_alias_input,
            profile_dir_input,
            proxy_search_input,
            proxy_search_query: String::new(),
            _proxy_search_sub: proxy_search_sub,
        });
        cx.notify();
    }

    pub fn close_account_manage_modal(&mut self, cx: &mut Context<Self>) {
        self.account_manage_modal = None;
        self.ban_probe_confirm_account_id = None;
        self.delete_account_confirm = None;
        cx.notify();
    }

    pub fn open_relay_order_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 仅保留库内现存账号的草稿顺位
        let draft_order: Vec<String> = self
            .settings
            .auto_switch_order
            .iter()
            .filter(|id| self.accounts.iter().any(|a| &a.id == *id))
            .cloned()
            .collect();
        let fallback_pool = self.settings.auto_switch_fallback_pool;
        let search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("按邮箱 / 别名 / 节点 / IP 筛选")
        });
        let sub = cx.subscribe(&search_input, |this, state, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let q = state.read(cx).value().trim().to_ascii_lowercase();
                if let Some(ref mut m) = this.relay_order_modal {
                    m.search_query = q;
                    cx.notify();
                }
            }
        });
        self.relay_order_modal = Some(RelayOrderModalState {
            draft_order,
            fallback_pool,
            search_input,
            search_query: String::new(),
            tier_filter: "all".into(),
            model_filter: AccountModelFilter::Advanced,
            model_menu_open: false,
            _search_sub: sub,
        });
        cx.notify();
    }

    pub fn open_onboarding_modal(&mut self, cx: &mut Context<Self>) {
        let has_agy_cli = self.detected_agy_cli.is_some();
        let default_local_hop = if !self.settings.default_local_hop.trim().is_empty() {
            self.settings.default_local_hop.trim().to_string()
        } else {
            self.detected_local_hops
                .first()
                .map(|c| c.addr.clone())
                .unwrap_or_default()
        };
        let has_unimported_keyring = self.active_keyring_email.as_deref().is_some_and(|em| {
            !self
                .accounts
                .iter()
                .any(|a| a.email.eq_ignore_ascii_case(em))
        });
        let should_create_local_proxy =
            self.proxies.is_empty() && !default_local_hop.trim().is_empty();
        self.onboarding_modal = Some(OnboardingModalState {
            default_local_hop,
            hop_input_synced: false,
            create_local_proxy: should_create_local_proxy,
            install_shortcut: true,
            enable_autostart: true,
            install_cli_shims: has_agy_cli,
            enable_cli_statusline: has_agy_cli,
            capture_keyring: has_unimported_keyring,
        });
        cx.notify();
    }

    pub fn close_onboarding_modal(&mut self, mark_skipped: bool, cx: &mut Context<Self>) {
        self.onboarding_modal = None;
        self.onboarding_auto_prompted = true;
        if mark_skipped && !self.settings.onboarding_completed {
            self.settings.onboarding_completed = true;
            self.send_cmd(BackendCmd::SkipOnboarding);
        }
        cx.notify();
    }

    pub fn submit_onboarding_modal(&mut self, cx: &mut Context<Self>) {
        let Some(m) = self.onboarding_modal.take() else {
            return;
        };
        let normalized_hop = crate::bridge::normalize_local_hop_input(&m.default_local_hop);
        self.onboarding_auto_prompted = true;
        self.settings.onboarding_completed = true;
        self.settings.default_local_hop = normalized_hop.clone();
        self.send_cmd(BackendCmd::CompleteOnboarding(
            crate::daemon::OnboardingOptions {
                default_local_hop: normalized_hop,
                create_local_proxy: m.create_local_proxy,
                install_shortcut: m.install_shortcut,
                enable_autostart: m.enable_autostart,
                install_cli_shims: m.install_cli_shims,
                enable_cli_statusline: m.enable_cli_statusline,
                capture_keyring: m.capture_keyring,
            },
        ));
        cx.notify();
    }

    pub fn close_relay_order_modal(&mut self, cx: &mut Context<Self>) {
        self.relay_order_modal = None;
        cx.notify();
    }

    /// 点击账号即编号：未选则追加至队尾（1 -> 2 -> 3），已选则移出并自动重排后续序号。
    pub fn toggle_relay_order_account(&mut self, account_id: String, cx: &mut Context<Self>) {
        if let Some(ref mut m) = self.relay_order_modal {
            if let Some(pos) = m.draft_order.iter().position(|id| id == &account_id) {
                m.draft_order.remove(pos);
            } else {
                m.draft_order.push(account_id);
            }
            cx.notify();
        }
    }

    /// 在上层顺位轨道中左移/右移指定账号。
    pub fn move_relay_order_account(
        &mut self,
        account_id: String,
        delta: isize,
        cx: &mut Context<Self>,
    ) {
        if let Some(ref mut m) = self.relay_order_modal {
            if let Some(idx) = m.draft_order.iter().position(|id| id == &account_id) {
                let next = idx as isize + delta;
                if next >= 0 && (next as usize) < m.draft_order.len() {
                    m.draft_order.swap(idx, next as usize);
                    cx.notify();
                }
            }
        }
    }

    /// 一键智能编排：自动精选当前筛选范围内健康、拥有高级模型（G4 旗舰 / Claude）的 Pro / Ultra 账号，
    /// 并按出口 IP 最大冷却间距交错排布，避免相邻（含首尾回环）同 IP 快速切号。
    pub fn smart_arrange_relay_draft(&mut self, cx: &mut Context<Self>) {
        let Some((tier_f, model_f)) = self
            .relay_order_modal
            .as_ref()
            .map(|m| (m.tier_filter.clone(), m.model_filter))
        else {
            return;
        };
        let effective_model = if model_f == AccountModelFilter::All {
            AccountModelFilter::Advanced
        } else {
            model_f
        };
        let eligible: Vec<&AccountRecord> = self
            .accounts
            .iter()
            .filter(|acc| {
                if !self.is_account_healthy(acc) {
                    return false;
                }
                if tier_f == "all" {
                    if !matches!(acc.tier_label(), "ULTRA" | "PRO") {
                        return false;
                    }
                } else if !acc.tier_label().eq_ignore_ascii_case(&tier_f) {
                    return false;
                }
                let caps = crate::ui::widgets::account_model_caps(acc);
                effective_model.matches(caps)
            })
            .collect();

        if eligible.is_empty() {
            self.set_toast(
                ToastKind::Err,
                "当前筛选下没有健康且含高级模型的 Pro / Ultra 账号可智能编排",
            );
            cx.notify();
            return;
        }

        let arranged =
            crate::ui::widgets::smart_arrange_relay_order(&eligible, &self.proxies);
        let report =
            crate::ui::widgets::analyze_relay_ip_collisions(&arranged, &self.accounts, &self.proxies);
        let total = arranged.len();
        if let Some(ref mut m) = self.relay_order_modal {
            m.draft_order = arranged;
            m.model_menu_open = false;
        }
        let collisions = report.total_collisions();
        self.set_toast(
            ToastKind::Ok,
            if collisions == 0 {
                format!("已智能编排 {total} 个高配账号，相邻同 IP 冲突 0 处")
            } else {
                format!(
                    "已智能编排 {total} 个高配账号（受限于单 IP 绑定集中度，剩余 {collisions} 处相邻同 IP）"
                )
            },
        );
        cx.notify();
    }

    /// 仅对当前已选顺位执行防同 IP 交错重排（不增删已选账号）。
    pub fn deconflict_relay_draft_ips(&mut self, cx: &mut Context<Self>) {
        let Some(current_ids) = self
            .relay_order_modal
            .as_ref()
            .map(|m| m.draft_order.clone())
        else {
            return;
        };
        if current_ids.len() < 2 {
            return;
        }
        let selected: Vec<&AccountRecord> = current_ids
            .iter()
            .filter_map(|id| self.accounts.iter().find(|a| &a.id == id))
            .collect();
        let arranged =
            crate::ui::widgets::smart_arrange_relay_order(&selected, &self.proxies);
        let report =
            crate::ui::widgets::analyze_relay_ip_collisions(&arranged, &self.accounts, &self.proxies);
        if let Some(ref mut m) = self.relay_order_modal {
            m.draft_order = arranged;
            m.model_menu_open = false;
        }
        let collisions = report.total_collisions();
        self.set_toast(
            ToastKind::Ok,
            if collisions == 0 {
                "已按出口 IP 交错重排当前队列，相邻同 IP 冲突已清零".into()
            } else {
                format!("已尽量错开出口 IP（当前单 IP 占比过高，剩余 {collisions} 处相邻同 IP）")
            },
        );
        cx.notify();
    }

    pub fn save_relay_order_modal(&mut self, cx: &mut Context<Self>) {
        let Some(m) = self.relay_order_modal.take() else {
            return;
        };
        let count = m.draft_order.len();
        self.settings.auto_switch_order = m.draft_order;
        self.settings.auto_switch_fallback_pool = m.fallback_pool;
        self.send_cmd(BackendCmd::SaveSettings(self.settings.clone()));
        self.set_toast(
            ToastKind::Ok,
            if count > 0 {
                format!("已保存顺位编排（共 {count} 个常用号，总览与 agyr next 已同步）")
            } else {
                "已清空自定义编排，恢复智能评分接力".into()
            },
        );
        cx.notify();
    }

    pub fn request_delete_account_with_confirm(
        &mut self,
        account_id: String,
        cx: &mut Context<Self>,
    ) {
        if self.is_delete_account_armed(&account_id) {
            self.delete_account_confirm = None;
            self.account_manage_modal = None;
            self.send_cmd(BackendCmd::DeleteAccount(account_id));
            cx.notify();
        } else {
            self.delete_account_confirm = Some((account_id, Instant::now()));
            self.set_toast(ToastKind::Err, "再次点击确认移除该账号记录（5 秒内有效）");
            cx.notify();
        }
    }

    pub fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_query.clear();
        self.search_input
            .update(cx, |state, cx| state.set_value("", window, cx));
        cx.notify();
    }

    pub fn switch_tab(&mut self, tab: NavTab, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(tab, NavTab::Events | NavTab::Settings) {
            self.last_main_tab = tab;
        }
        if matches!(tab, NavTab::Proxies | NavTab::Mihomo | NavTab::Routing) {
            self.last_network_tab = tab;
        }
        if matches!(tab, NavTab::IdeEnhance | NavTab::Cli) {
            self.last_client_tab = tab;
        }
        if matches!(tab, NavTab::Acp | NavTab::Mcp | NavTab::GeminiBridge) {
            self.last_protocol_tab = tab;
        }
        if self.tab != tab {
            self.tab = tab;
            self.account_filter_menu = None;
            self.proxy_filter_menu_open = false;
            if !self.search_query.is_empty() {
                self.search_query.clear();
                self.search_input
                    .update(cx, |state, cx| state.set_value("", window, cx));
            }
            if matches!(tab, NavTab::Settings | NavTab::IdeEnhance | NavTab::Cli) {
                self.settings_form = Self::build_settings_form(&self.settings, window, cx);
                self.settings_form_initialized = true;
            }
            if tab == NavTab::Events {
                self.send_cmd(BackendCmd::RefreshLiveTelemetry);
            }
            if tab == NavTab::Mihomo {
                let can_refresh = self
                    .last_mihomo_panel_refresh
                    .is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(8));
                if can_refresh && self.mihomo.kernel_available && !self.mihomo.subscriptions.is_empty()
                {
                    self.last_mihomo_panel_refresh = Some(std::time::Instant::now());
                    self.send_cmd(BackendCmd::SilentRefreshMihomoDelays {
                        sub_id: self.mihomo_selected_sub_id.clone(),
                        only_enabled: self.mihomo_only_enabled,
                    });
                }
            }
            cx.notify();
        }
    }

    pub fn dismiss_top_overlay(&mut self, cx: &mut Context<Self>) -> bool {
        if self.onboarding_modal.is_some() {
            self.close_onboarding_modal(true, cx);
            return true;
        }
        if let Some(ref mut m) = self.relay_order_modal {
            if m.model_menu_open {
                m.model_menu_open = false;
                cx.notify();
                return true;
            }
            self.close_relay_order_modal(cx);
            return true;
        }
        if self.oauth_modal.is_some() {
            self.close_oauth_modal(cx);
            return true;
        }
        if self.import_modal.is_some() {
            self.import_modal = None;
            cx.notify();
            return true;
        }
        if self.export_modal.is_some() {
            self.export_modal = None;
            cx.notify();
            return true;
        }
        if self.update_modal_open {
            self.update_modal_open = false;
            cx.notify();
            return true;
        }
        if self.mihomo_hop_picker_modal.is_some() {
            self.mihomo_hop_picker_modal = None;
            cx.notify();
            return true;
        }
        if self.account_egress_picker_modal.is_some() {
            self.account_egress_picker_modal = None;
            cx.notify();
            return true;
        }
        if self.mihomo_dialer_modal.is_some() {
            self.mihomo_dialer_modal = None;
            cx.notify();
            return true;
        }
        if self.mihomo_sub_modal.is_some() {
            self.mihomo_sub_modal = None;
            cx.notify();
            return true;
        }
        if self.proxy_modal.is_some() {
            self.proxy_modal = None;
            cx.notify();
            return true;
        }
        if self.account_manage_modal.is_some() {
            self.close_account_manage_modal(cx);
            return true;
        }
        if self.account_filter_menu.is_some() || self.proxy_filter_menu_open {
            self.account_filter_menu = None;
            self.proxy_filter_menu_open = false;
            cx.notify();
            return true;
        }
        if self.ide_switch_confirm.is_some()
            || self.delete_proxy_confirm.is_some()
            || self.delete_account_confirm.is_some()
        {
            self.ide_switch_confirm = None;
            self.delete_proxy_confirm = None;
            self.delete_account_confirm = None;
            cx.notify();
            return true;
        }
        false
    }

    fn sync_selected_mihomo_sub(&mut self) {
        let keep = self
            .mihomo_selected_sub_id
            .as_deref()
            .is_some_and(|sid| self.mihomo.subscriptions.iter().any(|s| s.id == sid));
        if !keep {
            self.mihomo_selected_sub_id =
                self.mihomo.subscriptions.first().map(|s| s.id.clone());
        }
        if let Some(ref dm) = self.mihomo_dialer_modal {
            if !self
                .mihomo
                .subscriptions
                .iter()
                .any(|s| s.id == dm.sub_id)
            {
                self.mihomo_dialer_modal = None;
            }
        }
    }

    pub fn open_mihomo_sub_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("可选，如：主力机场 / 家宽落地（留空自动识别）")
        });
        let url_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("https://... 支持 Clash/Mihomo YAML 或 Base64 订阅链接")
        });
        let raw_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(
                "或直接粘贴 YAML 配置 / 多行 vless:// vmess:// trojan:// ss:// hy2:// tuic:// 链接",
            )
        });
        self.mihomo_sub_modal = Some(MihomoSubModalState {
            editing_sub_id: None,
            existing_masked_url: None,
            name_input,
            url_input,
            raw_input,
            error: None,
        });
        cx.notify();
    }

    pub fn open_edit_mihomo_sub_modal(
        &mut self,
        sub_id: String,
        current_name: String,
        masked_url: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("请输入订阅名称（如：自建节点 / 主力机场）")
                .default_value(current_name)
        });
        let url_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("留空保持原链接不变；如需更换直接粘贴新订阅 URL（自动拉取并保留绑定）")
        });
        let raw_input = cx.new(|cx| InputState::new(window, cx));
        self.mihomo_sub_modal = Some(MihomoSubModalState {
            editing_sub_id: Some(sub_id),
            existing_masked_url: Some(masked_url),
            name_input,
            url_input,
            raw_input,
            error: None,
        });
        cx.notify();
    }

    pub fn close_mihomo_sub_modal(&mut self, cx: &mut Context<Self>) {
        self.mihomo_sub_modal = None;
        cx.notify();
    }

    pub fn submit_mihomo_sub_modal(&mut self, cx: &mut Context<Self>) {
        let Some(ref mut modal) = self.mihomo_sub_modal else {
            return;
        };
        let editing_id = modal.editing_sub_id.clone();
        let name = modal.name_input.read(cx).value().trim().to_string();
        let url = modal.url_input.read(cx).value().trim().to_string();
        let raw_content = modal.raw_input.read(cx).value().trim().to_string();

        if let Some(sub_id) = editing_id {
            if name.is_empty() {
                modal.error = Some("订阅名称不能为空".into());
                cx.notify();
                return;
            }
            if !url.is_empty() && !url.starts_with("http://") && !url.starts_with("https://") {
                modal.error = Some("新订阅链接必须以 http:// 或 https:// 开头".into());
                cx.notify();
                return;
            }
            self.mihomo_sub_modal = None;
            self.send_cmd(BackendCmd::UpdateMihomoSubscriptionMeta {
                sub_id,
                name,
                new_url: if url.is_empty() { None } else { Some(url) },
            });
            cx.notify();
            return;
        }

        if url.is_empty() && raw_content.is_empty() {
            modal.error = Some("请至少填写远程订阅链接，或在下方粘贴 YAML / 代理分享链接".into());
            cx.notify();
            return;
        }
        self.mihomo_sub_modal = None;
        self.send_cmd(BackendCmd::AddMihomoSubscription {
            name,
            url,
            raw_content,
        });
        cx.notify();
    }

    pub fn open_mihomo_dialer_modal(
        &mut self,
        sub_id: String,
        node_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("搜索同订阅内的前置中转节点（名称 / 协议）")
        });
        let _search_sub =
            cx.subscribe(&search_input, |this, state, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    if let Some(ref mut dm) = this.mihomo_dialer_modal {
                        dm.search_query = state.read(cx).value().trim().to_ascii_lowercase();
                        cx.notify();
                    }
                }
            });
        self.mihomo_dialer_modal = Some(MihomoDialerModalState {
            sub_id,
            node_name,
            search_input,
            search_query: String::new(),
            _search_sub,
        });
        cx.notify();
    }

    pub fn close_mihomo_dialer_modal(&mut self, cx: &mut Context<Self>) {
        self.mihomo_dialer_modal = None;
        cx.notify();
    }

    pub fn apply_mihomo_dialer_override(
        &mut self,
        sub_id: String,
        node_name: String,
        dialer: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.mihomo_dialer_modal = None;
        self.send_cmd(BackendCmd::SetMihomoNodeDialer {
            sub_id,
            node_name,
            dialer,
        });
        cx.notify();
    }

    pub fn open_mihomo_hop_picker_modal(
        &mut self,
        reason: Option<String>,
        enable_egress_after_pick: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("搜索订阅节点（名称 / 地区 / 协议 / 订阅名）")
        });
        let _search_sub =
            cx.subscribe(&search_input, |this, state, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    if let Some(ref mut pm) = this.mihomo_hop_picker_modal {
                        pm.search_query = state.read(cx).value().trim().to_ascii_lowercase();
                        cx.notify();
                    }
                }
            });
        self.mihomo_hop_picker_modal = Some(MihomoHopPickerModalState {
            reason,
            enable_egress_after_pick,
            search_input,
            search_query: String::new(),
            _search_sub,
        });
        cx.notify();
    }

    pub fn close_mihomo_hop_picker_modal(&mut self, cx: &mut Context<Self>) {
        self.mihomo_hop_picker_modal = None;
        cx.notify();
    }

    pub fn pick_mihomo_hop_from_modal(
        &mut self,
        sub_id: String,
        node_name: String,
        cx: &mut Context<Self>,
    ) {
        let enable_egress = self
            .mihomo_hop_picker_modal
            .as_ref()
            .and_then(|m| m.enable_egress_after_pick);
        self.mihomo_hop_picker_modal = None;
        let same_hop = self.settings.is_using_mihomo_hop()
            && self.settings.mihomo_hop_sub_id == sub_id
            && self.settings.mihomo_hop_node_name == node_name
            && enable_egress.map_or(true, |eg| eg == self.settings.proxy_egress_enabled);
        if same_hop {
            self.set_toast(ToastKind::Ok, format!("已保持当前内置节点「{node_name}」"));
            cx.notify();
            return;
        }
        self.send_cmd(BackendCmd::SetMihomoHopNodeAndApply {
            sub_id,
            node_name,
            enable_egress,
        });
        cx.notify();
    }

    /// 查找当前活跃账号（与后端路由同步逻辑保持一致：IDE 路由器 -> Keyring 邮箱 -> 首个启用账号）。
    pub fn active_account_for_egress_picker(&self) -> Option<&AccountRecord> {
        if let Some(ref aid) = self.ide_router.account_id {
            if let Some(acc) = self.accounts.iter().find(|a| a.id == *aid && !a.disabled) {
                return Some(acc);
            }
        }
        if let Some(ref email) = self.active_keyring_email {
            if let Some(acc) = self
                .accounts
                .iter()
                .find(|a| !a.disabled && a.email.eq_ignore_ascii_case(email))
            {
                return Some(acc);
            }
        }
        self.accounts.iter().find(|a| !a.disabled)
    }

    /// 检测当前活跃账号是否正绑在「与全局前置同名的订阅中转出口」上，若如此返回其 ProxyNode.id。
    pub fn redundant_mihomo_egress_proxy_id(&self) -> Option<String> {
        let acc = self.active_account_for_egress_picker()?;
        let pid = acc.bound_proxy_id.as_deref()?;
        let proxy = self.proxies.iter().find(|p| p.id == pid)?;
        if proxy.is_mihomo()
            && self.settings.has_mihomo_hop()
            && proxy.name.trim() == self.settings.mihomo_hop_node_name.trim()
        {
            return Some(proxy.id.clone());
        }
        None
    }

    pub fn open_account_egress_picker_modal(
        &mut self,
        reason: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("搜索出口节点（名称 / 端口 / 地区 / 出口 IP）")
        });
        let _search_sub =
            cx.subscribe(&search_input, |this, state, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    if let Some(ref mut pm) = this.account_egress_picker_modal {
                        pm.search_query = state.read(cx).value().trim().to_ascii_lowercase();
                        cx.notify();
                    }
                }
            });
        let has_redundant_mihomo = self.redundant_mihomo_egress_proxy_id().is_some();
        self.account_egress_picker_modal = Some(AccountEgressPickerModalState {
            reason,
            scope: AccountEgressRebindScope::ActiveOnly,
            cleanup_redundant_mihomo: has_redundant_mihomo,
            search_input,
            search_query: String::new(),
            _search_sub,
        });
        cx.notify();
    }

    pub fn close_account_egress_picker_modal(&mut self, cx: &mut Context<Self>) {
        self.account_egress_picker_modal = None;
        cx.notify();
    }

    pub fn pick_account_egress_from_modal(
        &mut self,
        target_proxy_id: String,
        cx: &mut Context<Self>,
    ) {
        let (scope, cleanup) = self
            .account_egress_picker_modal
            .as_ref()
            .map(|m| (m.scope, m.cleanup_redundant_mihomo))
            .unwrap_or((AccountEgressRebindScope::ActiveOnly, false));
        let account_id = self
            .active_account_for_egress_picker()
            .map(|a| a.id.clone());
        let cleanup_id = if cleanup {
            self.redundant_mihomo_egress_proxy_id()
        } else {
            None
        };
        self.account_egress_picker_modal = None;
        self.send_cmd(BackendCmd::RebindAccountEgress {
            account_id,
            target_proxy_id,
            scope,
            cleanup_redundant_mihomo_proxy_id: cleanup_id,
        });
        cx.notify();
    }

    pub fn distribute_accounts_to_manual_from_modal(&mut self, cx: &mut Context<Self>) {
        let cleanup = self
            .account_egress_picker_modal
            .as_ref()
            .is_some_and(|m| m.cleanup_redundant_mihomo);
        let cleanup_id = if cleanup {
            self.redundant_mihomo_egress_proxy_id()
        } else {
            None
        };
        self.account_egress_picker_modal = None;
        self.send_cmd(BackendCmd::DistributeAccountsAcrossManualProxies {
            cleanup_redundant_mihomo_proxy_id: cleanup_id,
        });
        cx.notify();
    }

    pub fn open_update_modal(&mut self, cx: &mut Context<Self>) {
        self.update_modal_open = true;
        cx.notify();
    }

    pub fn close_update_modal(&mut self, cx: &mut Context<Self>) {
        self.update_modal_open = false;
        cx.notify();
    }

    pub fn trigger_check_update(&mut self, manual: bool, cx: &mut Context<Self>) {
        if self.update_checking {
            return;
        }
        self.update_checking = true;
        self.send_cmd(BackendCmd::CheckAppUpdate { manual });
        cx.notify();
    }

    pub fn open_import_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("如 ~/.cockpit_tools/accounts、导出的备份 JSON 或文本文件路径")
        });
        let paste_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("粘贴 Cockpit Tools 导出的 JSON（单平台/备份包）或 email----...----1//rt 文本")
        });
        self.import_modal = Some(ImportModalState {
            path_input,
            paste_input,
            error: None,
        });
        cx.notify();
    }

    pub fn open_export_single_modal(&mut self, account_id: String, cx: &mut Context<Self>) {
        let Some(acc) = self.accounts.iter().find(|a| a.id == account_id) else {
            return;
        };
        if acc.token.refresh_token.trim().is_empty() {
            self.set_toast(ToastKind::Err, "该账号缺少 refresh_token，无法导出凭据");
            cx.notify();
            return;
        }
        self.export_modal = Some(ExportModalState {
            account_ids: vec![acc.id.clone()],
            title: acc.email.clone(),
            format: crate::core::importer::ExportCredentialFormat::Json,
        });
        cx.notify();
    }

    pub fn open_export_filtered_modal(&mut self, cx: &mut Context<Self>) {
        let ids: Vec<String> = self
            .filtered_accounts()
            .into_iter()
            .filter(|a| !a.token.refresh_token.trim().is_empty())
            .map(|a| a.id.clone())
            .collect();
        if ids.is_empty() {
            self.set_toast(ToastKind::Err, "当前列表没有可导出的有效账号凭据");
            cx.notify();
            return;
        }
        let title = if ids.len() == 1 {
            self.accounts
                .iter()
                .find(|a| a.id == ids[0])
                .map(|a| a.email.clone())
                .unwrap_or_else(|| "1 个账号".into())
        } else if self.has_active_account_filters() {
            format!("当前筛选 {} 个账号", ids.len())
        } else {
            format!("全部 {} 个账号", ids.len())
        };
        self.export_modal = Some(ExportModalState {
            account_ids: ids,
            title,
            format: crate::core::importer::ExportCredentialFormat::Json,
        });
        cx.notify();
    }

    pub fn close_export_modal(&mut self, cx: &mut Context<Self>) {
        self.export_modal = None;
        cx.notify();
    }

    pub fn set_export_format(
        &mut self,
        format: crate::core::importer::ExportCredentialFormat,
        cx: &mut Context<Self>,
    ) {
        if let Some(ref mut em) = self.export_modal {
            em.format = format;
            cx.notify();
        }
    }

    pub fn export_modal_accounts(&self) -> Vec<&AccountRecord> {
        let Some(ref em) = self.export_modal else {
            return Vec::new();
        };
        em.account_ids
            .iter()
            .filter_map(|id| self.accounts.iter().find(|a| &a.id == id))
            .collect()
    }

    pub fn copy_export_credentials(&mut self, cx: &mut Context<Self>) {
        let Some(format) = self.export_modal.as_ref().map(|m| m.format) else {
            return;
        };
        let refs = self.export_modal_accounts();
        let count = refs.len();
        match crate::core::importer::format_accounts_credentials(&refs, format) {
            Ok(content) => {
                cx.write_to_clipboard(ClipboardItem::new_string(content));
                self.set_toast(
                    ToastKind::Ok,
                    format!("已复制 {} 个账号凭据（{}）", count, format.label()),
                );
            }
            Err(e) => {
                self.set_toast(ToastKind::Err, e.to_string());
            }
        }
        cx.notify();
    }

    pub fn save_export_credentials_to_file(&mut self, cx: &mut Context<Self>) {
        let Some(ref em) = self.export_modal else {
            return;
        };
        if em.account_ids.is_empty() {
            self.set_toast(ToastKind::Err, "没有可导出的账号");
            cx.notify();
            return;
        }
        self.send_cmd(BackendCmd::ExportAccountsToFile {
            account_ids: em.account_ids.clone(),
            format: em.format,
        });
        cx.notify();
    }

    pub fn set_import_quick_path(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ref mut im) = self.import_modal {
            im.path_input = cx.new(|cx| InputState::new(window, cx).default_value(path.to_string()));
            im.error = None;
            cx.notify();
        }
    }

    pub fn set_proxy_batch_quick_path(
        &mut self,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(ref mut pm) = self.proxy_modal {
            pm.batch_text = cx.new(|cx| InputState::new(window, cx).default_value(path.to_string()));
            pm.error = None;
            cx.notify();
        }
    }

    pub fn open_proxy_modal(
        &mut self,
        editing: Option<&ProxyNode>,
        batch_mode: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::bridge::upstream::{UpstreamScheme, parse_upstream_url};

        let next_port = if let Some(n) = editing {
            n.local_port
        } else {
            let used: HashSet<u16> = self.proxies.iter().map(|p| p.local_port).collect();
            (BRIDGE_PORT_MIN..=BRIDGE_PORT_MAX)
                .find(|p| !used.contains(p))
                .unwrap_or(BRIDGE_PORT_MIN)
        };
        let default_hop = editing
            .and_then(|n| n.local_hop.clone())
            .unwrap_or_else(|| self.settings.default_local_hop.clone());
        let parsed_existing = editing.and_then(|n| parse_upstream_url(&n.upstream_url).ok());

        let smart_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("粘贴 socks://base64@...#名称、socks5://... 或 host:port:user:pass 自动拆填")
        });
        let _smart_sub = cx.subscribe_in(
            &smart_input,
            window,
            |this, state, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Change) {
                    let raw = state.read(cx).value().to_string();
                    this.apply_smart_proxy_text(&raw, false, window, cx);
                }
            },
        );
        let host = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("IPv4 / IPv6 / 域名")
                .default_value(
                    parsed_existing
                        .as_ref()
                        .map(|p| p.host.clone())
                        .unwrap_or_default(),
                )
        });
        let port = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("12324")
                .default_value(
                    parsed_existing
                        .as_ref()
                        .map(|p| p.port.to_string())
                        .unwrap_or_default(),
                )
        });
        let username = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("可选用户名")
                .default_value(
                    parsed_existing
                        .as_ref()
                        .and_then(|p| p.username.clone())
                        .unwrap_or_default(),
                )
        });
        let password = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("可选密码")
                .default_value(
                    parsed_existing
                        .as_ref()
                        .and_then(|p| p.password.clone())
                        .unwrap_or_default(),
                )
        });
        let name = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("如 us-home-v4（留空自动取主机）")
                .default_value(editing.map(|n| n.name.clone()).unwrap_or_default())
        });
        let local_port = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("10900")
                .default_value(next_port.to_string())
        });
        let external_port = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("可选：关联本机 108XX 端口")
                .default_value(
                    editing
                        .and_then(|n| n.external_port)
                        .map(|p| p.to_string())
                        .unwrap_or_default(),
                )
        });
        let local_hop = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("127.0.0.1:10808（留空直连）")
                .default_value(default_hop)
        });
        let nature = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("如 US 家宽 v6 / DE 机房 v4")
                .default_value(editing.map(|n| n.nature.clone()).unwrap_or_default())
        });
        let batch_text = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(r"粘贴 socks://base64@...#名称、socks5://...、host:port:user:pass 或 JSON 路径")
        });
        self.proxy_modal = Some(ProxyModalState {
            editing_id: editing.map(|n| n.id.clone()),
            smart_input,
            smart_hint: None,
            auto_filled_name: None,
            scheme: parsed_existing
                .as_ref()
                .map(|p| p.scheme)
                .unwrap_or(UpstreamScheme::Socks5),
            host,
            port,
            username,
            password,
            name,
            local_port,
            external_port,
            local_hop,
            nature,
            batch_text,
            batch_mode,
            bridge_mode: editing.map(|n| n.bridge_mode).unwrap_or(BridgeMode::Managed),
            prefer_ipv6_local_dns: editing.is_some_and(|n| n.prefer_ipv6_local_dns),
            error: None,
            _smart_sub,
        });
        cx.notify();
    }

    /// 识别粘贴的任意代理字符串（含 v2ray Base64 `socks://b64@host:port#remark`），实时自动拆填到表单各栏。
    pub fn apply_smart_proxy_text(
        &mut self,
        raw: &str,
        sync_smart_input: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let trimmed = raw.trim();
        let Some(ref mut modal) = self.proxy_modal else {
            return;
        };
        if sync_smart_input {
            let v = trimmed.to_string();
            modal
                .smart_input
                .update(cx, |s, cx| s.set_value(v, window, cx));
        }
        if trimmed.is_empty() {
            modal.smart_hint = None;
            cx.notify();
            return;
        }
        match crate::bridge::upstream::parse_upstream_url(trimmed) {
            Ok(parsed) => {
                modal.scheme = parsed.scheme;
                let h = parsed.host.clone();
                let p = parsed.port.to_string();
                let u = parsed.username.clone().unwrap_or_default();
                let pw = parsed.password.clone().unwrap_or_default();
                modal.host.update(cx, |s, cx| s.set_value(h, window, cx));
                modal.port.update(cx, |s, cx| s.set_value(p, window, cx));
                modal
                    .username
                    .update(cx, |s, cx| s.set_value(u, window, cx));
                modal
                    .password
                    .update(cx, |s, cx| s.set_value(pw, window, cx));

                if let Some(ref rem) = parsed.remark {
                    let cur_name = modal.name.read(cx).value().trim().to_string();
                    let can_replace = cur_name.is_empty()
                        || modal
                            .auto_filled_name
                            .as_deref()
                            .is_some_and(|prev| prev == cur_name);
                    if can_replace {
                        let r = rem.clone();
                        modal
                            .name
                            .update(cx, |s, cx| s.set_value(r.clone(), window, cx));
                        modal.auto_filled_name = Some(r);
                    }
                }

                let mut summary = format!(
                    "已识别 {} · {}:{}",
                    parsed.scheme.label(),
                    parsed.host,
                    parsed.port
                );
                if parsed.is_ipv6() {
                    summary.push_str(" (IPv6)");
                }
                if let Some(ref u) = parsed.username {
                    summary.push_str(&format!(" · 鉴权 {u}"));
                }
                if let Some(ref r) = parsed.remark {
                    summary.push_str(&format!(" · 名称 {r}"));
                }
                modal.smart_hint = Some((true, summary));
                modal.error = None;
            }
            Err(_) => {
                modal.smart_hint = Some((
                    false,
                    "暂未匹配完整代理格式（支持 socks://base64@...#名、socks5://...、host:port:user:pass）"
                        .into(),
                ));
            }
        }
        cx.notify();
    }

    pub fn paste_smart_proxy_from_clipboard(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            self.set_toast(ToastKind::Err, "剪贴板为空或不包含文本");
            cx.notify();
            return;
        };
        if self.proxy_modal.as_ref().is_some_and(|m| m.batch_mode) {
            if let Some(ref mut pm) = self.proxy_modal {
                pm.batch_text
                    .update(cx, |s, cx| s.set_value(text, window, cx));
                pm.error = None;
            }
            cx.notify();
            return;
        }
        self.apply_smart_proxy_text(&text, true, window, cx);
    }

    pub fn submit_proxy_modal(&mut self, cx: &mut Context<Self>) {
        let Some(ref mut modal) = self.proxy_modal else {
            return;
        };
        if modal.batch_mode {
            let raw = modal.batch_text.read(cx).value().trim().to_string();
            if raw.is_empty() {
                modal.error = Some("请填写 registry.json / relays.json 路径或代理文本".into());
                cx.notify();
                return;
            }
            let content = if PathBuf::from(&raw).is_file() {
                match std::fs::read_to_string(&raw) {
                    Ok(s) => s,
                    Err(e) => {
                        modal.error = Some(format!("读取文件失败: {e}"));
                        cx.notify();
                        return;
                    }
                }
            } else {
                raw
            };
            self.proxy_modal = None;
            self.send_cmd(BackendCmd::ImportProxiesText(content));
            cx.notify();
            return;
        }

        let mut name = modal.name.read(cx).value().trim().to_string();
        let port_str = modal.local_port.read(cx).value().trim().to_string();
        let ext_str = modal.external_port.read(cx).value().trim().to_string();
        let host_raw = modal.host.read(cx).value().trim().to_string();
        let upstream_port_str = modal.port.read(cx).value().trim().to_string();
        let user_raw = modal.username.read(cx).value().trim().to_string();
        let pass_raw = modal.password.read(cx).value().trim().to_string();
        let hop = modal.local_hop.read(cx).value().trim().to_string();
        let nature = modal.nature.read(cx).value().trim().to_string();

        let Ok(local_port) = port_str.parse::<u16>() else {
            modal.error = Some("内置监听端口必须是有效数字 (10900-10999)".into());
            cx.notify();
            return;
        };
        let external_port = if ext_str.is_empty() {
            None
        } else {
            match ext_str.parse::<u16>() {
                Ok(p) => Some(p),
                Err(_) => {
                    modal.error = Some("关联的外部 108XX 端口必须是有效数字".into());
                    cx.notify();
                    return;
                }
            }
        };

        let upstream = if modal.bridge_mode == BridgeMode::External {
            if external_port.is_none() {
                modal.error = Some("选择「复用已有端口」模式时请填写对应的本机代理端口号".into());
                cx.notify();
                return;
            }
            if name.is_empty() {
                name = format!("local-{}", external_port.unwrap());
            }
            format!("socks5://127.0.0.1:{}", external_port.unwrap())
        } else {
            // 托管模式：若用户把完整代理串直接贴进了「主机」框，也自动兜底解析
            let built = if host_raw.contains("://")
                || host_raw.contains('@')
                || (upstream_port_str.is_empty() && host_raw.contains(':'))
            {
                match crate::bridge::upstream::parse_upstream_url(&host_raw) {
                    Ok(p) => p,
                    Err(e) => {
                        modal.error = Some(format!("代理地址解析失败: {e}"));
                        cx.notify();
                        return;
                    }
                }
            } else {
                let clean_host = host_raw
                    .trim_start_matches('[')
                    .trim_end_matches(']')
                    .trim()
                    .to_string();
                if clean_host.is_empty() {
                    modal.error = Some("请填写上游代理主机，或在顶部「智能识别」粘贴代理链接".into());
                    cx.notify();
                    return;
                }
                let Ok(up_port) = upstream_port_str.parse::<u16>() else {
                    modal.error = Some("上游代理端口必须是有效数字 (1-65535)".into());
                    cx.notify();
                    return;
                };
                crate::bridge::upstream::ParsedUpstream {
                    scheme: modal.scheme,
                    host: clean_host,
                    port: up_port,
                    username: (!user_raw.is_empty()).then_some(user_raw),
                    password: (!pass_raw.is_empty()).then_some(pass_raw),
                    remark: None,
                }
            };
            if name.is_empty() {
                name = built
                    .remark
                    .clone()
                    .unwrap_or_else(|| format!("{}:{}", built.host, built.port));
            }
            built.to_canonical_url()
        };

        let existing = modal
            .editing_id
            .as_deref()
            .and_then(|id| self.proxies.iter().find(|p| p.id == id))
            .cloned();

        let node = ProxyNode {
            id: existing
                .as_ref()
                .map(|p| p.id.clone())
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
            name,
            local_port,
            upstream_url: upstream,
            local_hop: if hop.is_empty() { None } else { Some(hop) },
            prefer_ipv6_local_dns: modal.prefer_ipv6_local_dns,
            nature,
            enabled: existing.as_ref().map(|p| p.enabled).unwrap_or(true),
            bridge_mode: modal.bridge_mode,
            external_port,
            country_code: existing.as_ref().and_then(|p| p.country_code.clone()),
            isp: existing.as_ref().and_then(|p| p.isp.clone()),
            external_relay: existing.as_ref().and_then(|p| p.external_relay.clone()),
            source: existing
                .as_ref()
                .map(|p| p.source.clone())
                .unwrap_or_else(|| "manual".into()),
            last_egress_ip: existing.as_ref().and_then(|p| p.last_egress_ip.clone()),
            last_latency_ms: existing.as_ref().and_then(|p| p.last_latency_ms),
            hk_redirected: existing.as_ref().and_then(|p| p.hk_redirected),
            last_checked_at: existing.as_ref().and_then(|p| p.last_checked_at),
            last_error: existing.as_ref().and_then(|p| p.last_error.clone()),
            notes: existing.map(|p| p.notes).unwrap_or_default(),
        };
        self.proxy_modal = None;
        self.send_cmd(BackendCmd::UpsertProxy(node));
        cx.notify();
    }

    pub fn submit_settings(&mut self, cx: &mut Context<Self>) {
        let mut next = self.settings.clone();
        next.default_local_hop = self
            .settings_form
            .default_local_hop
            .read(cx)
            .value()
            .trim()
            .to_string();
        next.browser_registry_path = self
            .settings_form
            .browser_registry_path
            .read(cx)
            .value()
            .trim()
            .to_string();
        next.hub_version = self
            .settings_form
            .hub_version
            .read(cx)
            .value()
            .trim()
            .to_string();
        next.hub_cl = self
            .settings_form
            .hub_cl
            .read(cx)
            .value()
            .trim()
            .to_string();
        next.agy_executable = self
            .settings_form
            .agy_executable
            .read(cx)
            .value()
            .trim()
            .to_string();
        next.antigravity_classic_executable = self
            .settings_form
            .antigravity_classic_executable
            .read(cx)
            .value()
            .trim()
            .to_string();
        next.antigravity_ide_executable = self
            .settings_form
            .antigravity_ide_executable
            .read(cx)
            .value()
            .trim()
            .to_string();
        next.camoufox_executable = self
            .settings_form
            .camoufox_executable
            .read(cx)
            .value()
            .trim()
            .to_string();
        next.browser_profiles_dir = self
            .settings_form
            .browser_profiles_dir
            .read(cx)
            .value()
            .trim()
            .to_string();
        next.default_workspace_dir = self
            .settings_form
            .default_workspace_dir
            .read(cx)
            .value()
            .trim()
            .to_string();
        if let Ok(cd) = self
            .settings_form
            .switch_cooldown_minutes
            .read(cx)
            .value()
            .trim()
            .parse::<u32>()
        {
            next.switch_cooldown_minutes = cd;
        }
        if let Ok(rp) = self
            .settings_form
            .ide_router_port
            .read(cx)
            .value()
            .trim()
            .parse::<u16>()
        {
            if rp > 0 {
                next.ide_router_port = rp;
            }
        }
        if let Ok(acs) = self
            .settings_form
            .auto_switch_cooldown_secs
            .read(cx)
            .value()
            .trim()
            .parse::<u64>()
        {
            next.auto_switch_cooldown_secs = acs.max(30);
        }
        let raw_feed = self
            .settings_form
            .update_feed_url
            .read(cx)
            .value()
            .trim()
            .to_string();
        next.update_feed_url = if raw_feed.is_empty() {
            crate::core::models::DEFAULT_UPDATE_FEED_URL.to_string()
        } else {
            raw_feed
        };
        let raw_mirror = self
            .settings_form
            .github_download_mirror
            .read(cx)
            .value()
            .trim()
            .to_string();
        next.github_download_mirror =
            crate::core::updater::normalize_github_mirror_setting(&raw_mirror);
        self.settings = next.clone();
        self.send_cmd(BackendCmd::SaveSettings(next));
        cx.notify();
    }

    pub fn set_github_download_mirror(
        &mut self,
        raw: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let norm = crate::core::updater::normalize_github_mirror_setting(raw);
        let label = crate::core::updater::github_mirror_display_label(&norm);
        self.settings.github_download_mirror = norm.clone();
        self.settings_form
            .github_download_mirror
            .update(cx, |st, cx| {
                st.set_value(norm, window, cx);
            });
        self.send_cmd(BackendCmd::SaveSettings(self.settings.clone()));
        self.set_toast(ToastKind::Ok, format!("下载通道已切换为：{label}"));
        cx.notify();
    }

    pub fn add_custom_route_rule(
        &mut self,
        target: RouteRuleTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let domain = normalize_custom_domain(&self.rule_domain_draft);
        if domain.is_empty() {
            self.set_toast(ToastKind::Err, "请先输入有效域名（如 aliyun.com / github.com）");
            cx.notify();
            return;
        }
        if target != RouteRuleTarget::Account && is_core_protected_domain(&domain) {
            self.set_toast(
                ToastKind::Err,
                format!("{domain} 属于 Google 核心受保护域，仅允许走账号出口"),
            );
            cx.notify();
            return;
        }
        // 先从全部规则桶去重移除，避免同一域名同时存在于多栏造成冲突
        self.settings.ide_split_extra_account_domains =
            remove_domain_rule(&self.settings.ide_split_extra_account_domains, &domain);
        self.settings.ide_split_hop_domains =
            remove_domain_rule(&self.settings.ide_split_hop_domains, &domain);
        self.settings.ide_split_direct_domains =
            remove_domain_rule(&self.settings.ide_split_direct_domains, &domain);
        self.settings.ide_split_bypass_domains =
            remove_domain_rule(&self.settings.ide_split_bypass_domains, &domain);

        let target_label = match target {
            RouteRuleTarget::Account => {
                self.settings.ide_split_extra_account_domains =
                    add_domain_rule(&self.settings.ide_split_extra_account_domains, &domain);
                "账号出口"
            }
            RouteRuleTarget::Hop => {
                self.settings.ide_split_hop_domains =
                    add_domain_rule(&self.settings.ide_split_hop_domains, &domain);
                "前置代理"
            }
            RouteRuleTarget::Direct => {
                self.settings.ide_split_direct_domains =
                    add_domain_rule(&self.settings.ide_split_direct_domains, &domain);
                "本机直连"
            }
        };
        let suffix = if self.settings.ide_route_mode.eq_ignore_ascii_case("global") {
            "（已保存，切回智能分流后生效）"
        } else {
            ""
        };
        self.set_toast(
            ToastKind::Ok,
            format!("已将 {domain} 加入「{target_label}」规则{suffix}"),
        );
        self.rule_domain_draft.clear();
        self.rule_domain_input
            .update(cx, |state, cx| state.set_value("", window, cx));
        self.send_cmd(BackendCmd::SaveSettings(self.settings.clone()));
        cx.notify();
    }

    pub fn remove_custom_route_rule(
        &mut self,
        target: RouteRuleTarget,
        domain: &str,
        cx: &mut Context<Self>,
    ) {
        match target {
            RouteRuleTarget::Account => {
                self.settings.ide_split_extra_account_domains =
                    remove_domain_rule(&self.settings.ide_split_extra_account_domains, domain);
            }
            RouteRuleTarget::Hop => {
                self.settings.ide_split_hop_domains =
                    remove_domain_rule(&self.settings.ide_split_hop_domains, domain);
                self.settings.ide_split_bypass_domains =
                    remove_domain_rule(&self.settings.ide_split_bypass_domains, domain);
            }
            RouteRuleTarget::Direct => {
                self.settings.ide_split_direct_domains =
                    remove_domain_rule(&self.settings.ide_split_direct_domains, domain);
                self.settings.ide_split_bypass_domains =
                    remove_domain_rule(&self.settings.ide_split_bypass_domains, domain);
            }
        }
        self.set_toast(ToastKind::Ok, format!("已移除自定义规则 {domain}"));
        self.send_cmd(BackendCmd::SaveSettings(self.settings.clone()));
        cx.notify();
    }

    pub fn trigger_switch(
        &mut self,
        account_id: String,
        target: SwitchTarget,
        launch: bool,
        agy_continue: bool,
        cx: &mut Context<Self>,
    ) {
        self.switching_account = Some(account_id.clone());
        self.send_cmd(BackendCmd::SwitchAccount {
            account_id,
            opts: SwitchOptions {
                target,
                launch_after_switch: launch,
                agy_continue,
                force_if_agy_running: true,
            },
        });
        cx.notify();
    }

    pub fn trigger_refresh_quota(&mut self, account_id: String, cx: &mut Context<Self>) {
        self.refreshing_accounts.insert(account_id.clone());
        self.send_cmd(BackendCmd::RefreshSingleQuota(account_id));
        cx.notify();
    }

    pub fn trigger_probe_proxy(&mut self, proxy_id: String, cx: &mut Context<Self>) {
        self.probing_proxies.insert(proxy_id.clone());
        self.send_cmd(BackendCmd::ProbeProxy(proxy_id));
        cx.notify();
    }

    pub fn trigger_mihomo_nodes_delay_test(
        &mut self,
        targets: Vec<(String, String)>,
        cx: &mut Context<Self>,
    ) {
        if self.mihomo_delay_testing {
            return;
        }
        self.mihomo_delay_testing = true;
        self.send_cmd(BackendCmd::TestMihomoNodesDelays(targets));
        cx.notify();
    }

    pub fn open_oauth_url_in_browser(&mut self, cx: &mut Context<Self>) {
        if let Some(ref m) = self.oauth_modal {
            if let Some(ref u) = m.auth_url {
                if let Err(e) = open_url_in_browser(u) {
                    self.set_toast(ToastKind::Err, e.to_string());
                    cx.notify();
                }
            }
        }
    }

    pub fn open_oauth_url_in_camoufox(&mut self, cx: &mut Context<Self>) {
        let Some(ref m) = self.oauth_modal else {
            return;
        };
        let Some(auth_url) = m.auth_url.clone() else {
            return;
        };
        let proxy_id = if self.settings.proxy_egress_enabled {
            let Some(pid) = m.selected_proxy_id.clone() else {
                return;
            };
            pid
        } else {
            m.selected_proxy_id.clone().unwrap_or_default()
        };
        let local_port = m.local_port.unwrap_or(0);
        self.send_cmd(BackendCmd::OpenOAuthInBrowser {
            proxy_id,
            local_port,
            auth_url,
        });
        cx.notify();
    }

    pub fn trigger_open_account_browser(
        &mut self,
        account_id: String,
        url: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.send_cmd(BackendCmd::OpenAccountBrowser { account_id, url });
        cx.notify();
    }

    pub fn trigger_verify_account_in_browser(
        &mut self,
        account_id: String,
        cx: &mut Context<Self>,
    ) {
        self.refreshing_accounts.insert(account_id.clone());
        self.send_cmd(BackendCmd::VerifyAccountInBrowser(account_id));
        cx.notify();
    }

    /// 在账号专属隔离浏览器中打开 Google 地区关联修改表单（处理 UNSUPPORTED_LOCATION / 送中）。
    pub fn trigger_change_region_in_browser(
        &mut self,
        account_id: String,
        cx: &mut Context<Self>,
    ) {
        self.trigger_open_account_browser(
            account_id,
            Some(crate::core::browser::COUNTRY_ASSOCIATION_URL.into()),
            cx,
        );
    }

    /// 乐观切换账号收藏（星标）状态并持久化至 SQLite。
    pub fn toggle_account_starred(&mut self, account_id: String, cx: &mut Context<Self>) {
        let mut next = None;
        if let Some(acc) = self.accounts.iter_mut().find(|a| a.id == account_id) {
            acc.starred = !acc.starred;
            next = Some(acc.starred);
        }
        if let Some(starred) = next {
            self.send_cmd(BackendCmd::ToggleAccountStarred {
                account_id,
                starred,
            });
            cx.notify();
        }
    }

    /// 供「账号 / 代理桥 / 日志」页内筛选栏右侧复用的紧凑搜索框（从全局顶栏迁出，彻底消除顶栏窄屏重叠）。
    pub fn render_search_box(&self, this: &Entity<Self>, palette: &Palette) -> impl IntoElement {
        let this_clear = this.clone();
        let has_query = !self.search_query.is_empty();
        h_flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(4.))
            .child(div().w(px(210.)).child(Input::new(&self.search_input)))
            .when(has_query, |el| {
                el.child(
                    div()
                        .id("btn-clear-search")
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(24.))
                        .rounded_full()
                        .bg(palette.subtle_bg)
                        .border_1()
                        .border_color(palette.border)
                        .cursor_pointer()
                        .hover(|s| s.bg(palette.card_solid_bg))
                        .on_click(move |_, window, cx| {
                            let _ = this_clear.update(cx, |w, cx| {
                                w.clear_search(window, cx);
                            });
                        })
                        .child(lucide_icon(CatalogIcon::X, 11.5, palette.text_muted)),
                )
            })
    }

    fn render_topbar(&self, this: &Entity<Self>, palette: &Palette) -> impl IntoElement {
        let hop_direct = self.settings.default_local_hop.trim().is_empty();
        let hop_ok = hop_direct || self.hop_status.online;
        let router_ok = if self.settings.proxy_egress_enabled {
            self.ide_router.listening && self.ide_router.proxy_name.is_some()
        } else if hop_direct {
            true
        } else {
            self.ide_router.listening && self.hop_status.online
        };
        let top_route_label = if !self.settings.proxy_egress_enabled && hop_direct {
            "直连".to_string()
        } else if !self.settings.proxy_egress_enabled {
            format!(":{} · 前置", self.ide_router.port)
        } else {
            format!(":{}", self.ide_router.port)
        };

        let nav_group_item = |id: &'static str,
                              label: &'static str,
                              icon: CatalogIcon,
                              active: bool,
                              target_tab: NavTab| {
            let this_nav = this.clone();
            raised_nav_btn(active, palette)
                .id(id)
                .test_support()
                .on_click(move |_, window, cx| {
                    let _ = this_nav.update(cx, |w, cx| {
                        w.switch_tab(target_tab, window, cx);
                    });
                })
                .child(lucide_icon(
                    icon,
                    14.,
                    if active {
                        palette.text_primary
                    } else {
                        palette.text_muted
                    },
                ))
                .child(label)
        };

        let this_brand = this.clone();
        let this_route_pill = this.clone();
        let this_privacy = this.clone();
        let this_events_btn = this.clone();
        let this_settings_btn = this.clone();
        let this_theme = this.clone();
        let privacy_masked = self.is_privacy_masked();

        let in_network = matches!(self.tab, NavTab::Proxies | NavTab::Mihomo | NavTab::Routing);
        let in_client = matches!(self.tab, NavTab::IdeEnhance | NavTab::Cli);
        let in_protocols = matches!(self.tab, NavTab::Acp | NavTab::Mcp | NavTab::GeminiBridge);
        let in_settings = self.tab == NavTab::Settings;
        let in_events = self.tab == NavTab::Events;

        // 居中 5 主导航轨道
        let nav_track = h_flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(4.))
            .p(px(4.))
            .rounded_xl()
            .bg(palette.nav_track_bg)
            .border_1()
            .border_color(palette.border)
            .child(nav_group_item(
                "nav-dashboard",
                "总览",
                CatalogIcon::LayoutDashboard,
                self.tab == NavTab::Dashboard,
                NavTab::Dashboard,
            ))
            .child(nav_group_item(
                "nav-accounts",
                "账号",
                CatalogIcon::Users,
                self.tab == NavTab::Accounts,
                NavTab::Accounts,
            ))
            .child(nav_group_item(
                "nav-network",
                "网络",
                CatalogIcon::Waypoints,
                in_network,
                self.last_network_tab,
            ))
            .child(nav_group_item(
                "nav-client",
                "客户端",
                CatalogIcon::Monitor,
                in_client,
                self.last_client_tab,
            ))
            .child(nav_group_item(
                "nav-protocols",
                "协议接入",
                CatalogIcon::Plug,
                in_protocols,
                self.last_protocol_tab,
            ));

        // 三段式左区（flex_1 靠左，保证中间 nav_track 绝对视觉居中）
        let left = h_flex()
            .flex_1()
            .min_w(px(130.))
            .items_center()
            .child(
                h_flex()
                    .id("nav-brand")
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(8.))
                    .cursor_pointer()
                    .on_click(move |_, window, cx| {
                        let _ = this_brand.update(cx, |w, cx| {
                            w.switch_tab(NavTab::Dashboard, window, cx);
                        });
                    })
                    .child(brand_logo(28., palette))
                    .child(
                        div()
                            .text_size(px(14.5))
                            .font_weight(FontWeight::BOLD)
                            .text_color(palette.text_primary)
                            .child("agy-route"),
                    ),
            );

        // 三段式右区（flex_1 靠右，保底最小宽度确保隐私/日志/设置/主题图标绝不裁切）
        let mut right = h_flex()
            .flex_1()
            .min_w(px(244.))
            .justify_end()
            .items_center()
            .gap(px(7.));

        // 实时路由端口状态灯（点击跳转「网络 → 出站分流」）
        right = right.child(
            pill_btn_base(in_network && self.tab == NavTab::Routing, palette)
                .id("top-route-status")
                .test_support()
                .on_click(move |_, window, cx| {
                    let _ = this_route_pill.update(cx, |w, cx| {
                        w.switch_tab(NavTab::Routing, window, cx);
                    });
                })
                .child(status_dot(
                    if router_ok && hop_ok {
                        palette.status_ok
                    } else {
                        palette.status_warn
                    },
                    true,
                    7.,
                ))
                .child(top_route_label),
        );

        // 发现新版本时，顶栏优雅展示可点击的升级提醒胶囊
        if let Some(ref info) = self.update_info {
            if info.has_update {
                let this_upd = this.clone();
                let ver_label = format!("更新 v{}", info.latest_version);
                right = right.child(
                    h_flex()
                        .id("top-update-pill")
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(5.))
                        .h(px(28.))
                        .px(px(9.))
                        .rounded_full()
                        .bg(palette.ok_tint)
                        .border_1()
                        .border_color(palette.status_ok.opacity(0.45))
                        .cursor_pointer()
                        .hover(|s| s.opacity(0.9))
                        .text_size(px(11.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.status_ok)
                        .on_click(move |_, _, cx| {
                            let _ = this_upd.update(cx, |w, cx| {
                                w.open_update_modal(cx);
                            });
                        })
                        .child(lucide_icon(CatalogIcon::Download, 11.5, palette.status_ok))
                        .child(ver_label),
                );
            }
        }

        // 右置图标 1：账号一键遮蔽（隐私模式，Ctrl/Cmd+Shift+M）
        right = right.child(
            round_icon_btn_base(privacy_masked, palette)
                .id("btn-toggle-privacy-mask")
                .test_support()
                .on_click(move |_, _, cx| {
                    let _ = this_privacy.update(cx, |w, cx| {
                        w.toggle_privacy_mask(cx);
                    });
                })
                .child(lucide_icon(
                    if privacy_masked {
                        CatalogIcon::EyeOff
                    } else {
                        CatalogIcon::Eye
                    },
                    15.,
                    if privacy_masked {
                        palette.text_primary
                    } else {
                        palette.text_muted
                    },
                )),
        );

        // 右置图标 2：日志（再次点击关闭并返回原主页）
        right = right.child(
            round_icon_btn_base(in_events, palette)
                .id("nav-events")
                .test_support()
                .on_click(move |_, window, cx| {
                    let _ = this_events_btn.update(cx, |w, cx| {
                        let next = if w.tab == NavTab::Events {
                            w.last_main_tab
                        } else {
                            NavTab::Events
                        };
                        w.switch_tab(next, window, cx);
                    });
                })
                .child(lucide_icon(
                    CatalogIcon::FileText,
                    15.,
                    if in_events {
                        palette.text_primary
                    } else {
                        palette.text_muted
                    },
                )),
        );

        // 右置图标 3：设置（再次点击关闭并返回原主页）
        right = right.child(
            round_icon_btn_base(in_settings, palette)
                .id("nav-settings")
                .test_support()
                .on_click(move |_, window, cx| {
                    let _ = this_settings_btn.update(cx, |w, cx| {
                        let next = if w.tab == NavTab::Settings {
                            w.last_main_tab
                        } else {
                            NavTab::Settings
                        };
                        w.switch_tab(next, window, cx);
                    });
                })
                .child(lucide_icon(
                    CatalogIcon::Settings,
                    15.,
                    if in_settings {
                        palette.text_primary
                    } else {
                        palette.text_muted
                    },
                )),
        );

        // 右置图标 4：昼夜主题切换
        right = right.child(
            round_icon_btn_base(false, palette)
                .id("btn-toggle-theme")
                .test_support()
                .on_click(move |_, _, cx| {
                    let _ = this_theme.update(cx, |w, cx| {
                        w.settings.theme = if w.is_dark() {
                            "light".into()
                        } else {
                            "dark".into()
                        };
                        theme::install(w.is_dark(), cx);
                        w.send_cmd(BackendCmd::SaveSettings(w.settings.clone()));
                        cx.notify();
                    });
                })
                .child(lucide_icon(
                    if self.is_dark() {
                        CatalogIcon::Sun
                    } else {
                        CatalogIcon::Moon
                    },
                    15.,
                    palette.text_muted,
                )),
        );

        h_flex()
            .w_full()
            .h(px(56.))
            .flex_shrink_0()
            .px(px(18.))
            .py(px(8.))
            .items_center()
            .justify_between()
            .gap(px(12.))
            .bg(palette.topbar_bg)
            .border_b_1()
            .border_color(palette.topbar_border)
            .child(left)
            .child(nav_track)
            .child(right)
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(ref mut om) = self.onboarding_modal {
            if !om.hop_input_synced {
                let init_val = om.default_local_hop.clone();
                om.hop_input_synced = true;
                self.onboarding_hop_input
                    .update(cx, |state, cx| state.set_value(init_val, window, cx));
            }
        }
        let palette = Palette::for_mode(self.is_dark());
        let this = cx.entity();

        let sub_tab_bar = |items: &[(&'static str, &'static str, NavTab)]| {
            let mut bar = pill_track(&palette);
            for (id, label, target) in items {
                let active = self.tab == *target;
                let this_st = this.clone();
                let t = *target;
                bar = bar.child(
                    div()
                        .id(*id)
                        .test_support()
                        .px(px(12.))
                        .py(px(4.5))
                        .rounded_md()
                        .bg(if active {
                            palette.card_solid_bg
                        } else {
                            Hsla::transparent_black()
                        })
                        .cursor_pointer()
                        .text_size(px(12.))
                        .font_weight(if active {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(if active {
                            palette.accent_indigo
                        } else {
                            palette.text_secondary
                        })
                        .on_click(move |_, window, cx| {
                            let _ = this_st.update(cx, |w, cx| {
                                w.switch_tab(t, window, cx);
                            });
                        })
                        .child(*label),
                );
            }
            h_flex().w_full().flex_shrink_0().items_center().child(bar)
        };

        let network_header_bar = || {
            let hop_raw = self.settings.default_local_hop.trim().to_string();
            let hop_direct = hop_raw.is_empty();
            let using_mihomo_hop = self.settings.is_using_mihomo_hop();
            let has_mihomo_hop = self.settings.has_mihomo_hop();
            let mihomo_hop_addr = AppSettings::mihomo_hop_addr();
            let hop_ok = hop_direct
                || self.hop_status.online
                || (using_mihomo_hop && self.mihomo.hop_active);

            let egress_enabled = self.settings.proxy_egress_enabled;
            let this_egress_toggle = this.clone();
            let this_hop_direct = this.clone();
            let this_hop_mihomo = this.clone();
            let this_hop_recheck = this.clone();
            let this_hop_cfg = this.clone();

            let mut hop_quick_pills = h_flex().items_center().gap(px(4.));
            hop_quick_pills = hop_quick_pills.child(
                div()
                    .id("net-hop-direct")
                    .px(px(7.))
                    .py(px(2.5))
                    .rounded_md()
                    .bg(if hop_direct {
                        palette.indigo_tint
                    } else {
                        palette.subtle_bg
                    })
                    .cursor_pointer()
                    .text_size(px(10.5))
                    .font_weight(if hop_direct {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(if hop_direct {
                        palette.accent_indigo
                    } else {
                        palette.text_muted
                    })
                    .on_click(move |_, _, cx| {
                        let _ = this_hop_direct.update(cx, |w, _| {
                            w.send_cmd(BackendCmd::SwitchLocalHopMode {
                                addr: String::new(),
                                sync_manual_nodes: true,
                            });
                        });
                    })
                    .child("直连"),
            );

            hop_quick_pills = hop_quick_pills.child(
                div()
                    .id("net-hop-mihomo")
                    .px(px(7.))
                    .py(px(2.5))
                    .rounded_md()
                    .bg(if using_mihomo_hop {
                        palette.ok_tint
                    } else {
                        palette.subtle_bg
                    })
                    .cursor_pointer()
                    .text_size(px(10.5))
                    .font_weight(if using_mihomo_hop {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(if using_mihomo_hop {
                        palette.status_ok
                    } else {
                        palette.text_muted
                    })
                    .on_click(move |_, window, cx| {
                        let _ = this_hop_mihomo.update(cx, |w, cx| {
                            if w.settings.has_mihomo_hop() && !w.settings.is_using_mihomo_hop() {
                                w.send_cmd(BackendCmd::SwitchLocalHopMode {
                                    addr: AppSettings::mihomo_hop_addr(),
                                    sync_manual_nodes: true,
                                });
                            } else {
                                w.open_mihomo_hop_picker_modal(
                                    Some("选择 1 个订阅节点作为内置全局前置（替代本机 Clash）：".into()),
                                    None,
                                    window,
                                    cx,
                                );
                            }
                        });
                    })
                    .child(if has_mihomo_hop {
                        if using_mihomo_hop {
                            "内置(换节点)"
                        } else {
                            "内置"
                        }
                    } else {
                        "内置(选节点)"
                    }),
            );

            for (idx, cand) in self
                .detected_local_hops
                .iter()
                .filter(|c| !c.addr.eq_ignore_ascii_case(&mihomo_hop_addr))
                .take(3)
                .enumerate()
            {
                let target_addr = cand.addr.clone();
                let active = hop_raw.eq_ignore_ascii_case(&target_addr);
                let this_pick = this.clone();
                hop_quick_pills = hop_quick_pills.child(
                    div()
                        .id(("net-hop-cand", idx))
                        .px(px(7.))
                        .py(px(2.5))
                        .rounded_md()
                        .bg(if active {
                            palette.indigo_tint
                        } else {
                            palette.subtle_bg
                        })
                        .cursor_pointer()
                        .text_size(px(10.5))
                        .font_weight(if active {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if active {
                            palette.accent_indigo
                        } else {
                            palette.text_muted
                        })
                        .on_click(move |_, _, cx| {
                            let addr = target_addr.clone();
                            let _ = this_pick.update(cx, |w, _| {
                                w.send_cmd(BackendCmd::SwitchLocalHopMode {
                                    addr,
                                    sync_manual_nodes: true,
                                });
                            });
                        })
                        .child(
                            cand.addr
                                .rsplit_once(':')
                                .map(|(_, p)| format!(":{p}"))
                                .unwrap_or_else(|| cand.addr.clone()),
                        ),
                );
            }

            let preferred_external_hop = if !hop_raw.is_empty() && !using_mihomo_hop {
                hop_raw.clone()
            } else {
                self.detected_local_hops
                    .iter()
                    .find(|c| !c.addr.eq_ignore_ascii_case(&mihomo_hop_addr))
                    .map(|c| c.addr.clone())
                    .unwrap_or_else(|| "127.0.0.1:7890".into())
            };

            let is_preset_mihomo = egress_enabled && using_mihomo_hop && has_mihomo_hop;
            let is_preset_direct = egress_enabled
                && hop_direct
                && self.settings.ide_split_fallback.eq_ignore_ascii_case("direct");
            let is_preset_clash = egress_enabled && !hop_direct && !using_mihomo_hop;
            let is_preset_mihomo_only = !egress_enabled && using_mihomo_hop && has_mihomo_hop;
            let is_preset_clash_only = !egress_enabled && !hop_direct && !using_mihomo_hop;

            let active_proxy_node = self
                .ide_router
                .proxy_id
                .as_deref()
                .and_then(|pid| self.proxies.iter().find(|p| p.id == pid));
            let egress_base_label = match (
                self.ide_router.proxy_name.as_deref(),
                self.ide_router.proxy_port,
            ) {
                (Some(nm), Some(pt)) => format!("{nm}(:{pt})"),
                (Some(nm), None) => nm.to_string(),
                _ => "未绑账号".into(),
            };
            let builtin_label = self.settings.builtin_hop_short_name();
            let egress_label = match active_proxy_node {
                Some(p) if !p.is_mihomo() => match p
                    .local_hop
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    Some(h) if h.eq_ignore_ascii_case(&mihomo_hop_addr) => {
                        format!(
                            "{builtin_label}(:{})→{egress_base_label}",
                            crate::core::models::MIHOMO_HOP_PORT
                        )
                    }
                    Some(h) => {
                        let short_h = h
                            .rsplit_once(':')
                            .map(|(_, pt)| format!(":{pt}"))
                            .unwrap_or_else(|| h.to_string());
                        format!("本机Clash({short_h})→{egress_base_label}")
                    }
                    None => egress_base_label,
                },
                _ => egress_base_label,
            };
            let hop_dest_short = if hop_direct {
                "本机直连".to_string()
            } else if using_mihomo_hop {
                format!("{builtin_label}(:{})", crate::core::models::MIHOMO_HOP_PORT)
            } else {
                format!("本机Clash({hop_raw})")
            };
            let hop_dest_label = if using_mihomo_hop {
                match self
                    .mihomo
                    .hop_node_name
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                {
                    Some(n) => format!(
                        "{builtin_label}(:{} · {n})",
                        crate::core::models::MIHOMO_HOP_PORT
                    ),
                    None => hop_dest_short.clone(),
                }
            } else {
                hop_dest_short.clone()
            };
            let split_is_global = self
                .settings
                .ide_route_mode
                .eq_ignore_ascii_case("global");
            let fallback_direct = self
                .settings
                .ide_split_fallback
                .eq_ignore_ascii_case("direct");

            let flow_summary = if !egress_enabled {
                format!("全部流量 → {hop_dest_label}")
            } else if split_is_global {
                format!("全部流量 → {egress_label}")
            } else if fallback_direct || hop_direct {
                format!("Google/AI → {egress_label} ｜ 其余 → 本机直连")
            } else {
                format!("Google/AI → {egress_label} ｜ 其余 → {hop_dest_short}")
            };

            let preset_btn = |id: &'static str,
                              label: &'static str,
                              active: bool,
                              preset: NetworkPresetKind| {
                let this_p = this.clone();
                let ext_addr = preferred_external_hop.clone();
                div()
                    .id(id)
                    .flex_shrink_0()
                    .px(px(9.))
                    .py(px(3.5))
                    .rounded_lg()
                    .cursor_pointer()
                    .border_1()
                    .border_color(if active {
                        palette.border_strong
                    } else {
                        palette.border
                    })
                    .bg(if active {
                        palette.primary_bg
                    } else {
                        palette.card_solid_bg
                    })
                    .hover(|s| s.opacity(0.9))
                    .text_size(px(11.))
                    .font_weight(if active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(if active {
                        palette.primary_fg
                    } else {
                        palette.text_secondary
                    })
                    .on_click(move |_, window, cx| {
                        let ext = ext_addr.clone();
                        let _ = this_p.update(cx, |w, cx| {
                            let hop_label = w.settings.builtin_hop_short_name();
                            if preset == NetworkPresetKind::MihomoAllInOne
                                && !w.settings.has_mihomo_hop()
                            {
                                w.open_mihomo_hop_picker_modal(
                                    Some(format!(
                                        "请选择 1 个稳定节点作为全局前置，选完将自动开启「{hop_label}-家宽落地」模式："
                                    )),
                                    Some(true),
                                    window,
                                    cx,
                                );
                                return;
                            }
                            if preset == NetworkPresetKind::MihomoOnly {
                                if !w.settings.has_mihomo_hop() {
                                    w.open_mihomo_hop_picker_modal(
                                        Some(format!(
                                            "请选择 1 个稳定节点作为{hop_label}前置，选完将自动进入「仅走{hop_label}」模式："
                                        )),
                                        Some(false),
                                        window,
                                        cx,
                                    );
                                    return;
                                }
                                let cur_name = w.settings.mihomo_hop_node_name.clone();
                                w.send_cmd(BackendCmd::ApplyNetworkPreset {
                                    preset,
                                    external_addr: Some(ext),
                                });
                                w.open_mihomo_hop_picker_modal(
                                    Some(format!(
                                        "已切入「仅走{hop_label}」，当前在用节点为「{cur_name}」；可直接改选其他节点或关闭保持不变："
                                    )),
                                    Some(false),
                                    window,
                                    cx,
                                );
                                return;
                            }
                            w.send_cmd(BackendCmd::ApplyNetworkPreset {
                                preset,
                                external_addr: Some(ext),
                            });
                        });
                    })
                    .child(label)
            };

            let auto_failover_on = self.settings.auto_hop_failover;
            let this_auto_failover = this.clone();
            let preset_bar = h_flex()
                .w_full()
                .min_w_0()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .px(px(11.))
                .py(px(6.5))
                .rounded_xl()
                .bg(palette.card_bg)
                .border_1()
                .border_color(if !hop_ok {
                    palette.status_err.opacity(0.45)
                } else {
                    palette.border
                })
                .child(
                    h_flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            h_flex()
                                .id("net-auto-failover-toggle")
                                .flex_shrink_0()
                                .items_center()
                                .gap(px(5.))
                                .px(px(8.5))
                                .py(px(3.5))
                                .rounded_lg()
                                .cursor_pointer()
                                .bg(if auto_failover_on {
                                    palette.ok_tint
                                } else {
                                    palette.subtle_bg
                                })
                                .border_1()
                                .border_color(if auto_failover_on {
                                    palette.status_ok.opacity(0.45)
                                } else {
                                    palette.border
                                })
                                .hover(|s| s.opacity(0.9))
                                .text_size(px(11.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if auto_failover_on {
                                    palette.status_ok
                                } else {
                                    palette.text_muted
                                })
                                .on_click(move |_, _, cx| {
                                    let _ = this_auto_failover.update(cx, |w, cx| {
                                        let next = !w.settings.auto_hop_failover;
                                        w.settings.auto_hop_failover = next;
                                        w.send_cmd(BackendCmd::SetAutoHopFailover(next));
                                        cx.notify();
                                    });
                                })
                                .child(status_dot(
                                    if auto_failover_on {
                                        palette.status_ok
                                    } else {
                                        palette.status_idle
                                    },
                                    auto_failover_on,
                                    5.5,
                                ))
                                .child(if auto_failover_on {
                                    "自动接管: 开"
                                } else {
                                    "自动接管: 关"
                                }),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text_muted)
                                .child("场景:"),
                        )
                        .child(preset_btn(
                            "net-preset-mihomo",
                            if self.settings.is_singbox_engine() {
                                "内置sing-box-家宽落地"
                            } else {
                                "内置Clash-家宽落地"
                            },
                            is_preset_mihomo,
                            NetworkPresetKind::MihomoAllInOne,
                        ))
                        .child(preset_btn(
                            "net-preset-direct",
                            "直连-家宽落地",
                            is_preset_direct,
                            NetworkPresetKind::DirectEgress,
                        ))
                        .child(preset_btn(
                            "net-preset-clash",
                            "本机Clash-家宽落地",
                            is_preset_clash,
                            NetworkPresetKind::ClashPlusEgress,
                        ))
                        .child(preset_btn(
                            "net-preset-mihomo-only",
                            if self.settings.is_singbox_engine() {
                                "仅走内置sing-box"
                            } else {
                                "仅走内置Clash"
                            },
                            is_preset_mihomo_only,
                            NetworkPresetKind::MihomoOnly,
                        ))
                        .child(preset_btn(
                            "net-preset-clash-only",
                            "仅走本机Clash",
                            is_preset_clash_only,
                            NetworkPresetKind::ClashOnly,
                        )),
                )
                .child({
                    let this_flow_click = this.clone();
                    let this_topo_toggle = this.clone();
                    let topo_open = self.network_topology_expanded;
                    let flow_clickable = !hop_ok || egress_enabled || using_mihomo_hop;
                    let flow_action_tag = if !hop_ok {
                        Some("选节点")
                    } else if egress_enabled {
                        Some("换出口")
                    } else if using_mihomo_hop {
                        Some("换节点")
                    } else {
                        None
                    };
                    h_flex()
                        .min_w_0()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            h_flex()
                                .id("net-flow-quick-picker")
                                .min_w_0()
                                .items_center()
                                .gap(px(6.))
                                .px(px(8.))
                                .py(px(3.))
                                .rounded_lg()
                                .when(flow_clickable, |el| {
                                    el.cursor_pointer()
                                        .bg(palette.subtle_bg.opacity(0.65))
                                        .border_1()
                                        .border_color(if hop_ok {
                                            palette.border
                                        } else {
                                            palette.status_err.opacity(0.45)
                                        })
                                        .hover(|s| s.bg(palette.subtle_bg))
                                        .on_click(move |_, window, cx| {
                                            let _ = this_flow_click.update(cx, |w, cx| {
                                                if !hop_ok || !w.settings.proxy_egress_enabled {
                                                    let hop_label = w.settings.builtin_hop_short_name();
                                                    w.open_mihomo_hop_picker_modal(
                                                        Some(format!(
                                                            "选择 1 个订阅节点作为{hop_label}中转："
                                                        )),
                                                        None,
                                                        window,
                                                        cx,
                                                    );
                                                } else {
                                                    w.open_account_egress_picker_modal(None, window, cx);
                                                }
                                            });
                                        })
                                })
                                .child(status_dot(
                                    if hop_ok {
                                        palette.status_ok
                                    } else {
                                        palette.status_err
                                    },
                                    hop_ok,
                                    6.,
                                ))
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(11.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(if hop_ok {
                                            palette.text_secondary
                                        } else {
                                            palette.status_err
                                        })
                                        .child(if hop_ok {
                                            format!("当前流向：{flow_summary}")
                                        } else {
                                            format!("前置离线：{hop_dest_label}（点此切换前置）")
                                        }),
                                )
                                .when_some(flow_action_tag, |el, tag| {
                                    el.child(
                                        div()
                                            .flex_shrink_0()
                                            .px(px(6.))
                                            .py(px(1.5))
                                            .rounded_full()
                                            .bg(if hop_ok {
                                                palette.card_solid_bg
                                            } else {
                                                palette.err_tint
                                            })
                                            .border_1()
                                            .border_color(if hop_ok {
                                                palette.border_strong
                                            } else {
                                                palette.status_err.opacity(0.4)
                                            })
                                            .text_size(px(10.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(if hop_ok {
                                                palette.text_primary
                                            } else {
                                                palette.status_err
                                            })
                                            .child(tag),
                                    )
                                }),
                        )
                        .child(
                            h_flex()
                                .id("net-topology-toggle")
                                .flex_shrink_0()
                                .items_center()
                                .gap(px(4.))
                                .px(px(8.))
                                .py(px(3.5))
                                .rounded_lg()
                                .cursor_pointer()
                                .bg(if topo_open {
                                    palette.indigo_tint
                                } else {
                                    palette.card_solid_bg
                                })
                                .border_1()
                                .border_color(if topo_open {
                                    palette.accent_indigo.opacity(0.45)
                                } else {
                                    palette.border
                                })
                                .hover(|s| s.opacity(0.9))
                                .text_size(px(10.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if topo_open {
                                    palette.accent_indigo
                                } else {
                                    palette.text_secondary
                                })
                                .on_click(move |_, _, cx| {
                                    let _ = this_topo_toggle.update(cx, |w, cx| {
                                        w.network_topology_expanded = !w.network_topology_expanded;
                                        cx.notify();
                                    });
                                })
                                .child(lucide_icon(
                                    CatalogIcon::Network,
                                    11.5,
                                    if topo_open {
                                        palette.accent_indigo
                                    } else {
                                        palette.text_muted
                                    },
                                ))
                                .child("拓扑图"),
                        )
                });

            let top_controls = h_flex()
                .w_full()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(10.))
                .child(sub_tab_bar(&[
                    ("sub-net-proxies", "代理节点", NavTab::Proxies),
                    ("sub-net-mihomo", "订阅内核", NavTab::Mihomo),
                    ("sub-net-routing", "出站分流", NavTab::Routing),
                ]))
                .child(
                    h_flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            h_flex()
                                .id("net-egress-toggle")
                                .test_support()
                                .items_center()
                                .gap(px(6.))
                                .px(px(10.))
                                .py(px(4.5))
                                .rounded_xl()
                                .bg(if egress_enabled {
                                    palette.card_bg
                                } else {
                                    palette.warn_tint
                                })
                                .border_1()
                                .border_color(if egress_enabled {
                                    palette.border
                                } else {
                                    palette.status_warn.opacity(0.55)
                                })
                                .cursor_pointer()
                                .hover(|s| s.opacity(0.9))
                                .on_click(move |_, _, cx| {
                                    let _ = this_egress_toggle.update(cx, |w, cx| {
                                        let next = !w.settings.proxy_egress_enabled;
                                        w.toggle_proxy_egress(next, cx);
                                    });
                                })
                                .child(status_dot(
                                    if egress_enabled {
                                        palette.status_ok
                                    } else {
                                        palette.accent_amber
                                    },
                                    egress_enabled,
                                    6.5,
                                ))
                                .child(
                                    div()
                                        .text_size(px(11.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(if egress_enabled {
                                            palette.text_primary
                                        } else {
                                            palette.accent_amber
                                        })
                                        .child(if egress_enabled {
                                            "代理出口: 开".to_string()
                                        } else if hop_direct {
                                            "代理出口: 关（直连）".to_string()
                                        } else if using_mihomo_hop {
                                            format!("代理出口: 关（仅走{builtin_label}）")
                                        } else {
                                            "代理出口: 关（仅走本机Clash）".to_string()
                                        }),
                                ),
                        )
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(7.))
                                .px(px(10.))
                                .py(px(4.))
                                .rounded_xl()
                                .bg(palette.card_bg)
                                .border_1()
                                .border_color(if hop_ok {
                                    palette.border
                                } else {
                                    palette.status_err.opacity(0.45)
                                })
                                .child(status_dot(
                                    if hop_ok {
                                        palette.status_ok
                                    } else {
                                        palette.status_err
                                    },
                                    true,
                                    6.5,
                                ))
                                .child(
                                    div()
                                        .text_size(px(11.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(if hop_ok {
                                            palette.text_secondary
                                        } else {
                                            palette.status_err
                                        })
                                        .max_w(px(220.))
                                        .truncate()
                                        .child(if hop_direct {
                                            "前置跳板: 直连".to_string()
                                        } else if using_mihomo_hop {
                                            let node_label = self
                                                .mihomo
                                                .hop_node_name
                                                .as_deref()
                                                .unwrap_or("未选节点");
                                            if hop_ok {
                                                format!(
                                                    "{builtin_label} :{} · {node_label}",
                                                    crate::core::models::MIHOMO_HOP_PORT
                                                )
                                            } else {
                                                format!(
                                                    "{builtin_label} :{} (离线)",
                                                    crate::core::models::MIHOMO_HOP_PORT
                                                )
                                            }
                                        } else if self.hop_status.online {
                                            format!(
                                                "本机Clash {} ({}ms)",
                                                self.hop_status.addr,
                                                self.hop_status.latency_ms.unwrap_or(0)
                                            )
                                        } else {
                                            format!("本机Clash {} (离线)", self.hop_status.addr)
                                        }),
                                )
                                .child(hop_quick_pills)
                                .child(
                                    div()
                                        .id("net-hop-recheck")
                                        .px(px(6.))
                                        .py(px(2.))
                                        .rounded_md()
                                        .cursor_pointer()
                                        .hover(|s| s.bg(palette.subtle_bg))
                                        .text_size(px(10.5))
                                        .text_color(palette.text_muted)
                                        .on_click(move |_, _, cx| {
                                            let _ = this_hop_recheck.update(cx, |w, _| {
                                                w.send_cmd(BackendCmd::RefreshLiveTelemetry);
                                            });
                                        })
                                        .child("检测"),
                                )
                                .child(
                                    div()
                                        .id("net-hop-cfg")
                                        .px(px(5.))
                                        .py(px(2.))
                                        .rounded_md()
                                        .cursor_pointer()
                                        .hover(|s| s.bg(palette.subtle_bg))
                                        .on_click(move |_, window, cx| {
                                            let _ = this_hop_cfg.update(cx, |w, cx| {
                                                w.settings_section = SettingsSection::Proxy;
                                                w.switch_tab(NavTab::Settings, window, cx);
                                            });
                                        })
                                        .child(lucide_icon(
                                            CatalogIcon::Settings,
                                            12.,
                                            palette.text_muted,
                                        )),
                                ),
                        ),
                );

            v_flex()
                .w_full()
                .flex_shrink_0()
                .gap(px(7.))
                .child(top_controls)
                .child(preset_bar)
                .when(self.network_topology_expanded, |el| {
                    el.child(topology::render(self, &this, &palette, false))
                })
        };

        let main_content: AnyElement = match self.tab {
            NavTab::Dashboard => dashboard_view::render(self, &this, &palette).into_any_element(),
            NavTab::Accounts => accounts_view::render(self, &this, &palette).into_any_element(),
            NavTab::Proxies => v_flex()
                .size_full()
                .min_h_0()
                .gap(px(10.))
                .child(network_header_bar())
                .child(div().flex_1().min_h_0().child(proxies_view::render(self, &this, &palette)))
                .into_any_element(),
            NavTab::Mihomo => v_flex()
                .size_full()
                .min_h_0()
                .gap(px(10.))
                .child(network_header_bar())
                .child(div().flex_1().min_h_0().child(mihomo_view::render(self, &this, &palette)))
                .into_any_element(),
            NavTab::Routing => v_flex()
                .size_full()
                .min_h_0()
                .gap(px(10.))
                .child(network_header_bar())
                .child(div().flex_1().min_h_0().child(routing_view::render(self, &this, &palette)))
                .into_any_element(),
            NavTab::Acp => v_flex()
                .size_full()
                .min_h_0()
                .gap(px(12.))
                .child(sub_tab_bar(&[
                    ("sub-proto-acp", "ACP", NavTab::Acp),
                    ("sub-proto-mcp", "MCP", NavTab::Mcp),
                    ("nav-gemini-bridge", "Web 桥接", NavTab::GeminiBridge),
                ]))
                .child(div().flex_1().min_h_0().child(acp_view::render(self, &this, &palette)))
                .into_any_element(),
            NavTab::Mcp => v_flex()
                .size_full()
                .min_h_0()
                .gap(px(12.))
                .child(sub_tab_bar(&[
                    ("sub-proto-acp", "ACP", NavTab::Acp),
                    ("sub-proto-mcp", "MCP", NavTab::Mcp),
                    ("nav-gemini-bridge", "Web 桥接", NavTab::GeminiBridge),
                ]))
                .child(div().flex_1().min_h_0().child(mcp_view::render(self, &this, &palette)))
                .into_any_element(),
            NavTab::GeminiBridge => v_flex()
                .size_full()
                .min_h_0()
                .gap(px(12.))
                .child(sub_tab_bar(&[
                    ("sub-proto-acp", "ACP", NavTab::Acp),
                    ("sub-proto-mcp", "MCP", NavTab::Mcp),
                    ("nav-gemini-bridge", "Web 桥接", NavTab::GeminiBridge),
                ]))
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .child(gemini_bridge_view::render(self, &this, &palette)),
                )
                .into_any_element(),
            NavTab::IdeEnhance => v_flex()
                .size_full()
                .min_h_0()
                .gap(px(12.))
                .child(sub_tab_bar(&[
                    ("sub-client-ide", "IDE", NavTab::IdeEnhance),
                    ("sub-client-cli", "CLI", NavTab::Cli),
                ]))
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .child(ide_enhance_view::render_ide(self, &this, &palette)),
                )
                .into_any_element(),
            NavTab::Cli => v_flex()
                .size_full()
                .min_h_0()
                .gap(px(12.))
                .child(sub_tab_bar(&[
                    ("sub-client-ide", "IDE", NavTab::IdeEnhance),
                    ("sub-client-cli", "CLI", NavTab::Cli),
                ]))
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .child(ide_enhance_view::render_cli(self, &this, &palette)),
                )
                .into_any_element(),
            NavTab::Settings => {
                events_settings_view::render_settings(self, &this, &palette).into_any_element()
            }
            NavTab::Events => {
                events_settings_view::render_events(self, &this, &palette).into_any_element()
            }
        };

        let this_toast = this.clone();
        let toast_el = self.toast.as_ref().map(|t| {
            let (bg, border, fg, icon) = match t.kind {
                ToastKind::Ok => (
                    palette.primary_bg,
                    palette.primary_bg,
                    palette.primary_fg,
                    CatalogIcon::CircleCheck,
                ),
                ToastKind::Err => (
                    palette.panel_bg,
                    palette.status_err,
                    palette.status_err,
                    CatalogIcon::CircleAlert,
                ),
            };
            h_flex()
                .id("toast-banner")
                .absolute()
                .bottom(px(18.))
                .right(px(20.))
                .max_w(px(540.))
                .px(px(14.))
                .py(px(10.))
                .gap(px(8.))
                .items_center()
                .rounded_xl()
                .bg(bg)
                .border_1()
                .border_color(border)
                .shadow(palette.card_shadow(true))
                .cursor_pointer()
                .occlude()
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .on_click(move |_, _, cx| {
                    let _ = this_toast.update(cx, |w, cx| {
                        w.toast = None;
                        cx.notify();
                    });
                })
                .child(div().flex_shrink_0().child(lucide_icon(icon, 15., fg)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(fg)
                        .child(self.display_text_redacted(&t.text)),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .child(lucide_icon(CatalogIcon::X, 12., fg.opacity(0.65))),
                )
        });

        div()
            .relative()
            .size_full()
            .track_focus(&self.focus_handle)
            .flex()
            .flex_col()
            .bg(palette.page_background())
            .text_color(palette.text_primary)
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                if this.account_filter_menu.is_some() || this.proxy_filter_menu_open {
                    this.account_filter_menu = None;
                    this.proxy_filter_menu_open = false;
                    cx.notify();
                }
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                if event.keystroke.key.eq_ignore_ascii_case("escape")
                    && this.dismiss_top_overlay(cx)
                {
                    cx.stop_propagation();
                    return;
                }
                let mods = &event.keystroke.modifiers;
                if mods.secondary()
                    && mods.shift
                    && !mods.alt
                    && event.keystroke.key.eq_ignore_ascii_case("m")
                {
                    this.toggle_privacy_mask(cx);
                    cx.stop_propagation();
                }
            }))
            .child(self.render_topbar(&this, &palette))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .justify_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .max_w(px(1260.))
                            .h_full()
                            .px(px(24.))
                            .py(px(18.))
                            .child(main_content),
                    ),
            )
            .when(self.account_manage_modal.is_some(), |el| {
                el.child(modals::render_account_manage_modal(self, &this, &palette))
            })
            .when(self.relay_order_modal.is_some(), |el| {
                el.child(modals::render_relay_order_modal(self, &this, &palette))
            })
            .when(self.oauth_modal.is_some(), |el| {
                el.child(modals::render_oauth_modal(self, &this, &palette))
            })
            .when(self.import_modal.is_some(), |el| {
                el.child(modals::render_import_modal(self, &this, &palette))
            })
            .when(self.export_modal.is_some(), |el| {
                el.child(modals::render_export_modal(self, &this, &palette))
            })
            .when(self.mihomo_sub_modal.is_some(), |el| {
                el.child(modals::render_mihomo_sub_modal(self, &this, &palette))
            })
            .when(self.mihomo_dialer_modal.is_some(), |el| {
                el.child(modals::render_mihomo_dialer_modal(self, &this, &palette))
            })
            .when(self.mihomo_hop_picker_modal.is_some(), |el| {
                el.child(modals::render_mihomo_hop_picker_modal(self, &this, &palette))
            })
            .when(self.account_egress_picker_modal.is_some(), |el| {
                el.child(modals::render_account_egress_picker_modal(
                    self, &this, &palette,
                ))
            })
            .when(self.update_modal_open, |el| {
                el.child(modals::render_update_modal(self, &this, &palette))
            })
            .when(self.proxy_modal.is_some(), |el| {
                el.child(modals::render_proxy_modal(self, &this, &palette))
            })
            .when(self.onboarding_modal.is_some(), |el| {
                el.child(modals::render_onboarding_modal(self, &this, &palette))
            })
            .when_some(toast_el, |el, t| el.child(t))
    }
}
