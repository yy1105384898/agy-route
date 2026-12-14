use std::collections::HashMap;

use gpui_kit::StatefulInteractiveElement as _;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::core::models::{AccountRecord, SwitchTarget};
use crate::daemon::BackendCmd;
use crate::ui::assets::{CatalogIcon, lucide_icon};
use crate::ui::palette::Palette;
use crate::ui::widgets::{
    account_avatar_masked, extract_cpa_quota_groups, extract_w_5h_summary,
    kpi_card, quota_summary_badge, render_cpa_quota_panel, status_dot, tier_badge,
};
use crate::ui::workspace::{NavTab, Workspace};

/// 首屏总览：高信噪比白色毛玻璃布局，聚焦当前会话、实时路由与健康主力号快捷切换。
pub fn render(
    ws: &Workspace,
    this: &Entity<Workspace>,
    palette: &Palette,
) -> impl IntoElement {
    let total_accounts = ws.accounts.len();
    let healthy_accounts: Vec<&AccountRecord> = ws
        .accounts
        .iter()
        .filter(|a| ws.is_account_healthy(a))
        .collect();
    let healthy_cnt = healthy_accounts.len();
    let healthy_pro = healthy_accounts
        .iter()
        .filter(|a| matches!(a.tier_label(), "PRO" | "ULTRA"))
        .count();
    let healthy_free = healthy_accounts
        .iter()
        .filter(|a| a.tier_label() == "FREE")
        .count();

    let total_pro = ws
        .accounts
        .iter()
        .filter(|a| matches!(a.tier_label(), "PRO" | "ULTRA"))
        .count();
    let val_pro = ws
        .accounts
        .iter()
        .filter(|a| {
            !a.disabled
                && matches!(a.tier_label(), "PRO" | "ULTRA")
                && a.quota.as_ref().is_some_and(|q| q.validation_required)
        })
        .count();
    let ban_pro = ws
        .accounts
        .iter()
        .filter(|a| {
            !a.disabled
                && matches!(a.tier_label(), "PRO" | "ULTRA")
                && a.quota
                    .as_ref()
                    .is_some_and(|q| q.is_forbidden && !q.validation_required)
        })
        .count();

    let egress_enabled = ws.settings.proxy_egress_enabled;
    let enabled_proxies = ws.proxies.iter().filter(|p| p.enabled).count();
    let online_bridges = ws.bridges.iter().filter(|b| b.listening).count();
    let bound_accounts = ws
        .accounts
        .iter()
        .filter(|a| a.bound_proxy_id.is_some())
        .count();

    let hop_direct = ws.settings.default_local_hop.trim().is_empty();
    let hop_ok = hop_direct || ws.hop_status.online;
    let router_ok = if egress_enabled {
        ws.ide_router.listening && ws.ide_router.proxy_name.is_some()
    } else if hop_direct {
        true
    } else {
        ws.ide_router.listening && ws.hop_status.online
    };
    let router_conns = ws.ide_router.total_conns
        + ws.bridges.iter().map(|b| b.total_conns).sum::<u64>();

    let builtin_name = ws.settings.builtin_hop_short_name();
    let using_mihomo_hop = ws.settings.is_using_mihomo_hop();
    let hop_sub = if hop_direct {
        if egress_enabled {
            "直连家宽落地".to_string()
        } else {
            "代理出口已关 · 本机直连".to_string()
        }
    } else if using_mihomo_hop {
        let node_label = ws
            .mihomo
            .hop_node_name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("未选节点");
        if ws.hop_status.online || ws.mihomo.hop_active {
            format!(
                "{builtin_name} :{} · {node_label}",
                crate::core::models::MIHOMO_HOP_PORT
            )
        } else {
            format!(
                "{builtin_name} :{} 离线",
                crate::core::models::MIHOMO_HOP_PORT
            )
        }
    } else if ws.hop_status.online {
        format!(
            "本机Clash {} · {}ms",
            ws.hop_status.addr,
            ws.hop_status.latency_ms.unwrap_or(0)
        )
    } else {
        format!("本机Clash {} 离线", ws.hop_status.addr)
    };

    // 1. 顶部 3 格精炼指标（合并重复的「可用 Pro」与「健康可用」为单一健康账号卡）
    let health_sub = if val_pro > 0 || ban_pro > 0 {
        format!("Pro {healthy_pro}/{total_pro} · Free {healthy_free} · 异常 {}", val_pro + ban_pro)
    } else {
        format!("Pro {healthy_pro}/{total_pro} · Free {healthy_free}")
    };
    let kpi_row = h_flex()
        .w_full()
        .gap(px(12.))
        .child(kpi_card(
            "健康账号",
            format!("{healthy_cnt} / {total_accounts}"),
            health_sub,
            CatalogIcon::Users,
            palette.accent_blue,
            palette.blue_tint,
            palette,
        ))
        .child(kpi_card(
            "代理出口",
            if !egress_enabled {
                if hop_direct {
                    "已关闭 · 直连".to_string()
                } else if using_mihomo_hop {
                    format!("仅走{builtin_name}")
                } else {
                    "仅走本机Clash".to_string()
                }
            } else {
                format!("{online_bridges} / {enabled_proxies} 在线")
            },
            hop_sub,
            CatalogIcon::Waypoints,
            if !egress_enabled {
                if hop_ok {
                    palette.status_ok
                } else {
                    palette.status_warn
                }
            } else if hop_ok && online_bridges > 0 {
                palette.status_ok
            } else {
                palette.status_warn
            },
            if !egress_enabled {
                if hop_ok {
                    palette.ok_tint
                } else {
                    palette.warn_tint
                }
            } else if hop_ok && online_bridges > 0 {
                palette.ok_tint
            } else {
                palette.warn_tint
            },
            palette,
        ))
        .child(kpi_card(
            if egress_enabled { "独立路由" } else { "出站分流" },
            if !egress_enabled && hop_direct {
                "全部 → 本机直连".to_string()
            } else if !egress_enabled && router_ok {
                if using_mihomo_hop {
                    format!("全部 → {builtin_name}")
                } else {
                    "全部 → 本机Clash".to_string()
                }
            } else if router_ok {
                if ws.settings.ide_route_mode.eq_ignore_ascii_case("global") {
                    format!("全局落地 · :{}", ws.ide_router.port)
                } else {
                    format!("智能分流 · :{}", ws.ide_router.port)
                }
            } else {
                format!(":{} 待绑定", ws.ide_router.port)
            },
            if egress_enabled {
                format!("已绑 {bound_accounts}/{total_accounts} · 累计 {router_conns} 次")
            } else {
                format!("入口 :{} · 累计 {router_conns} 次", ws.ide_router.port)
            },
            CatalogIcon::ShieldCheck,
            if router_ok {
                palette.accent_indigo
            } else {
                palette.text_muted
            },
            if router_ok {
                palette.indigo_tint
            } else {
                palette.subtle_bg
            },
            palette,
        ));

    // 2. 中部双栏：左当前会话 + 右实时路由
    let middle_row = h_flex()
        .w_full()
        .gap(px(14.))
        .items_stretch()
        .child(div().flex_1().min_w_0().child(render_current_session_card(
            ws, this, palette,
        )))
        .child(
            div()
                .w(px(410.))
                .flex_shrink_0()
                .child(render_live_route_card(ws, this, palette)),
        );

    // 3. 底部：健康可用快捷切换（或精简开箱引导）
    let bottom_section = render_quick_switch_or_onboarding(ws, this, palette);

    let unmanaged_ide_alert = if ws.ide_runtime.running && !ws.ide_runtime.managed {
        let this_takeover = this.clone();
        let pid_count = ws.ide_runtime.running_pids.len();
        Some(
            h_flex()
                .w_full()
                .px(px(16.))
                .py(px(12.))
                .rounded_2xl()
                .bg(palette.warn_tint)
                .border_1()
                .border_color(palette.status_warn)
                .items_center()
                .justify_between()
                .gap(px(14.))
                .child(
                    h_flex()
                        .min_w_0()
                        .flex_1()
                        .items_center()
                        .gap(px(10.))
                        .child(lucide_icon(CatalogIcon::TriangleAlert, 16., palette.status_warn))
                        .child(
                            v_flex()
                                .min_w_0()
                                .flex_1()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(palette.text_primary)
                                        .child(format!(
                                            "Antigravity 未经独立路由 (:{}) 运行（{} 进程）",
                                            ws.settings.ide_router_port, pid_count
                                        )),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(palette.text_muted)
                                        .child("当前窗口未走隔离代理与前端注入"),
                                ),
                        ),
                )
                .child(
                    h_flex()
                        .id("btn-takeover-unmanaged-ide")
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(6.))
                        .px(px(13.))
                        .py(px(7.))
                        .rounded_lg()
                        .bg(palette.brand_gradient())
                        .shadow(palette.button_shadow())
                        .cursor_pointer()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.primary_fg)
                        .on_click(move |_, _, cx| {
                            let _ = this_takeover.update(cx, |w, _| {
                                w.send_cmd(BackendCmd::TakeoverRunningIde);
                            });
                        })
                        .child(lucide_icon(CatalogIcon::ShieldCheck, 13., palette.primary_fg))
                        .child("一键托管重启"),
                ),
        )
    } else {
        None
    };

    div()
        .id("dashboard-scroll")
        .test_support()
        .size_full()
        .min_h_0()
        .overflow_y_scroll()
        .pr(px(4.))
        .child(
            v_flex()
                .w_full()
                .gap(px(16.))
                .pb(px(12.))
                .child(kpi_row)
                .child(crate::ui::topology::render(ws, this, palette, true))
                .when_some(unmanaged_ide_alert, |el, alert| el.child(alert))
                .child(middle_row)
                .child(bottom_section),
        )
}

