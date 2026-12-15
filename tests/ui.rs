use gpui_kit::component::Root;
use gpui_kit::{AppContext as _, TestAppContext};

use agy_route::bridge::listener::{BridgeStatusSnapshot, IdeRouterSnapshot, RecentHostHit};
use agy_route::bridge::split::RouteRuleTarget;
use agy_route::core::autoswitch::AutoSwitchStatus;
use agy_route::core::models::{
    AccountRecord, AppSettings, BridgeMode, BrowserRegistrySummary, DeviceProfile, HopStatus,
    ModelQuota, OAuthToken, ProxyNode, QuotaBucket, QuotaGroup, QuotaSnapshot, SwitchEvent,
};
use agy_route::daemon::FullStateSnapshot;
use agy_route::ui::theme;
use agy_route::ui::workspace::{
    AccountFilterMenu, AccountModelFilter, AccountStatusFilter, AccountTierFilter,
    AccountViewMode, AccountsSubTab, EventsViewTab, NavTab, SettingsSection, Workspace,
};

#[gpui_kit::test]
fn workspace_renders_dashboard_accounts_bridge_hub_and_nav_switches(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        theme::install(false, cx);
    });

    let win = cx.add_window(|window, cx| {
        let ws = cx.new(|cx| Workspace::new(None, window, cx));
        Root::new(ws, window, cx)
    });

    let proxy = ProxyNode {
        id: "p1".into(),
        name: "demo-us-node".into(),
        local_port: 10900,
        upstream_url: "socks5://u:p@203.0.113.10:12324".into(),
        local_hop: None,
        prefer_ipv6_local_dns: false,
        nature: "US 静态节点".into(),
        enabled: true,
        bridge_mode: BridgeMode::Managed,
        external_port: Some(10872),
        country_code: Some("US".into()),
        isp: Some("AS64500".into()),
        external_relay: None,
        source: "manual".into(),
        last_egress_ip: Some("203.0.113.10".into()),
        last_latency_ms: Some(180),
        hk_redirected: Some(false),
        last_checked_at: Some(1770000000),
        last_error: None,
        notes: String::new(),
    };
    let acc = AccountRecord {
        id: "a1".into(),
        email: "pro-user@gmail.com".into(),
        name: Some("Pro User".into()),
        token: OAuthToken::default(),
        bound_proxy_id: Some("p1".into()),
        browser_profile_dir: None,
        device_profile: DeviceProfile::generate(),
        quota: Some(QuotaSnapshot {
            subscription_tier: Some("ULTRA".into()),
            quota_groups: vec![QuotaGroup {
                display_name: "Gemini Models".into(),
                description: None,
                buckets: vec![
                    QuotaBucket {
                        bucket_id: "gemini-5h".into(),
                        window: "5h".into(),
                        remaining_fraction: 0.92,
                        reset_time: String::new(),
                        display_name: None,
                    },
                    QuotaBucket {
                        bucket_id: "gemini-weekly".into(),
                        window: "weekly".into(),
                        remaining_fraction: 0.84,
                        reset_time: String::new(),
                        display_name: None,
                    },
                ],
            }],
            models: vec![ModelQuota {
                name: "gemini-4-argon-high".into(),
                percentage: 82,
                reset_time: String::new(),
                display_name: Some("Gemini 4 Argon".into()),
            }],
            ..Default::default()
        }),
        disabled: false,
        disabled_reason: None,
        created_at: 1770000000,
        last_used_at: None,
        notes: String::new(),
        cli_alias: "a".into(),
        starred: false,
    };

    let snap = FullStateSnapshot {
        accounts: vec![acc],
        proxies: vec![proxy],
        bridges: vec![BridgeStatusSnapshot {
            proxy_id: "p1".into(),
            local_port: 10900,
            bridge_mode: BridgeMode::Managed,
            listening: true,
            active_conns: 1,
            total_conns: 5,
            failed_conns: 0,
            bytes_tx: 4096,
            bytes_rx: 18432,
            last_error: None,
            recent_hosts: vec![RecentHostHit {
                proto: "CONNECT".into(),
                target: "oauth2.googleapis.com:443".into(),
                route: "account".into(),
                egress: "demo-us-node".into(),
                ok: true,
                timestamp: 1770000100,
            }],
        }],
        ide_router: IdeRouterSnapshot {
            port: 18921,
            listening: true,
            account_id: Some("a1".into()),
            account_email: Some("pro-user@gmail.com".into()),
            proxy_id: Some("p1".into()),
            proxy_name: Some("demo-us-node".into()),
            proxy_port: Some(10900),
            egress_ip: Some("203.0.113.10".into()),
            generation: 1,
            active_conns: 0,
            total_conns: 2,
            failed_conns: 0,
            route_mode: "split".into(),
            split_fallback: "auto".into(),
            split_account_conns: 2,
            split_bypass_conns: 0,
            bytes_tx: 1024,
            bytes_rx: 2048,
            last_error: None,
            recent_hosts: vec![],
        },
        auto_switch: AutoSwitchStatus::default(),
        recommended_next: None,
        ide_shortcut_installed: false,
        autostart_enabled: false,
        cli_shims: Default::default(),
        cli_statusline: Default::default(),
        mcp_config: Default::default(),
        acp_config: Default::default(),
        acp_live_sessions: vec![],
        hop_status: HopStatus {
            addr: "127.0.0.1:10808".into(),
            online: true,
            latency_ms: Some(1),
            checked_at: 1770000100,
        },
        camoufox: Default::default(),
        gemini_bridge: Default::default(),
        mihomo: Default::default(),
        running_browser_profiles: Default::default(),
        detected_antigravity: Default::default(),
        detected_agy_cli: None,
        ide_runtime: Default::default(),
        detected_local_hops: vec![],
        browser_registry: BrowserRegistrySummary {
            registry_path: String::new(),
            exists: false,
            total_nodes: 0,
            active_108xx_ports: 0,
            detected_at: 1770000100,
        },
        events: vec![],
        settings: AppSettings::default(),
        active_keyring_email: Some("pro-user@gmail.com".into()),
        active_agy_installation_id: Some("c0b08007-f661-4100-855f-288c9348111e".into()),
    };

    win.update(cx, |root, window, cx| {
        let ws = root
            .view()
            .clone()
            .downcast::<Workspace>()
            .expect("workspace view");
        ws.update(cx, |w, cx| {
            w.apply_snapshot(snap, window, cx);
            assert_eq!(w.tab, NavTab::Dashboard);
            assert_eq!(w.filtered_accounts().len(), 1);
            assert_eq!(w.available_free_proxies(None).len(), 1);
            assert_eq!(w.proxy_bind_count(&w.proxies[0].id), 1);
            w.tab = NavTab::Accounts;
            // 验证多维组合筛选（模型 / 状态 / 等级）与下拉菜单渲染及 Esc 收起
            w.account_model_filter = AccountModelFilter::G4Argon;
            assert_eq!(w.filtered_accounts().len(), 1);
            w.account_model_filter = AccountModelFilter::G4Carbon;
            assert_eq!(w.filtered_accounts().len(), 0);
            w.account_model_filter = AccountModelFilter::Advanced;
            w.account_status_filter = AccountStatusFilter::Healthy;
            w.account_tier_filter = AccountTierFilter::Ultra;
            assert_eq!(w.filtered_accounts().len(), 1);
            w.account_filter_menu = Some(AccountFilterMenu::Model);
            cx.notify();
            assert!(w.dismiss_top_overlay(cx));
            assert_eq!(w.account_filter_menu, None);
            w.account_model_filter = AccountModelFilter::All;
            w.account_status_filter = AccountStatusFilter::All;
            w.account_tier_filter = AccountTierFilter::All;
            // 验证编排弹窗默认按高级模型筛选及一键智能编排
            w.open_relay_order_modal(window, cx);
            assert!(w.relay_order_modal.is_some());
            assert_eq!(
                w.relay_order_modal.as_ref().unwrap().model_filter,
                AccountModelFilter::Advanced
            );
            w.smart_arrange_relay_draft(cx);
            assert_eq!(w.relay_order_modal.as_ref().unwrap().draft_order, vec!["a1".to_string()]);
            w.relay_order_modal.as_mut().unwrap().model_menu_open = true;
            cx.notify();
            assert!(w.dismiss_top_overlay(cx));
            assert!(!w.relay_order_modal.as_ref().unwrap().model_menu_open);
            assert!(w.dismiss_top_overlay(cx));
            assert!(w.relay_order_modal.is_none());
            w.account_view_mode = AccountViewMode::Table;
            cx.notify();
            w.accounts_sub_tab = AccountsSubTab::AutoRelay;
            cx.notify();
            w.accounts_sub_tab = AccountsSubTab::List;
            cx.notify();
            w.tab = NavTab::Proxies;
            w.proxy_filter_menu_open = true;
            cx.notify();
            assert!(w.dismiss_top_overlay(cx));
            assert!(!w.proxy_filter_menu_open);
            w.tab = NavTab::Mihomo;
            cx.notify();
            w.open_mihomo_sub_modal(window, cx);
            assert!(w.mihomo_sub_modal.is_some());
            cx.notify();
            assert!(w.dismiss_top_overlay(cx));
            assert!(w.mihomo_sub_modal.is_none());
            w.open_mihomo_hop_picker_modal(Some("测试弹出选前置节点".into()), Some(true), window, cx);
            assert!(w.mihomo_hop_picker_modal.is_some());
            cx.notify();
            assert!(w.dismiss_top_overlay(cx));
            assert!(w.mihomo_hop_picker_modal.is_none());
            w.open_update_modal(cx);
            assert!(w.update_modal_open);
            cx.notify();
            assert!(w.dismiss_top_overlay(cx));
            assert!(!w.update_modal_open);
            w.tab = NavTab::Routing;
            // 验证独立「出站路由」页面的三栏规则自定义增删、跨栏去重与核心护栏拦截
            w.rule_domain_draft = "*.claude.ai".into();
            w.add_custom_route_rule(RouteRuleTarget::Account, window, cx);
            assert_eq!(w.settings.ide_split_extra_account_domains, "claude.ai");

            w.rule_domain_draft = "accounts.google.com".into();
            w.add_custom_route_rule(RouteRuleTarget::Direct, window, cx);
            w.add_custom_route_rule(RouteRuleTarget::Hop, window, cx);
            assert!(
                w.settings.ide_split_direct_domains.is_empty()
                    && w.settings.ide_split_hop_domains.is_empty(),
                "Google core domain must be rejected from both hop and direct"
            );

            w.rule_domain_draft = "aliyun.com".into();
            w.add_custom_route_rule(RouteRuleTarget::Direct, window, cx);
            assert_eq!(w.settings.ide_split_direct_domains, "aliyun.com");

            // 同域名改入「前置代理」时自动从「本机直连」去重移除
            w.rule_domain_draft = "aliyun.com".into();
            w.add_custom_route_rule(RouteRuleTarget::Hop, window, cx);
            assert!(w.settings.ide_split_direct_domains.is_empty());
            assert_eq!(w.settings.ide_split_hop_domains, "aliyun.com");

            w.remove_custom_route_rule(RouteRuleTarget::Account, "claude.ai", cx);
            assert!(w.settings.ide_split_extra_account_domains.is_empty());
            w.remove_custom_route_rule(RouteRuleTarget::Hop, "aliyun.com", cx);
            assert!(w.settings.ide_split_hop_domains.is_empty());

            // 分别在分流直连兜底、全局模式下渲染三栏目录
            w.settings.ide_split_fallback = "direct".into();
            cx.notify();
            w.settings.ide_route_mode = "global".into();
            cx.notify();

            w.tab = NavTab::Mcp;
            w.mcp_order_expanded = true;
            cx.notify();
            w.tab = NavTab::Acp;
            w.acp_order_expanded = true;
            cx.notify();
            w.tab = NavTab::GeminiBridge;
            cx.notify();
            w.tab = NavTab::IdeEnhance;
            cx.notify();
            w.tab = NavTab::Cli;
            cx.notify();
            w.tab = NavTab::Settings;
            for sec in [
                SettingsSection::General,
                SettingsSection::Proxy,
                SettingsSection::Browser,
                SettingsSection::Security,
            ] {
                w.settings_section = sec;
                cx.notify();
            }
            w.tab = NavTab::Events;
            w.events_tab = EventsViewTab::Account;
            cx.notify();
            w.events_tab = EventsViewTab::Proxy;
            cx.notify();

            // 首次初始化向导弹窗打开与关闭渲染验证
            w.open_onboarding_modal(cx);
            assert!(w.onboarding_modal.is_some());
            cx.notify();
            w.close_onboarding_modal(false, cx);
            assert!(w.onboarding_modal.is_none());
            cx.notify();

            // Cockpit Tools 兼容批量导入弹窗打开、快捷路径填入与关闭渲染验证
            w.tab = NavTab::Accounts;
            w.open_import_modal(window, cx);
            assert!(w.import_modal.is_some());
            w.set_import_quick_path("~/.cockpit_tools/accounts", window, cx);
            cx.notify();
            w.import_modal = None;
            cx.notify();

            // 账号一键遮蔽（隐私模式）：明文 -> 遮蔽全视图/弹窗/事件渲染 -> 恢复明文验证
            w.events.push(SwitchEvent {
                id: 1,
                account_id: "a1".into(),
                email: "pro-user@gmail.com".into(),
                target: "ide".into(),
                proxy_id: Some("p1".into()),
                local_port: Some(10900),
                success: true,
                message: "已切换 ide -> pro-user@gmail.com (demo-us-node)".into(),
                created_at: 1770000120,
            });
            w.accounts[0].notes = "主力自续 2027-06".into();
            w.accounts[0].browser_profile_dir = Some("/tmp/pro-user-cfx-a1".into());
            w.settings.auto_switch_order = vec!["a1".into()];

            assert!(!w.is_privacy_masked());
            assert_eq!(w.display_email("pro-user@gmail.com"), "pro-user@gmail.com");
            assert_eq!(w.display_account_notes("主力自续"), "主力自续");

            w.toggle_privacy_mask(cx);
            assert!(w.is_privacy_masked());
            assert_eq!(w.display_email("pro-user@gmail.com"), "pr***@g***.com");
            assert_eq!(w.display_short_label("", "pro-user@gmail.com"), "pr***");
            assert_eq!(w.display_short_label("a", "pro-user@gmail.com"), "a");
            assert_eq!(w.display_account_notes("主力自续"), "••••••");
            assert_eq!(
                w.display_sensitive_id("c0b08007-f661-4100-855f-288c9348111e"),
                "••••111e"
            );
            assert_eq!(
                w.display_text_redacted("已切换 ide -> pro-user@gmail.com (127.0.0.1:18921)"),
                "已切换 ide -> pr***@g***.com (127.0.0.1:18921)"
            );

            // 遮蔽态下底层账号搜索过滤仍应精确命中真实邮箱
            w.search_query = "pro-user@gmail.com".into();
            assert_eq!(w.filtered_accounts().len(), 1);
            w.search_query.clear();

            // 遮蔽态下遍历所有导航页与关键弹窗渲染
            w.expanded_proxy_bindings.insert("p1".into());
            for tab in [
                NavTab::Dashboard,
                NavTab::Accounts,
                NavTab::Proxies,
                NavTab::Routing,
                NavTab::Mcp,
                NavTab::GeminiBridge,
                NavTab::IdeEnhance,
                NavTab::Settings,
                NavTab::Events,
            ] {
                w.tab = tab;
                cx.notify();
            }
            w.account_view_mode = AccountViewMode::Grid;
            w.tab = NavTab::Accounts;
            cx.notify();
            w.open_account_manage_modal("a1".into(), window, cx);
            assert!(w.account_manage_modal.is_some());
            cx.notify();
            w.close_account_manage_modal(cx);

            w.open_relay_order_modal(window, cx);
            assert!(w.relay_order_modal.is_some());
            cx.notify();
            w.close_relay_order_modal(cx);

            // 再次切换恢复明文
            w.toggle_privacy_mask(cx);
            assert!(!w.is_privacy_masked());
            assert_eq!(w.display_email("pro-user@gmail.com"), "pro-user@gmail.com");
            cx.notify();
        });
    })
    .unwrap();
    cx.run_until_parked();
}