fn render_current_session_card(
    ws: &Workspace,
    this: &Entity<Workspace>,
    palette: &Palette,
) -> impl IntoElement {
    let active_email = ws.active_keyring_email.clone();
    let matched_account = active_email.as_deref().and_then(|em| {
        ws.accounts
            .iter()
            .find(|a| a.email.eq_ignore_ascii_case(em))
    });

    let this_capture = this.clone();
    let this_go_acc = this.clone();
    let this_best_next = this.clone();
    let this_cancel_auto = this.clone();

    let mut card = v_flex()
        .size_full()
        .p(px(18.))
        .gap(px(14.))
        .rounded_2xl()
        .bg(palette.card_bg)
        .border_1()
        .border_color(palette.border)
        .shadow(palette.card_shadow(false))
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(14.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(palette.text_primary)
                        .child("当前会话"),
                )
                .child(
                    div()
                        .id("dash-go-accounts")
                        .px(px(8.))
                        .py(px(3.))
                        .rounded_lg()
                        .cursor_pointer()
                        .hover(|s| s.bg(palette.subtle_bg).text_color(palette.text_primary))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.text_muted)
                        .on_click(move |_, _, cx| {
                            let _ = this_go_acc.update(cx, |w, cx| {
                                w.tab = NavTab::Accounts;
                                cx.notify();
                            });
                        })
                        .child("全部账号 →"),
                ),
        );

    if let Some(acc) = matched_account {
        let (w_pct, h_pct) = extract_w_5h_summary(acc);
        let cpa_groups = extract_cpa_quota_groups(acc);
        let egress_enabled = ws.settings.proxy_egress_enabled;
        let fallback_label = ws.egress_fallback_label();
        let proxy = ws.proxy_for(acc.bound_proxy_id.as_deref());
        let can_switch = (!egress_enabled
            || proxy.is_some_and(|p| p.enabled && p.hk_redirected != Some(true)))
            && !acc.disabled;

        let aid_ref = acc.id.clone();
        let aid_agy = acc.id.clone();
        let aid_app = acc.id.clone();
        let this_ref = this.clone();
        let this_agy = this.clone();
        let this_app = this.clone();

        // 账号头（极简一行：头像 + 邮箱 + 档位 + 状态灯 + 右侧配额汇总）
        card = card.child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap(px(12.))
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(10.))
                        .min_w_0()
                        .child(account_avatar_masked(
                            &acc.email,
                            acc.tier_label(),
                            ws.is_privacy_masked(),
                            38.,
                            palette,
                        ))
                        .child(
                            v_flex()
                                .min_w_0()
                                .gap(px(3.))
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap(px(7.))
                                        .min_w_0()
                                        .child(
                                            div()
                                                .text_size(px(14.5))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(palette.text_primary)
                                                .truncate()
                                                .child(ws.display_email(&acc.email)),
                                        )
                                        .child(tier_badge(acc.tier_label(), palette)),
                                )
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap(px(6.))
                                        .child(status_dot(palette.status_ok, true, 6.))
                                        .child(
                                            div()
                                                .text_size(px(11.))
                                                .text_color(palette.text_muted)
                                                .truncate()
                                                .child(if !egress_enabled {
                                                    format!("代理出口已关闭 · {fallback_label}")
                                                } else {
                                                    match proxy {
                                                        Some(p) => format!(
                                                            "{} · :{} · {}",
                                                            p.name,
                                                            p.effective_port(),
                                                            p.last_egress_ip
                                                                .as_deref()
                                                                .unwrap_or("待测出口")
                                                        ),
                                                        None => "未绑定代理出口".into(),
                                                    }
                                                }),
                                        ),
                                ),
                        ),
                )
                .child(quota_summary_badge(w_pct, h_pct, palette)),
        );

        // 单行极简中性白玻璃路由条（合并原两条重复绿色横幅）
        let router = &ws.ide_router;
        let hop_direct = ws.settings.default_local_hop.trim().is_empty();
        let router_ok = if egress_enabled {
            router.listening && router.proxy_name.is_some()
        } else if hop_direct {
            true
        } else {
            router.listening && ws.hop_status.online
        };
        let route_err = egress_enabled && proxy.is_none();
        let route_summary = if !egress_enabled {
            if hop_direct {
                "代理出口已关闭 · 本机直连（系统网络 / Clash TUN）".into()
            } else {
                format!(
                    ":{} → {fallback_label}（保留现存分流）{}",
                    router.port,
                    if ws.settings.ide_force_http1 {
                        " · HTTP/1.1"
                    } else {
                        ""
                    }
                )
            }
        } else {
            match (&router.proxy_name, proxy) {
                (Some(pname), _) => format!(
                    ":{} → {} ({}){}",
                    router.port,
                    pname,
                    router.egress_ip.as_deref().unwrap_or("待测IP"),
                    if ws.settings.ide_force_http1 {
                        " · HTTP/1.1"
                    } else {
                        ""
                    }
                ),
                (None, None) => "未绑定代理出口，已阻止直连".into(),
                (None, Some(_)) => format!(":{} 待激活", router.port),
            }
        };
        let auto_badge = if ws.auto_switch.enabled {
            let mode_txt = if ws.auto_switch.mode.eq_ignore_ascii_case("notify") {
                "提醒换号"
            } else {
                "自动换号"
            };
            let trig_txt = if ws.auto_switch.trigger_pct > 0 {
                format!("≤{}%", ws.auto_switch.trigger_pct)
            } else {
                "耗尽".into()
            };
            format!("{mode_txt} · {trig_txt}")
        } else {
            "自动换号: 关".into()
        };

        card = card.child(
            h_flex()
                .w_full()
                .px(px(11.))
                .py(px(8.))
                .rounded_xl()
                .bg(palette.muted_surface_bg)
                .border_1()
                .border_color(if route_err {
                    palette.status_err.opacity(0.35)
                } else {
                    palette.border
                })
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(7.))
                        .min_w_0()
                        .flex_1()
                        .child(status_dot(
                            if router_ok {
                                palette.status_ok
                            } else if route_err {
                                palette.status_err
                            } else {
                                palette.status_warn
                            },
                            router_ok,
                            7.,
                        ))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if route_err {
                                    palette.status_err
                                } else {
                                    palette.text_secondary
                                })
                                .truncate()
                                .child(route_summary),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .px(px(8.))
                        .py(px(2.))
                        .rounded_full()
                        .bg(if ws.auto_switch.enabled {
                            palette.primary_bg
                        } else {
                            palette.subtle_bg
                        })
                        .text_size(px(10.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if ws.auto_switch.enabled {
                            palette.primary_fg
                        } else {
                            palette.text_muted
                        })
                        .child(auto_badge),
                ),
        );

        // 自动换号动态状态条（倒计时 / 半自动提醒 / Agent 工作中防打断挂起 / 空闲确认）
        if let (Some(rem), Some(target_em)) = (
            ws.auto_switch.countdown_secs_remaining,
            ws.auto_switch.pending_target_email.as_ref(),
        ) {
            let target_px = ws
                .auto_switch
                .pending_target_proxy
                .as_deref()
                .unwrap_or("-");
            let masked_target = ws.display_email(target_em);
            let target_label = match ws.auto_switch.pending_target_alias.as_deref() {
                Some(al) if !al.is_empty() => format!("[{al}] {masked_target}"),
                _ => masked_target,
            };
            card = card.child(
                h_flex()
                    .w_full()
                    .px(px(11.))
                    .py(px(8.))
                    .rounded_xl()
                    .bg(palette.warn_tint)
                    .border_1()
                    .border_color(palette.status_warn)
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.status_warn)
                            .truncate()
                            .child(format!("{rem}s 后切至 {target_label} ({target_px}) 并重启 Antigravity")),
                    )
                    .child(
                        h_flex()
                            .id("dash-cancel-autoswitch")
                            .px(px(9.))
                            .py(px(4.))
                            .rounded_md()
                            .bg(palette.card_solid_bg)
                            .border_1()
                            .border_color(palette.status_warn)
                            .cursor_pointer()
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.status_warn)
                            .on_click(move |_, _, cx| {
                                let _ = this_cancel_auto.update(cx, |w, _| {
                                    w.send_cmd(BackendCmd::CancelPendingAutoSwitch);
                                });
                            })
                            .child("取消"),
                    ),
            );
        } else if let (Some(notify_id), Some(notify_em)) = (
            ws.auto_switch.notify_target_id.clone(),
            ws.auto_switch.notify_target_email.as_ref(),
        ) {
            let masked_notify = ws.display_email(notify_em);
            let target_label = match ws.auto_switch.notify_target_alias.as_deref() {
                Some(al) if !al.is_empty() => format!("[{al}] {masked_notify}"),
                _ => masked_notify,
            };
            let this_sw_now = this.clone();
            card = card.child(
                h_flex()
                    .w_full()
                    .px(px(11.))
                    .py(px(8.))
                    .rounded_xl()
                    .bg(palette.indigo_tint)
                    .border_1()
                    .border_color(palette.accent_indigo.opacity(0.45))
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.accent_indigo)
                            .truncate()
                            .child(format!("余量已达阈值 · 建议切换至 {target_label}")),
                    )
                    .child(
                        h_flex()
                            .gap(px(6.))
                            .flex_shrink_0()
                            .child(
                                div()
                                    .id("dash-notify-switch-now")
                                    .px(px(9.))
                                    .py(px(4.))
                                    .rounded_md()
                                    .bg(palette.primary_bg)
                                    .cursor_pointer()
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.primary_fg)
                                    .on_click(move |_, _, cx| {
                                        let id = notify_id.clone();
                                        let _ = this_sw_now.update(cx, |w, cx| {
                                            w.trigger_switch(id, SwitchTarget::Classic, true, false, cx);
                                        });
                                    })
                                    .child("立即切换"),
                            )
                            .child(
                                div()
                                    .id("dash-notify-dismiss")
                                    .px(px(8.))
                                    .py(px(4.))
                                    .rounded_md()
                                    .bg(palette.card_solid_bg)
                                    .border_1()
                                    .border_color(palette.border)
                                    .cursor_pointer()
                                    .text_size(px(11.))
                                    .text_color(palette.text_secondary)
                                    .on_click(move |_, _, cx| {
                                        let _ = this_cancel_auto.update(cx, |w, _| {
                                            w.send_cmd(BackendCmd::CancelPendingAutoSwitch);
                                        });
                                    })
                                    .child("稍后"),
                            ),
                    ),
            );
        } else if ws.auto_switch.enabled
            && ws.auto_switch.depleted_group.is_some()
            && ws.auto_switch.is_turn_running
        {
            let cnt = ws.auto_switch.active_agent_count.max(1);
            card = card.child(
                h_flex()
                    .w_full()
                    .px(px(11.))
                    .py(px(7.))
                    .rounded_xl()
                    .bg(palette.warn_tint)
                    .border_1()
                    .border_color(palette.status_warn.opacity(0.45))
                    .items_center()
                    .gap(px(7.))
                    .child(status_dot(palette.status_warn, true, 7.))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.status_warn)
                            .truncate()
                            .child(format!(
                                "余量达阈值 · {cnt} 个 Agent 运行中，结束后自动接力"
                            )),
                    ),
            );
        } else if let Some(grace_rem) = ws.auto_switch.idle_grace_remaining_secs {
            card = card.child(
                h_flex()
                    .w_full()
                    .px(px(11.))
                    .py(px(7.))
                    .rounded_xl()
                    .bg(palette.muted_surface_bg)
                    .border_1()
                    .border_color(palette.border)
                    .items_center()
                    .gap(px(7.))
                    .child(status_dot(palette.accent_blue, true, 7.))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(palette.text_secondary)
                            .truncate()
                            .child(format!("Agent 任务已结束，确认空闲中 ({grace_rem}s)…")),
                    ),
            );
        }

        // CPA 风格分组额度面板（GEMINI 模型 / CLAUDE 和 GPT 模型，每组展示 5 小时限额 + 周限额）
        if !cpa_groups.is_empty() {
            card = card.child(render_cpa_quota_panel(&cpa_groups, palette));
        }

        // 底部动作栏：主按钮始终保留「启动 Antigravity / 重启 Antigravity」，与「启动 agy」「刷新额度」「接力下一 Pro」并列不互相顶掉
        let this_launch_ide = this.clone();
        let this_takeover_ide = this.clone();
        let ide_running = ws.ide_runtime.running;
        let ide_managed = ws.ide_runtime.managed;
        let restart_armed = ide_running && ide_managed && ws.is_ide_switch_armed(&aid_app);

        let ide_primary_btn = h_flex()
            .id("dash-cur-ide")
            .items_center()
            .gap(px(6.))
            .px(px(14.))
            .py(px(7.5))
            .rounded_xl()
            .bg(if restart_armed {
                palette.warn_tint.into()
            } else if ide_running && !ide_managed {
                palette.warn_tint.into()
            } else {
                palette.brand_gradient()
            })
            .when(restart_armed || (ide_running && !ide_managed), |el| {
                el.border_1().border_color(palette.status_warn)
            })
            .cursor_pointer()
            .opacity(if can_switch { 1.0 } else { 0.45 })
            .shadow(palette.button_shadow())
            .text_size(px(12.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(if restart_armed || (ide_running && !ide_managed) {
                palette.status_warn
            } else {
                palette.primary_fg
            })
            .on_click(move |_, _, cx| {
                if !can_switch {
                    return;
                }
                if !ide_running {
                    let _ = this_launch_ide.update(cx, |w, _| {
                        w.send_cmd(BackendCmd::LaunchIdeWithActiveRoute);
                    });
                } else if !ide_managed {
                    let _ = this_takeover_ide.update(cx, |w, _| {
                        w.send_cmd(BackendCmd::TakeoverRunningIde);
                    });
                } else {
                    let id = aid_app.clone();
                    let _ = this_app.update(cx, |w, cx| {
                        w.request_ide_switch_with_confirm(id, cx);
                    });
                }
            })
            .child(lucide_icon(
                CatalogIcon::Monitor,
                13.,
                if restart_armed || (ide_running && !ide_managed) {
                    palette.status_warn
                } else {
                    palette.primary_fg
                },
            ))
            .child(if !ide_running {
                "启动 Antigravity"
            } else if !ide_managed {
                "托管重启 Antigravity"
            } else if restart_armed {
                "确认重启 Antigravity?"
            } else {
                "重启 Antigravity"
            });

        let best_next_btn = ws.recommended_next.clone().map(|next_cand| {
            let short = ws.display_short_label(&next_cand.cli_alias, &next_cand.email);
            let btn_label = match next_cand.queue_position {
                Some(pos) => format!("接力 #{pos} ({short})"),
                None => format!("接力下一 Pro ({short})"),
            };
            h_flex()
                .id("dash-best-next-ide")
                .items_center()
                .gap(px(5.))
                .px(px(12.))
                .py(px(7.5))
                .rounded_xl()
                .bg(palette.indigo_tint)
                .border_1()
                .border_color(palette.accent_indigo.opacity(0.35))
                .cursor_pointer()
                .hover(|s| s.opacity(0.88))
                .text_size(px(12.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette.accent_indigo)
                .on_click(move |_, _, cx| {
                    let _ = this_best_next.update(cx, |w, _| {
                        w.send_cmd(BackendCmd::SwitchToBestNextIde);
                    });
                })
                .child(lucide_icon(CatalogIcon::Zap, 13., palette.accent_indigo))
                .child(btn_label)
        });

        card = card.child(
            h_flex()
                .mt_auto()
                .w_full()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .child(ide_primary_btn)
                .child(
                    h_flex()
                        .id("dash-cur-agy")
                        .items_center()
                        .gap(px(5.))
                        .px(px(12.))
                        .py(px(7.5))
                        .rounded_xl()
                        .border_1()
                        .border_color(palette.border)
                        .bg(palette.card_solid_bg)
                        .cursor_pointer()
                        .opacity(if can_switch { 1.0 } else { 0.45 })
                        .hover(|s| s.bg(palette.subtle_bg))
                        .text_size(px(12.))
                        .text_color(palette.text_primary)
                        .on_click(move |_, _, cx| {
                            if !can_switch {
                                return;
                            }
                            let id = aid_agy.clone();
                            let _ = this_agy.update(cx, |w, cx| {
                                w.trigger_switch(id, SwitchTarget::Agy, true, false, cx);
                            });
                        })
                        .child(lucide_icon(
                            CatalogIcon::Terminal,
                            13.,
                            palette.text_secondary,
                        ))
                        .child("启动 agy"),
                )
                .child(
                    h_flex()
                        .id("dash-cur-refresh")
                        .items_center()
                        .gap(px(5.))
                        .px(px(12.))
                        .py(px(7.5))
                        .rounded_xl()
                        .border_1()
                        .border_color(palette.border)
                        .bg(palette.card_solid_bg)
                        .cursor_pointer()
                        .opacity(if can_switch { 1.0 } else { 0.45 })
                        .hover(|s| s.bg(palette.subtle_bg))
                        .text_size(px(12.))
                        .text_color(palette.text_secondary)
                        .on_click(move |_, _, cx| {
                            if !can_switch {
                                return;
                            }
                            let id = aid_ref.clone();
                            let _ = this_ref.update(cx, |w, cx| w.trigger_refresh_quota(id, cx));
                        })
                        .child(lucide_icon(
                            CatalogIcon::RefreshCw,
                            13.,
                            palette.text_secondary,
                        ))
                        .child("刷新额度"),
                )
                .when_some(best_next_btn, |el, btn| el.child(btn)),
        );
    } else {
        let email_hint = active_email
            .as_deref()
            .map(|e| ws.display_email(e))
            .unwrap_or_else(|| "未检测到当前登录账号".to_string());
        card = card.child(
            v_flex()
                .flex_1()
                .p(px(16.))
                .gap(px(12.))
                .rounded_xl()
                .bg(palette.muted_surface_bg)
                .border_1()
                .border_dashed()
                .border_color(palette.border)
                .justify_center()
                .child(
                    div()
                        .text_size(px(13.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary)
                        .child(email_hint),
                )
                .child(
                    h_flex()
                        .id("dash-capture-btn")
                        .self_start()
                        .items_center()
                        .gap(px(6.))
                        .px(px(14.))
                        .py(px(7.5))
                        .rounded_xl()
                        .bg(palette.primary_bg)
                        .cursor_pointer()
                        .shadow(palette.button_shadow())
                        .text_size(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.primary_fg)
                        .on_click(move |_, _, cx| {
                            let _ = this_capture.update(cx, |w, _| {
                                w.send_cmd(BackendCmd::CaptureSystemKeyring);
                            });
                        })
                        .child(lucide_icon(CatalogIcon::Download, 13., palette.primary_fg))
                        .child("捕获当前账号"),
                ),
        );
    }

    card
}

/// 右侧「实时路由」卡：展示前置跳板状态与按域名聚合后的最近路由命中。
fn render_live_route_card(
    ws: &Workspace,
    this: &Entity<Workspace>,
    palette: &Palette,
) -> impl IntoElement {
    let this_go_proxies = this.clone();
    let this_go_routing = this.clone();

    // 汇总并按 (port, target) 去重聚合计数，保留最新命中顺序前 6 项
    let mut raw_hits: Vec<(u16, String, String, bool, i64)> = Vec::new();
    for h in &ws.ide_router.recent_hosts {
        raw_hits.push((
            ws.ide_router.port,
            h.target.clone(),
            h.route.clone(),
            h.ok,
            h.timestamp,
        ));
    }
    for b in &ws.bridges {
        for h in &b.recent_hosts {
            raw_hits.push((
                b.local_port,
                h.target.clone(),
                if h.route.is_empty() {
                    "account".into()
                } else {
                    h.route.clone()
                },
                h.ok,
                h.timestamp,
            ));
        }
    }
    raw_hits.sort_by(|a, b| b.4.cmp(&a.4));

    struct AggHit {
        port: u16,
        target: String,
        route: String,
        ok: bool,
        count: usize,
        latest_ts: i64,
    }
    let mut map: HashMap<(u16, String), AggHit> = HashMap::new();
    for (port, target, route, ok, ts) in raw_hits {
        let key = (port, target.clone());
        map.entry(key)
            .and_modify(|e| {
                e.count += 1;
                if ts > e.latest_ts {
                    e.latest_ts = ts;
                    e.ok = ok;
                    e.route = route.clone();
                }
            })
            .or_insert(AggHit {
                port,
                target,
                route,
                ok,
                count: 1,
                latest_ts: ts,
            });
    }
    let mut agg_hits: Vec<AggHit> = map.into_values().collect();
    agg_hits.sort_by(|a, b| b.latest_ts.cmp(&a.latest_ts));
    agg_hits.truncate(6);

    let mut feed = v_flex().w_full().gap(px(5.));
    if agg_hits.is_empty() {
        feed = feed.child(
            div()
                .w_full()
                .p(px(14.))
                .rounded_xl()
                .bg(palette.muted_surface_bg)
                .border_1()
                .border_dashed()
                .border_color(palette.border)
                .text_size(px(11.5))
                .text_color(palette.text_faint)
                .child("暂无转发记录"),
        );
    } else {
        for h in agg_hits {
            feed = feed.child(
                h_flex()
                    .w_full()
                    .px(px(10.))
                    .py(px(6.))
                    .rounded_xl()
                    .bg(palette.muted_surface_bg)
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(7.))
                            .min_w_0()
                            .child(status_dot(
                                if h.ok {
                                    palette.status_ok
                                } else {
                                    palette.status_err
                                },
                                false,
                                6.,
                            ))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_faint)
                                    .child(format!(":{}", h.port)),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_primary)
                                    .truncate()
                                    .child(h.target),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(6.))
                            .when(h.count > 1, |el| {
                                el.child(
                                    div()
                                        .px(px(5.5))
                                        .py(px(1.))
                                        .rounded_full()
                                        .bg(palette.subtle_bg)
                                        .text_size(px(10.))
                                        .text_color(palette.text_muted)
                                        .child(format!("×{}", h.count)),
                                )
                            })
                            .child({
                                let (badge_text, badge_bg, badge_fg) = if !h.ok {
                                    ("阻断", palette.err_tint, palette.status_err)
                                } else {
                                    match h.route.as_str() {
                                        "hop" => ("前置", palette.ok_tint, palette.status_ok),
                                        "direct" => ("直连", palette.warn_tint, palette.accent_amber),
                                        _ => ("账号", palette.indigo_tint, palette.accent_indigo),
                                    }
                                };
                                div()
                                    .px(px(6.))
                                    .py(px(1.5))
                                    .rounded_full()
                                    .bg(badge_bg)
                                    .text_size(px(10.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(badge_fg)
                                    .child(badge_text)
                            }),
                    ),
            );
        }
    }

    v_flex()
        .size_full()
        .p(px(18.))
        .gap(px(12.))
        .rounded_2xl()
        .bg(palette.card_bg)
        .border_1()
        .border_color(palette.border)
        .shadow(palette.card_shadow(false))
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(7.))
                        .child(
                            div()
                                .text_size(px(14.))
                                .font_weight(FontWeight::BOLD)
                                .text_color(palette.text_primary)
                                .child("实时路由"),
                        )
                        .child({
                            let is_global =
                                ws.settings.ide_route_mode.eq_ignore_ascii_case("global");
                            div()
                                .id("dash-route-mode-jump")
                                .px(px(7.))
                                .py(px(1.5))
                                .rounded_full()
                                .bg(if is_global {
                                    palette.subtle_bg
                                } else {
                                    palette.indigo_tint
                                })
                                .cursor_pointer()
                                .hover(|s| s.opacity(0.85))
                                .text_size(px(10.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if is_global {
                                    palette.text_secondary
                                } else {
                                    palette.accent_indigo
                                })
                                .on_click(move |_, window, cx| {
                                    let _ = this_go_routing.update(cx, |w, cx| {
                                        w.switch_tab(NavTab::Routing, window, cx);
                                    });
                                })
                                .child(if is_global { "全局" } else { "分流" })
                        }),
                )
                .child(
                    div()
                        .id("dash-go-proxies")
                        .px(px(8.))
                        .py(px(3.))
                        .rounded_lg()
                        .cursor_pointer()
                        .hover(|s| s.bg(palette.subtle_bg).text_color(palette.text_primary))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.text_muted)
                        .on_click(move |_, _, cx| {
                            let _ = this_go_proxies.update(cx, |w, cx| {
                                w.tab = NavTab::Proxies;
                                cx.notify();
                            });
                        })
                        .child("管理节点 →"),
                ),
        )
        .child(
            v_flex()
                .w_full()
                .gap(px(6.))
                .child(
                    div()
                        .text_size(px(11.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.text_faint)
                        .child("最近命中域名"),
                )
                .child(feed),
        )
}

fn render_quick_switch_or_onboarding(
    ws: &Workspace,
    this: &Entity<Workspace>,
    palette: &Palette,
) -> impl IntoElement {
    let active_em = ws.active_keyring_email.as_deref();
    let active_acc = active_em.and_then(|em| {
        ws.accounts
            .iter()
            .find(|a| a.email.eq_ignore_ascii_case(em))
    });

    // 与后台自动换号 100% 同源的实时接力顺位（优先用户编排队列，按设置决定是否回退池内健康号）
    let ranked_next = crate::core::autoswitch::rank_auto_switch_candidates_with_egress(
        &ws.accounts,
        &ws.proxies,
        active_acc.map(|a| a.id.as_str()),
        active_em,
        "",
        ws.auto_switch.active_model.as_deref().unwrap_or(""),
        &ws.settings.auto_switch_quota_group,
        ws.settings.auto_switch_min_pct,
        ws.settings.auto_switch_trigger_pct,
        &ws.settings.auto_switch_order,
        ws.settings.auto_switch_fallback_pool,
        ws.settings.proxy_egress_enabled,
        &ws.settings.default_local_hop,
        chrono::Utc::now().timestamp(),
    );

    if active_acc.is_none() && ranked_next.is_empty() {
        let this_px = this.clone();
        let this_imp = this.clone();
        let this_oauth = this.clone();
        let this_pick_ag = this.clone();
        let this_install_lnk = this.clone();
        let this_install_cfx = this.clone();

        let ag_ok = ws.detected_antigravity.path.is_some();
        let lnk_ok = ws.ide_shortcut_installed;
        let px_ok = !ws.proxies.is_empty();
        let cfx_ok = ws.camoufox.available;
        let cfx_installing = ws.camoufox_install.is_some();

        let doctor_pill = |id: &'static str,
                           ok: bool,
                           title: &'static str,
                           sub: String,
                           action_label: &'static str,
                           on_click: Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>| {
            h_flex()
                .id(id)
                .flex_1()
                .min_w_0()
                .px(px(12.))
                .py(px(10.))
                .rounded_xl()
                .bg(palette.muted_surface_bg)
                .border_1()
                .border_color(if ok {
                    palette.status_ok.opacity(0.4)
                } else {
                    palette.border
                })
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    v_flex()
                        .min_w_0()
                        .flex_1()
                        .gap(px(2.))
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(6.))
                                .child(status_dot(
                                    if ok {
                                        palette.status_ok
                                    } else {
                                        palette.status_warn
                                    },
                                    ok,
                                    6.5,
                                ))
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(palette.text_primary)
                                        .child(title),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(10.5))
                                .text_color(palette.text_muted)
                                .truncate()
                                .child(sub),
                        ),
                )
                .when(!ok, |el| {
                    el.child(
                        div()
                            .id(SharedString::from(format!("{id}-act")))
                            .flex_shrink_0()
                            .px(px(8.))
                            .py(px(4.))
                            .rounded_md()
                            .bg(palette.indigo_tint)
                            .cursor_pointer()
                            .text_size(px(10.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.accent_indigo)
                            .on_click(move |ev, win, cx| on_click(ev, win, cx))
                            .child(action_label),
                    )
                })
        };

        let this_go_px = this.clone();
        return v_flex()
            .w_full()
            .p(px(18.))
            .gap(px(14.))
            .rounded_2xl()
            .bg(palette.card_bg)
            .border_1()
            .border_color(palette.border)
            .shadow(palette.card_shadow(false))
            .child(
                div()
                    .text_size(px(14.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(palette.text_primary)
                    .child("环境准备"),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap(px(10.))
                    .child(doctor_pill(
                        "doc-ag",
                        ag_ok,
                        "Antigravity 客户端",
                        ws.detected_antigravity
                            .version
                            .as_deref()
                            .map(|v| format!("已定位 v{v}"))
                            .unwrap_or_else(|| "未检测到安装路径".into()),
                        "浏览选择",
                        Box::new(move |_, _, cx| {
                            let _ = this_pick_ag.update(cx, |w, _| {
                                w.send_cmd(BackendCmd::PickExecutablePath {
                                    target: "antigravity".into(),
                                });
                            });
                        }),
                    ))
                    .child(doctor_pill(
                        "doc-lnk",
                        lnk_ok,
                        "Antigravity 启动器",
                        if lnk_ok {
                            if cfg!(target_os = "macos") {
                                "桌面与应用程序已安装".into()
                            } else {
                                "桌面与开始菜单已安装".into()
                            }
                        } else {
                            "建议安装防误点直连".into()
                        },
                        "一键安装",
                        Box::new(move |_, _, cx| {
                            let _ = this_install_lnk.update(cx, |w, _| {
                                w.send_cmd(BackendCmd::InstallIdeShortcut);
                            });
                        }),
                    ))
                    .child(doctor_pill(
                        "doc-px",
                        px_ok,
                        "隔离代理节点",
                        if px_ok {
                            format!("已配置 {} 个节点", ws.proxies.len())
                        } else {
                            "尚未添加代理节点".into()
                        },
                        "添加节点",
                        Box::new(move |_, _, cx| {
                            let _ = this_go_px.update(cx, |w, cx| {
                                w.tab = NavTab::Proxies;
                                cx.notify();
                            });
                        }),
                    ))
                    .child(doctor_pill(
                        "doc-cfx",
                        cfx_ok,
                        "隔离浏览器 (可选)",
                        if cfx_ok {
                            ws.camoufox
                                .version
                                .clone()
                                .unwrap_or_else(|| "Camoufox 已就绪".into())
                        } else if cfx_installing {
                            "正在后台下载安装…".into()
                        } else {
                            "用于 OAuth / 过验证 / 申诉".into()
                        },
                        if cfx_installing { "安装中…" } else { "在线安装" },
                        Box::new(move |_, _, cx| {
                            if cfx_installing {
                                return;
                            }
                            let _ = this_install_cfx.update(cx, |w, _| {
                                w.send_cmd(BackendCmd::InstallCamoufox { proxy_addr: None });
                            });
                        }),
                    )),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap(px(12.))
                    .child(step_guide_card(
                        "step-1-sync",
                        "01",
                        "添加代理节点",
                        "导入 SOCKS5 / HTTP 节点或粘贴代理列表",
                        "前往代理桥",
                        CatalogIcon::Waypoints,
                        palette,
                        move |_, _, cx| {
                            let _ = this_px.update(cx, |w, cx| {
                                w.tab = NavTab::Proxies;
                                cx.notify();
                            });
                        },
                    ))
                    .child(step_guide_card(
                        "step-2-import",
                        "02",
                        "导入已有账号",
                        "从本地账号目录或 JSON 批量导入凭据",
                        "导入账号",
                        CatalogIcon::FolderInput,
                        palette,
                        move |_, window, cx| {
                            let _ = this_imp.update(cx, |w, cx| w.open_import_modal(window, cx));
                        },
                    ))
                    .child(step_guide_card(
                        "step-3-oauth",
                        "03",
                        "添加新账号",
                        "支持隔离浏览器 OAuth 或 Refresh Token 直录",
                        "添加账号",
                        CatalogIcon::ShieldCheck,
                        palette,
                        move |_, window, cx| {
                            let _ = this_oauth.update(cx, |w, cx| w.open_oauth_modal(window, cx));
                        },
                    )),
            );
    }

    let this_open_order_hdr = this.clone();
    let this_toggle_expand = this.clone();
    let ordered_count = ws
        .settings
        .auto_switch_order
        .iter()
        .filter(|id| ws.accounts.iter().any(|a| &a.id == *id))
        .count();
    let total_chain_len = usize::from(active_acc.is_some()) + ranked_next.len();

    let arrow_connector = |strong: bool| {
        h_flex()
            .flex_shrink_0()
            .w(px(26.))
            .h(px(26.))
            .rounded_full()
            .bg(if strong {
                palette.indigo_tint
            } else {
                palette.subtle_bg
            })
            .border_1()
            .border_color(if strong {
                palette.accent_indigo.opacity(0.32)
            } else {
                palette.border
            })
            .items_center()
            .justify_center()
            .child(lucide_icon(
                CatalogIcon::ArrowRight,
                13.,
                if strong {
                    palette.accent_indigo
                } else {
                    palette.text_muted
                },
            ))
    };

    let render_empty_slot = |id: &'static str, title: &'static str, hint: &'static str| {
        let this_open = this.clone();
        v_flex()
            .id(id)
            .flex_1()
            .min_w_0()
            .p(px(14.))
            .gap(px(8.))
            .rounded_2xl()
            .bg(palette.muted_surface_bg)
            .border_1()
            .border_dashed()
            .border_color(palette.border)
            .justify_center()
            .items_center()
            .cursor_pointer()
            .hover(|s| s.border_color(palette.accent_indigo).bg(palette.indigo_tint))
            .on_click(move |_, window, cx| {
                let _ = this_open.update(cx, |w, cx| w.open_relay_order_modal(window, cx));
            })
            .child(
                div()
                    .text_size(px(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette.text_secondary)
                    .child(title),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(palette.text_muted)
                    .child(hint),
            )
            .into_any_element()
    };

    // 槽位 1（最左）：当前正在使用的账号
    let slot_current: AnyElement = if let Some(cur) = active_acc {
        let proxy = ws.proxy_for(cur.bound_proxy_id.as_deref());
        let (w_pct, h_pct) = extract_w_5h_summary(cur);
        let cur_qpos = ws
            .settings
            .auto_switch_order
            .iter()
            .position(|id| id == &cur.id)
            .map(|i| i + 1);
        let alias_clean = cur.cli_alias.trim().to_string();
        let trigger_hint = if ws.settings.auto_switch_enabled {
            let mode_s = if ws.settings.auto_switch_mode.eq_ignore_ascii_case("notify") {
                "提醒切至下一号"
            } else {
                "空闲后自动切至下一号"
            };
            if ws.settings.auto_switch_trigger_pct > 0 {
                format!("余量 ≤ {}% 时{mode_s}", ws.settings.auto_switch_trigger_pct)
            } else {
                format!("耗尽时{mode_s}")
            }
        } else {
            "手动接力模式（未开自动换号）".to_string()
        };

        v_flex()
            .flex_1()
            .min_w_0()
            .p(px(14.))
            .gap(px(10.))
            .rounded_2xl()
            .bg(palette.card_bg)
            .border_1()
            .border_color(palette.status_ok.opacity(0.45))
            .shadow(palette.card_shadow(false))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(px(6.))
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(5.))
                            .child(status_dot(palette.status_ok, true, 7.))
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(palette.status_ok)
                                    .child("当前使用"),
                            )
                            .when_some(cur_qpos, |row, p| {
                                row.child(
                                    div()
                                        .px(px(6.))
                                        .py(px(1.))
                                        .rounded_full()
                                        .bg(palette.indigo_tint)
                                        .text_size(px(10.))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(palette.accent_indigo)
                                        .child(format!("编排 #{p}")),
                                )
                            }),
                    )
                    .child(quota_summary_badge(w_pct, h_pct, palette)),
            )
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap(px(8.))
                    .min_w_0()
                    .child(account_avatar_masked(
                        &cur.email,
                        cur.tier_label(),
                        ws.is_privacy_masked(),
                        30.,
                        palette,
                    ))
                    .child(
                        v_flex()
                            .min_w_0()
                            .flex_1()
                            .gap(px(2.))
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(5.))
                                    .min_w_0()
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(palette.text_primary)
                                            .truncate()
                                            .child(ws.display_email(&cur.email)),
                                    )
                                    .when(!alias_clean.is_empty(), |el| {
                                        el.child(
                                            div()
                                                .flex_shrink_0()
                                                .px(px(5.))
                                                .py(px(1.))
                                                .rounded_sm()
                                                .bg(palette.primary_bg)
                                                .text_size(px(10.))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(palette.primary_fg)
                                                .child(alias_clean),
                                        )
                                    })
                                    .child(tier_badge(cur.tier_label(), palette)),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(palette.text_muted)
                                    .truncate()
                                    .child(if !ws.settings.proxy_egress_enabled {
                                        ws.egress_fallback_label()
                                    } else {
                                        proxy
                                            .map(|p| format!("{} · :{}", p.name, p.effective_port()))
                                            .unwrap_or_else(|| "未绑出口".into())
                                    }),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .px(px(10.))
                    .py(px(6.5))
                    .rounded_xl()
                    .bg(palette.ok_tint)
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .text_size(px(11.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.status_ok)
                            .truncate()
                            .child(trigger_hint),
                    ),
            )
            .into_any_element()
    } else {
        render_empty_slot(
            "relay-slot-cur-empty",
            "未登录当前账号",
            "点击右侧账号立即切换",
        )
    };

    // 渲染候选接力卡（用于槽位 2 与槽位 3）
    let render_next_slot = |cand: &crate::core::autoswitch::AutoSwitchCandidate,
                            step_label: &'static str,
                            highlight: bool| {
        let acc = ws.accounts.iter().find(|a| a.id == cand.account_id);
        let (w_pct, h_pct) = acc
            .map(extract_w_5h_summary)
            .unwrap_or((
                Some((cand.score_weekly * 100.0).round() as i32),
                Some((cand.score_5h * 100.0).round() as i32),
            ));
        let aid = cand.account_id.clone();
        let this_sw = this.clone();
        let sw_armed = ws.is_ide_switch_armed(&cand.account_id);
        let alias_clean = cand.cli_alias.trim().to_string();
        let origin_badge = match cand.queue_position {
            Some(pos) => format!("编排 #{pos}"),
            None => "池内回退".to_string(),
        };

        v_flex()
            .flex_1()
            .min_w_0()
            .p(px(14.))
            .gap(px(10.))
            .rounded_2xl()
            .bg(palette.card_bg)
            .border_1()
            .border_color(if highlight {
                palette.accent_indigo.opacity(0.42)
            } else {
                palette.border
            })
            .shadow(palette.card_shadow(false))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(px(6.))
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(5.))
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(if highlight {
                                        palette.accent_indigo
                                    } else {
                                        palette.text_secondary
                                    })
                                    .child(step_label),
                            )
                            .child(
                                div()
                                    .px(px(6.))
                                    .py(px(1.))
                                    .rounded_full()
                                    .bg(if cand.queue_position.is_some() {
                                        palette.indigo_tint
                                    } else {
                                        palette.subtle_bg
                                    })
                                    .text_size(px(10.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(if cand.queue_position.is_some() {
                                        palette.accent_indigo
                                    } else {
                                        palette.text_muted
                                    })
                                    .child(origin_badge),
                            ),
                    )
                    .child(quota_summary_badge(w_pct, h_pct, palette)),
            )
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap(px(8.))
                    .min_w_0()
                    .child(account_avatar_masked(
                        &cand.email,
                        &cand.tier,
                        ws.is_privacy_masked(),
                        30.,
                        palette,
                    ))
                    .child(
                        v_flex()
                            .min_w_0()
                            .flex_1()
                            .gap(px(2.))
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(5.))
                                    .min_w_0()
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(palette.text_primary)
                                            .truncate()
                                            .child(ws.display_email(&cand.email)),
                                    )
                                    .when(!alias_clean.is_empty(), |el| {
                                        el.child(
                                            div()
                                                .flex_shrink_0()
                                                .px(px(5.))
                                                .py(px(1.))
                                                .rounded_sm()
                                                .bg(palette.primary_bg)
                                                .text_size(px(10.))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(palette.primary_fg)
                                                .child(alias_clean),
                                        )
                                    })
                                    .child(tier_badge(&cand.tier, palette)),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(palette.text_muted)
                                    .truncate()
                                    .child(format!("{} · :{}", cand.proxy_name, cand.proxy_port)),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .id(SharedString::from(format!("dash-rec-sw-{}", cand.account_id)))
                    .w_full()
                    .py(px(6.5))
                    .rounded_xl()
                    .bg(if sw_armed {
                        palette.warn_tint
                    } else if highlight {
                        palette.indigo_tint
                    } else {
                        palette.subtle_bg
                    })
                    .border_1()
                    .border_color(if sw_armed {
                        palette.status_warn
                    } else if highlight {
                        palette.accent_indigo.opacity(0.32)
                    } else {
                        palette.border
                    })
                    .items_center()
                    .justify_center()
                    .gap(px(5.))
                    .cursor_pointer()
                    .hover(|s| {
                        s.bg(if sw_armed {
                            palette.warn_tint
                        } else {
                            palette.card_solid_bg
                        })
                    })
                    .text_size(px(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if sw_armed {
                        palette.status_warn
                    } else if highlight {
                        palette.accent_indigo
                    } else {
                        palette.text_primary
                    })
                    .on_click(move |_, _, cx| {
                        let id = aid.clone();
                        let _ = this_sw.update(cx, |w, cx| {
                            w.request_ide_switch_with_confirm(id, cx);
                        });
                    })
                    .child(if sw_armed {
                        "确认切 IDE?"
                    } else {
                        "切 IDE"
                    }),
            )
            .into_any_element()
    };

    let slot_next_1 = ranked_next
        .first()
        .map(|c| render_next_slot(c, "下一顺位", true))
        .unwrap_or_else(|| {
            render_empty_slot(
                "relay-slot-next1-empty",
                "暂无下一顺位",
                "点击编排常用号或开启自动候补",
            )
        });

    let slot_next_2 = ranked_next
        .get(1)
        .map(|c| render_next_slot(c, "第 3 顺位", false))
        .unwrap_or_else(|| {
            render_empty_slot(
                "relay-slot-next2-empty",
                "可继续编排后备号",
                "点击编排接力顺位",
            )
        });

    let cards = h_flex()
        .w_full()
        .items_center()
        .gap(px(10.))
        .child(slot_current)
        .child(arrow_connector(ranked_next.first().is_some()))
        .child(slot_next_1)
        .child(arrow_connector(ranked_next.get(1).is_some()))
        .child(slot_next_2);

    // 展开的完整切换顺序清单
    let mut full_list = v_flex()
        .w_full()
        .p(px(12.))
        .gap(px(6.))
        .rounded_2xl()
        .bg(palette.card_bg)
        .border_1()
        .border_color(palette.border)
        .shadow(palette.card_shadow(false));

    if let Some(cur) = active_acc {
        let proxy_name = if !ws.settings.proxy_egress_enabled {
            ws.egress_fallback_label()
        } else {
            ws.proxy_for(cur.bound_proxy_id.as_deref())
                .map(|p| p.name.clone())
                .unwrap_or_else(|| "未绑出口".to_string())
        };
        let (w_pct, h_pct) = extract_w_5h_summary(cur);
        full_list = full_list.child(
            h_flex()
                .w_full()
                .px(px(10.))
                .py(px(7.))
                .rounded_xl()
                .bg(palette.ok_tint)
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(8.))
                        .min_w_0()
                        .flex_1()
                        .child(
                            div()
                                .flex_shrink_0()
                                .px(px(7.))
                                .py(px(2.))
                                .rounded_full()
                                .bg(palette.status_ok)
                                .text_size(px(10.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(palette.primary_fg)
                                .child("当前"),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(12.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(ws.display_email(&cur.email)),
                        )
                        .child(tier_badge(cur.tier_label(), palette))
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(11.))
                                .text_color(palette.text_muted)
                                .child(proxy_name.to_string()),
                        ),
                )
                .child(quota_summary_badge(w_pct, h_pct, palette)),
        );
    }

    for (idx, cand) in ranked_next.iter().enumerate() {
        let seq = idx + if active_acc.is_some() { 2 } else { 1 };
        let aid = cand.account_id.clone();
        let this_sw = this.clone();
        let sw_armed = ws.is_ide_switch_armed(&cand.account_id);
        let acc = ws.accounts.iter().find(|a| a.id == cand.account_id);
        let (w_pct, h_pct) = acc
            .map(extract_w_5h_summary)
            .unwrap_or((
                Some((cand.score_weekly * 100.0).round() as i32),
                Some((cand.score_5h * 100.0).round() as i32),
            ));
        let alias_clean = cand.cli_alias.trim().to_string();

        full_list = full_list.child(
            h_flex()
                .id(("dash-full-chain-row", idx))
                .w_full()
                .px(px(10.))
                .py(px(6.5))
                .rounded_xl()
                .bg(palette.muted_surface_bg)
                .border_1()
                .border_color(palette.border)
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(8.))
                        .min_w_0()
                        .flex_1()
                        .child(
                            div()
                                .flex_shrink_0()
                                .w(px(22.))
                                .h(px(22.))
                                .rounded_full()
                                .bg(if cand.queue_position.is_some() {
                                    palette.indigo_tint
                                } else {
                                    palette.subtle_bg
                                })
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(10.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(if cand.queue_position.is_some() {
                                    palette.accent_indigo
                                } else {
                                    palette.text_secondary
                                })
                                .child(seq.to_string()),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .px(px(6.))
                                .py(px(1.5))
                                .rounded_md()
                                .bg(if cand.queue_position.is_some() {
                                    palette.indigo_tint
                                } else {
                                    palette.subtle_bg
                                })
                                .text_size(px(10.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if cand.queue_position.is_some() {
                                    palette.accent_indigo
                                } else {
                                    palette.text_muted
                                })
                                .child(match cand.queue_position {
                                    Some(p) => format!("编排 #{p}"),
                                    None => "池内回退".to_string(),
                                }),
                        )
                        .when(!alias_clean.is_empty(), |el| {
                            el.child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(5.))
                                    .py(px(1.))
                                    .rounded_sm()
                                    .bg(palette.primary_bg)
                                    .text_size(px(10.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.primary_fg)
                                    .child(alias_clean),
                            )
                        })
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(12.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .child(ws.display_email(&cand.email)),
                        )
                        .child(tier_badge(&cand.tier, palette))
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(11.))
                                .text_color(palette.text_muted)
                                .child(format!("{} · :{}", cand.proxy_name, cand.proxy_port)),
                        ),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(8.))
                        .child(quota_summary_badge(w_pct, h_pct, palette))
                        .child(
                            div()
                                .id(SharedString::from(format!(
                                    "dash-full-sw-{}",
                                    cand.account_id
                                )))
                                .px(px(9.))
                                .py(px(4.))
                                .rounded_lg()
                                .bg(if sw_armed {
                                    palette.warn_tint
                                } else {
                                    palette.card_solid_bg
                                })
                                .border_1()
                                .border_color(if sw_armed {
                                    palette.status_warn
                                } else {
                                    palette.border
                                })
                                .cursor_pointer()
                                .text_size(px(11.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if sw_armed {
                                    palette.status_warn
                                } else {
                                    palette.text_primary
                                })
                                .on_click(move |_, _, cx| {
                                    let id = aid.clone();
                                    let _ = this_sw.update(cx, |w, cx| {
                                        w.request_ide_switch_with_confirm(id, cx);
                                    });
                                })
                                .child(if sw_armed { "确认?" } else { "切换" }),
                        ),
                ),
        );
    }

    let strategy_tag = if ordered_count > 0 {
        if ws.settings.auto_switch_fallback_pool {
            format!("已编排 {ordered_count} 个 · 耗尽后回退池内号")
        } else {
            format!("严格仅限编排 {ordered_count} 个")
        }
    } else {
        "智能评分顺位".to_string()
    };

    v_flex()
        .w_full()
        .gap(px(10.))
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap(px(10.))
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .text_size(px(13.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(palette.text_primary)
                                .child("接力顺位"),
                        )
                        .child(
                            div()
                                .px(px(8.))
                                .py(px(2.))
                                .rounded_full()
                                .bg(if ordered_count > 0 {
                                    palette.indigo_tint
                                } else {
                                    palette.subtle_bg
                                })
                                .text_size(px(10.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if ordered_count > 0 {
                                    palette.accent_indigo
                                } else {
                                    palette.text_muted
                                })
                                .child(strategy_tag),
                        ),
                )
                .child(
                    h_flex()
                        .id("dash-open-relay-order")
                        .items_center()
                        .gap(px(5.))
                        .px(px(10.))
                        .py(px(5.))
                        .rounded_lg()
                        .bg(palette.card_solid_bg)
                        .border_1()
                        .border_color(palette.border)
                        .cursor_pointer()
                        .hover(|s| s.border_color(palette.accent_indigo).bg(palette.indigo_tint))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.text_secondary)
                        .on_click(move |_, window, cx| {
                            let _ = this_open_order_hdr
                                .update(cx, |w, cx| w.open_relay_order_modal(window, cx));
                        })
                        .child(lucide_icon(
                            CatalogIcon::ListOrdered,
                            12.5,
                            palette.accent_indigo,
                        ))
                        .child("编排顺位"),
                ),
        )
        .child(cards)
        .when(total_chain_len > 3 || ordered_count > 0, |el| {
            el.child(
                h_flex()
                    .w_full()
                    .justify_center()
                    .child(
                        h_flex()
                            .id("dash-toggle-full-chain")
                            .items_center()
                            .gap(px(5.))
                            .px(px(14.))
                            .py(px(5.5))
                            .rounded_full()
                            .bg(palette.card_solid_bg)
                            .border_1()
                            .border_color(palette.border)
                            .cursor_pointer()
                            .hover(|s| s.bg(palette.subtle_bg).border_color(palette.border_strong))
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.text_secondary)
                            .on_click(move |_, _, cx| {
                                let _ = this_toggle_expand.update(cx, |w, cx| {
                                    w.relay_chain_expanded = !w.relay_chain_expanded;
                                    cx.notify();
                                });
                            })
                            .child(if ws.relay_chain_expanded {
                                format!("收起完整切换顺序（共 {total_chain_len} 个）")
                            } else {
                                format!("展开完整切换顺序（共 {total_chain_len} 个）")
                            })
                            .child(lucide_icon(
                                if ws.relay_chain_expanded {
                                    CatalogIcon::ChevronUp
                                } else {
                                    CatalogIcon::ChevronDown
                                },
                                13.,
                                palette.text_muted,
                            )),
                    ),
            )
        })
        .when(ws.relay_chain_expanded, |el| el.child(full_list))
}