#[gpui_kit::test]
fn privacy_mask_renders_each_tab_and_modal_without_panic(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        theme::install(false, cx);
    });

    let win = cx.add_window(|window, cx| {
        let ws = cx.new(|cx| Workspace::new(None, window, cx));
        Root::new(ws, window, cx)
    });

    let mut snap = FullStateSnapshot {
        accounts: vec![AccountRecord {
            id: "a1".into(),
            email: "secret.alpha@company.io".into(),
            name: Some("Alpha".into()),
            token: OAuthToken {
                project_id: Some("gcp-secret-project-99".into()),
                ..Default::default()
            },
            bound_proxy_id: Some("p1".into()),
            browser_profile_dir: Some("/tmp/secret-alpha-cfx-a1".into()),
            device_profile: DeviceProfile::generate(),
            quota: Some(QuotaSnapshot {
                subscription_tier: Some("PRO".into()),
                ..Default::default()
            }),
            disabled: false,
            disabled_reason: None,
            created_at: 1770000000,
            last_used_at: None,
            notes: "公司主号 13800000000".into(),
            cli_alias: String::new(),
            starred: false,
        }],
        proxies: vec![ProxyNode {
            id: "p1".into(),
            name: "us-clean-1".into(),
            local_port: 10901,
            upstream_url: "socks5://u:p@203.0.113.11:12324".into(),
            local_hop: None,
            prefer_ipv6_local_dns: false,
            nature: "US 家宽".into(),
            enabled: true,
            bridge_mode: BridgeMode::Managed,
            external_port: None,
            country_code: Some("US".into()),
            isp: Some("ISP".into()),
            external_relay: None,
            source: "manual".into(),
            last_egress_ip: Some("203.0.113.11".into()),
            last_latency_ms: Some(120),
            hk_redirected: Some(false),
            last_checked_at: Some(1770000000),
            last_error: None,
            notes: String::new(),
        }],
        bridges: vec![],
        ide_router: IdeRouterSnapshot::default(),
        auto_switch: AutoSwitchStatus::default(),
        recommended_next: None,
        ide_shortcut_installed: false,
        autostart_enabled: false,
        cli_shims: Default::default(),
        cli_statusline: Default::default(),
        mcp_config: Default::default(),
        acp_config: Default::default(),
        acp_live_sessions: vec![],
        hop_status: HopStatus::default(),
        camoufox: Default::default(),
        gemini_bridge: Default::default(),
        mihomo: Default::default(),
        running_browser_profiles: Default::default(),
        detected_antigravity: Default::default(),
        detected_agy_cli: None,
        ide_runtime: Default::default(),
        detected_local_hops: vec![],
        browser_registry: BrowserRegistrySummary::default(),
        events: vec![SwitchEvent {
            id: 7,
            account_id: "a1".into(),
            email: "secret.alpha@company.io".into(),
            target: "ide".into(),
            proxy_id: Some("p1".into()),
            local_port: Some(10901),
            success: true,
            message: "已切换 ide -> secret.alpha@company.io (us-clean-1)".into(),
            created_at: 1770000200,
        }],
        settings: AppSettings::default(),
        active_keyring_email: Some("secret.alpha@company.io".into()),
        active_agy_installation_id: None,
    };
    snap.settings.privacy_mask_accounts = true;
    snap.settings.auto_switch_order = vec!["a1".into()];

    win.update(cx, |root, window, cx| {
        let ws = root.view().clone().downcast::<Workspace>().unwrap();
        ws.update(cx, |w, cx| {
            w.apply_snapshot(snap, window, cx);
            w.expanded_proxy_bindings.insert("p1".into());
            assert!(w.is_privacy_masked());
        });
    })
    .unwrap();
    cx.run_until_parked();

    for tab in [
        NavTab::Dashboard,
        NavTab::Accounts,
        NavTab::Proxies,
        NavTab::Mihomo,
        NavTab::Routing,
        NavTab::Acp,
        NavTab::Mcp,
        NavTab::GeminiBridge,
        NavTab::IdeEnhance,
        NavTab::Cli,
        NavTab::Settings,
        NavTab::Events,
    ] {
        win.update(cx, |root, window, cx| {
            let ws = root.view().clone().downcast::<Workspace>().unwrap();
            ws.update(cx, |w, cx| {
                w.switch_tab(tab, window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
    }

    // 遮蔽态下逐个真实渲染账号管理弹窗、顺位编排弹窗与初始化向导
    win.update(cx, |root, window, cx| {
        let ws = root.view().clone().downcast::<Workspace>().unwrap();
        ws.update(cx, |w, cx| {
            w.account_view_mode = AccountViewMode::Table;
            w.switch_tab(NavTab::Accounts, window, cx);
            w.open_account_manage_modal("a1".into(), window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    win.update(cx, |root, window, cx| {
        let ws = root.view().clone().downcast::<Workspace>().unwrap();
        ws.update(cx, |w, cx| {
            w.close_account_manage_modal(cx);
            w.open_relay_order_modal(window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    win.update(cx, |root, window, cx| {
        let ws = root.view().clone().downcast::<Workspace>().unwrap();
        ws.update(cx, |w, cx| {
            w.network_topology_expanded = true;
            w.switch_tab(NavTab::Proxies, window, cx);
            w.close_relay_order_modal(cx);
            w.active_keyring_email = Some("unimported.user@gmail.com".into());
            w.open_onboarding_modal(cx);
            w.close_onboarding_modal(false, cx);
            w.open_edit_mihomo_sub_modal(
                "sub-1".into(),
                "测试订阅".into(),
                "https://sub.example/xxx".into(),
                window,
                cx,
            );
            assert!(w.mihomo_sub_modal.is_some());
            w.close_mihomo_sub_modal(cx);
            w.open_account_egress_picker_modal(
                Some("当前账号 pro-user@gmail.com 绑定节点与全局前置重复，请切换家宽：".into()),
                window,
                cx,
            );
            assert!(w.account_egress_picker_modal.is_some());
        });
    })
    .unwrap();
    cx.run_until_parked();

    win.update(cx, |root, _window, cx| {
        let ws = root.view().clone().downcast::<Workspace>().unwrap();
        ws.update(cx, |w, cx| {
            assert!(w.dismiss_top_overlay(cx));
            assert!(w.account_egress_picker_modal.is_none());
        });
    })
    .unwrap();
    cx.run_until_parked();
}

#[gpui_kit::test]
fn starred_and_location_filters_work_and_render_cleanly(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        agy_route::ui::theme::install(false, cx);
    });

    let win = cx.add_window(|window, cx| {
        let ws = cx.new(|cx| Workspace::new(None, window, cx));
        Root::new(ws, window, cx)
    });

    let proxy = ProxyNode {
        id: "p1".into(),
        name: "us-clean-1".into(),
        local_port: 10901,
        upstream_url: "socks5://u:p@203.0.113.11:12324".into(),
        local_hop: None,
        prefer_ipv6_local_dns: false,
        nature: "US".into(),
        enabled: true,
        bridge_mode: BridgeMode::Managed,
        external_port: None,
        country_code: Some("US".into()),
        isp: Some("AT&T".into()),
        external_relay: None,
        source: "manual".into(),
        last_egress_ip: Some("203.0.113.11".into()),
        last_latency_ms: Some(120),
        hk_redirected: Some(false),
        last_checked_at: Some(1770000000),
        last_error: None,
        notes: String::new(),
    };

    let make_acc = |id: &str, email: &str, starred: bool, quota: QuotaSnapshot| AccountRecord {
        id: id.into(),
        email: email.into(),
        name: None,
        token: OAuthToken::default(),
        bound_proxy_id: Some("p1".into()),
        browser_profile_dir: None,
        device_profile: DeviceProfile::generate(),
        quota: Some(quota),
        disabled: false,
        disabled_reason: None,
        created_at: 1770000000,
        last_used_at: None,
        notes: String::new(),
        cli_alias: String::new(),
        starred,
    };

    let accounts = vec![
        make_acc(
            "a_unstarred_val",
            "aaa_val@gmail.com",
            false,
            QuotaSnapshot {
                subscription_tier: Some("PRO".into()),
                validation_required: true,
                ide_ineligible: true,
                ineligible_reason_code: Some("VALIDATION_REQUIRED".into()),
                ..Default::default()
            },
        ),
        make_acc(
            "a_starred_val",
            "zzz_val@gmail.com",
            true,
            QuotaSnapshot {
                subscription_tier: Some("PRO".into()),
                validation_required: true,
                ide_ineligible: true,
                ineligible_reason_code: Some("VALIDATION_REQUIRED".into()),
                ..Default::default()
            },
        ),
        make_acc(
            "a_starred_loc",
            "mmm_loc@gmail.com",
            true,
            QuotaSnapshot {
                subscription_tier: Some("PRO".into()),
                ide_ineligible: true,
                ineligible_reason_code: Some("UNSUPPORTED_LOCATION".into()),
                ineligible_reason_message: Some(
                    "Your current account is not eligible for Antigravity, because it is not currently available in your location."
                        .into(),
                ),
                ..Default::default()
            },
        ),
    ];

    win.update(cx, |root, window, cx| {
        let ws = root.view().clone().downcast::<Workspace>().unwrap();
        ws.update(cx, |w, cx| {
            w.proxies = vec![proxy.clone()];
            w.accounts = accounts;
            w.switch_tab(NavTab::Accounts, window, cx);

            // 1. 全部异常里收藏号自动排在未收藏号前（即使邮箱字母更靠后）
            w.account_status_filter = agy_route::ui::workspace::AccountStatusFilter::Issue;
            let issue_ids: Vec<&str> = w.filtered_accounts().iter().map(|a| a.id.as_str()).collect();
            assert_eq!(issue_ids, vec!["a_starred_loc", "a_starred_val", "a_unstarred_val"]);

            // 2. 地区受限细化筛选仅命中送中号
            w.account_status_filter = agy_route::ui::workspace::AccountStatusFilter::Location;
            let loc_ids: Vec<&str> = w.filtered_accounts().iter().map(|a| a.id.as_str()).collect();
            assert_eq!(loc_ids, vec!["a_starred_loc"]);

            // 3. 需验证细化筛选仅命中需验证号
            w.account_status_filter = agy_route::ui::workspace::AccountStatusFilter::Validation;
            let val_ids: Vec<&str> = w.filtered_accounts().iter().map(|a| a.id.as_str()).collect();
            assert_eq!(val_ids, vec!["a_starred_val", "a_unstarred_val"]);

            // 4. 收藏过滤覆盖所有收藏号（无论地区受限还是需验证）
            w.account_status_filter = agy_route::ui::workspace::AccountStatusFilter::All;
            w.account_starred_only = true;
            let star_ids: Vec<&str> = w.filtered_accounts().iter().map(|a| a.id.as_str()).collect();
            assert_eq!(star_ids, vec!["a_starred_loc", "a_starred_val"]);

            // 5. 渲染卡片、列表、地区受限详情弹窗与导出凭据弹窗（明文 + 隐私遮蔽）不 panic
            w.open_account_manage_modal("a_starred_loc".into(), window, cx);
            cx.notify();
        });
    })
    .unwrap();
    cx.run_until_parked();

    win.update(cx, |root, _window, cx| {
        let ws = root.view().clone().downcast::<Workspace>().unwrap();
        ws.update(cx, |w, cx| {
            w.close_account_manage_modal(cx);
            for a in &mut w.accounts {
                a.token.refresh_token = "1//0gTEST_EXPORT_TOKEN_1234567890".into();
            }
            w.open_export_single_modal("a_starred_loc".into(), cx);
            w.set_export_format(
                agy_route::core::importer::ExportCredentialFormat::Delimited,
                cx,
            );
            w.settings.privacy_mask_accounts = true;
            cx.notify();
        });
    })
    .unwrap();
    cx.run_until_parked();

    win.update(cx, |root, window, cx| {
        let ws = root.view().clone().downcast::<Workspace>().unwrap();
        ws.update(cx, |w, cx| {
            w.close_export_modal(cx);
            w.settings.privacy_mask_accounts = false;
            w.account_view_mode = AccountViewMode::Table;
            w.switch_tab(NavTab::Accounts, window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    // 6. 验证代理有效负载统计（排除已封禁/停用/异常）与选节点排序及代理页渲染
    win.update(cx, |root, window, cx| {
        let ws = root.view().clone().downcast::<Workspace>().unwrap();
        ws.update(cx, |w, cx| {
            let mut p2 = proxy.clone();
            p2.id = "p2".into();
            p2.name = "us-clean-2".into();
            p2.local_port = 10902;
            w.proxies = vec![proxy.clone(), p2];

            // p1: 1 个健康在用 + 2 个封禁/停用 (active=1, total=3, cleanable_dead=2)
            // p2: 2 个健康在用 (active=2, total=2, cleanable_dead=0)
            let mut healthy1 = w.accounts[0].clone();
            healthy1.id = "h1".into();
            healthy1.email = "h1@gmail.com".into();
            healthy1.bound_proxy_id = Some("p1".into());
            healthy1.disabled = false;
            healthy1.quota = Some(QuotaSnapshot {
                subscription_tier: Some("PRO".into()),
                ..Default::default()
            });
            let mut banned1 = healthy1.clone();
            banned1.id = "b1".into();
            banned1.email = "b1@gmail.com".into();
            banned1.quota = Some(QuotaSnapshot {
                subscription_tier: Some("PRO".into()),
                ban_probe_status: Some("banned".into()),
                is_forbidden: true,
                ..Default::default()
            });
            let mut disabled1 = healthy1.clone();
            disabled1.id = "d1".into();
            disabled1.email = "d1@gmail.com".into();
            disabled1.disabled = true;

            let mut healthy2a = healthy1.clone();
            healthy2a.id = "h2a".into();
            healthy2a.email = "h2a@gmail.com".into();
            healthy2a.bound_proxy_id = Some("p2".into());
            let mut healthy2b = healthy2a.clone();
            healthy2b.id = "h2b".into();
            healthy2b.email = "h2b@gmail.com".into();

            w.accounts = vec![disabled1, banned1, healthy1, healthy2a, healthy2b];

            let st1 = w.proxy_bind_stats("p1");
            assert_eq!(st1.active, 1);
            assert_eq!(st1.total, 3);
            assert_eq!(st1.cleanable_dead, 2);

            let st2 = w.proxy_bind_stats("p2");
            assert_eq!(st2.active, 2);
            assert_eq!(st2.total, 2);
            assert_eq!(st2.cleanable_dead, 0);

            // 选节点排序优先按有效在用数：p1(在用1/共3) 排在 p2(在用2/共2) 前
            let free_ids: Vec<&str> = w
                .available_free_proxies(None)
                .iter()
                .map(|p| p.id.as_str())
                .collect();
            assert_eq!(free_ids, vec!["p1", "p2"]);

            // 展开占号列表顺序：在用排最前，其次封禁，最后停用
            let occ_ids: Vec<&str> = w
                .occupants_for_proxy("p1")
                .iter()
                .map(|a| a.id.as_str())
                .collect();
            assert_eq!(occ_ids, vec!["h1", "b1", "d1"]);

            w.expanded_proxy_bindings.insert("p1".into());
            w.switch_tab(NavTab::Proxies, window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    // 7. 验证「新增代理」弹窗智能识别粘贴 v2ray Base64 + IPv6 + #备注 自动拆填与渲染
    win.update(cx, |root, window, cx| {
        let ws = root.view().clone().downcast::<Workspace>().unwrap();
        ws.update(cx, |w, cx| {
            w.open_proxy_modal(None, false, window, cx);
            w.apply_smart_proxy_text(
                "socks://ZGVtb191c2VyOnBhc3MxMjM=@[2001:db8:4:1::1]:1080#demo-sg-v6",
                true,
                window,
                cx,
            );
            let pm = w.proxy_modal.as_ref().expect("proxy modal open");
            assert_eq!(pm.host.read(cx).value().as_str(), "2001:db8:4:1::1");
            assert_eq!(pm.port.read(cx).value().as_str(), "1080");
            assert_eq!(pm.username.read(cx).value().as_str(), "demo_user");
            assert_eq!(pm.password.read(cx).value().as_str(), "pass123");
            assert_eq!(pm.name.read(cx).value().as_str(), "demo-sg-v6");
            assert!(pm.smart_hint.as_ref().is_some_and(|(ok, _)| *ok));
            w.proxy_modal = None;
            cx.notify();
        });
    })
    .unwrap();
    cx.run_until_parked();

    // 8. 验证「Web 桥接」三模式切换、表单保存校验、Token 不回显及只读反代模板渲染
    win.update(cx, |root, window, cx| {
        let ws = root.view().clone().downcast::<Workspace>().unwrap();
        ws.update(cx, |w, cx| {
            use agy_route::core::models::GeminiBridgeTunnelMode;

            w.switch_tab(NavTab::GeminiBridge, window, cx);
            // 切到 CF 固定域名并保存（Token 持久化后输入框自动清空）
            w.set_gemini_bridge_mode(GeminiBridgeTunnelMode::CloudflareNamed, cx);
            w.gb_named_origin_input.update(cx, |st, cx| {
                st.set_value("https://bridge.demo.org/mcp", window, cx);
            });
            w.gb_tunnel_token_input.update(cx, |st, cx| {
                st.set_value("tok_secret_value_123456", window, cx);
            });
            assert!(w.save_gemini_bridge_config(window, cx, true));
            assert_eq!(w.settings.gemini_bridge_named_origin, "https://bridge.demo.org");
            assert_eq!(w.settings.gemini_bridge_tunnel_token, "tok_secret_value_123456");
            assert!(w.gb_tunnel_token_input.read(cx).value().is_empty());
        });
    })
    .unwrap();
    cx.run_until_parked();

    win.update(cx, |root, window, cx| {
        let ws = root.view().clone().downcast::<Workspace>().unwrap();
        ws.update(cx, |w, cx| {
            use agy_route::core::gemini_bridge::GeminiBridgeProbeReport;
            use agy_route::core::models::GeminiBridgeTunnelMode;

            // 切到自定义反代模式 + 开启可选本机 SSH 转发 + 展开参考模板 + 挂载连通性自检报告
            w.set_gemini_bridge_mode(GeminiBridgeTunnelMode::CustomReverseProxy, cx);
            w.settings.gemini_bridge_ssh_tunnel_enabled = true;
            w.gb_custom_origin_input.update(cx, |st, cx| {
                st.set_value("https://mcp.selfhost.dev/mcp/", window, cx);
            });
            w.gb_ssh_target_input.update(cx, |st, cx| {
                st.set_value("deploy@vps.selfhost.dev", window, cx);
            });
            w.gb_ssh_port_input.update(cx, |st, cx| {
                st.set_value("2222", window, cx);
            });
            w.gb_ssh_remote_port_input.update(cx, |st, cx| {
                st.set_value("14764", window, cx);
            });
            assert!(w.save_gemini_bridge_config(window, cx, true));
            assert_eq!(w.settings.gemini_bridge_custom_origin, "https://mcp.selfhost.dev");
            assert_eq!(w.settings.gemini_bridge_ssh_port, 2222);
            assert_eq!(w.settings.gemini_bridge_ssh_remote_port, 14764);

            w.gb_templates_expanded = true;
            w.gb_template_tab = 0;
            w.gb_probe_report = Some(GeminiBridgeProbeReport {
                local_port: 47645,
                local_port_ok: true,
                local_detail: "本机 127.0.0.1:47645 已监听".into(),
                checked_url: "https://mcp.selfhost.dev/mcp".into(),
                public_ok: true,
                public_status: Some(200),
                public_latency_ms: Some(128),
                public_detail: "HTTPS 证书有效 (128ms)".into(),
                summary: "端到端连通正常 (128ms)".into(),
            });
            cx.notify();
        });
    })
    .unwrap();
    cx.run_until_parked();
}