fn step_guide_card(
    id: &'static str,
    step: &'static str,
    title: &'static str,
    desc: &'static str,
    cta: &'static str,
    icon: CatalogIcon,
    palette: &Palette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    v_flex()
        .flex_1()
        .min_w_0()
        .p(px(14.))
        .gap(px(8.))
        .rounded_xl()
        .bg(palette.muted_surface_bg)
        .border_1()
        .border_color(palette.border)
        .justify_between()
        .child(
            v_flex()
                .gap(px(6.))
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .px(px(6.))
                                .py(px(1.5))
                                .rounded_md()
                                .bg(palette.subtle_bg)
                                .text_size(px(10.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(palette.text_secondary)
                                .child(step),
                        )
                        .child(lucide_icon(icon, 14., palette.text_primary))
                        .child(
                            div()
                                .text_size(px(13.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(title),
                        ),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(palette.text_muted)
                        .child(desc),
                ),
        )
        .child(
            h_flex()
                .id(id)
                .mt(px(4.))
                .px(px(10.))
                .py(px(6.))
                .rounded_xl()
                .bg(palette.card_solid_bg)
                .border_1()
                .border_color(palette.border)
                .cursor_pointer()
                .hover(|s| s.bg(palette.subtle_bg))
                .items_center()
                .justify_center()
                .gap(px(5.))
                .text_size(px(12.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.text_primary)
                .on_click(on_click)
                .child(cta),
        )
}
