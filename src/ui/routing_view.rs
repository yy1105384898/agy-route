use gpui_kit::StatefulInteractiveElement as _;
use gpui_kit::component::input::Input;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::bridge::split::{
    IdeSplitPolicy, OutboundDecision, RouteRuleTarget, builtin_google_adjacent_domains,
    builtin_google_core_domains, builtin_local_direct_domains, is_core_protected_domain,
    normalize_custom_domain, parse_domain_list,
};
use crate::core::models::{AppSettings, MIHOMO_HOP_PORT};
use crate::daemon::BackendCmd;
use crate::ui::assets::{CatalogIcon, lucide_icon};
use crate::ui::palette::Palette;
use crate::ui::widgets::status_dot;
use crate::ui::workspace::{EventsViewTab, NavTab, Workspace};

pub fn render(ws: &Workspace, this: &Entity<Workspace>, palette: &Palette) -> impl IntoElement {
    let policy = IdeSplitPolicy::from_settings(&ws.settings);
    let egress_enabled = ws.settings.proxy_egress_enabled;
    let is_split = !policy.is_global();
    let hop_addr = ws.settings.default_local_hop.trim().to_string();
    let has_hop = !hop_addr.is_empty();
    let using_mihomo_hop = ws.settings.is_using_mihomo_hop();
    let builtin_hop_name = ws.settings.builtin_hop_short_name();
    let hop_display = if using_mihomo_hop {
        match ws.mihomo.hop_node_name.as_deref() {
            Some(n) => format!("{builtin_hop_name} :{MIHOMO_HOP_PORT} · {n}"),
            None => format!("{builtin_hop_name} :{MIHOMO_HOP_PORT}"),
        }
    } else {
        hop_addr.clone()
    };
    let hop_offline = has_hop
        && !ws.hop_status.online
        && !(using_mihomo_hop && ws.mihomo.hop_active);
    let fallback_is_direct = ws
        .settings
        .ide_split_fallback
        .eq_ignore_ascii_case("direct");
    let effective_default_hop = (!egress_enabled || is_split) && !fallback_is_direct && has_hop;
    let effective_default_direct = (!egress_enabled || is_split) && (fallback_is_direct || !has_hop);

    let extra_account_list = parse_domain_list(&ws.settings.ide_split_extra_account_domains);
    let hop_list = parse_domain_list(&ws.settings.ide_split_hop_domains);
    let direct_list = parse_domain_list(&ws.settings.ide_split_direct_domains);
    let legacy_bypass_list = parse_domain_list(&ws.settings.ide_split_bypass_domains);

    // ---------- 顶部一体化策略控制 + 域名检测/录入条 ----------
    let mut mode_pills = h_flex()
        .p(px(3.))
        .rounded_lg()
        .bg(palette.subtle_bg)
        .border_1()
        .border_color(palette.border)
        .gap(px(2.))
        .when(!egress_enabled, |el| el.opacity(0.5));
    for (idx, (val, label)) in [("split", "智能分流"), ("global", "全局账号代理")]
        .iter()
        .enumerate()
    {
        let active = (is_split && *val == "split") || (!is_split && *val == "global");
        let this_pick = this.clone();
        let next_val = (*val).to_string();
        mode_pills = mode_pills.child(
            div()
                .id(("routing-mode-pill", idx))
                .test_support()
                .px(px(10.))
                .py(px(4.))
                .rounded_md()
                .bg(if active {
                    palette.card_solid_bg
                } else {
                    Hsla::transparent_black()
                })
                .when(active, |el| el.shadow(palette.button_shadow()))
                .cursor_pointer()
                .text_size(px(11.5))
                .font_weight(if active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(if active {
                    palette.text_primary
                } else {
                    palette.text_muted
                })
                .on_click(move |_, _, cx| {
                    let v = next_val.clone();
                    let _ = this_pick.update(cx, |w, cx| {
                        w.settings.ide_route_mode = v;
                        w.send_cmd(BackendCmd::SaveSettings(w.settings.clone()));
                        cx.notify();
                    });
                })
                .child(*label),
        );
    }

    let mut fallback_pills = h_flex()
        .p(px(3.))
        .rounded_lg()
        .bg(palette.subtle_bg)
        .border_1()
        .border_color(palette.border)
        .gap(px(2.))
        .when(egress_enabled && !is_split, |el| el.opacity(0.55));
    for (idx, (val, label)) in [("auto", "前置代理"), ("direct", "本机直连")]
        .iter()
        .enumerate()
    {
        let active =
            (!fallback_is_direct && *val == "auto") || (fallback_is_direct && *val == "direct");
        let this_pick = this.clone();
        let next_val = (*val).to_string();
        fallback_pills = fallback_pills.child(
            div()
                .id(("routing-fallback-pill", idx))
                .test_support()
                .px(px(10.))
                .py(px(4.))
                .rounded_md()
                .bg(if active {
                    palette.card_solid_bg
                } else {
                    Hsla::transparent_black()
                })
                .when(active, |el| el.shadow(palette.button_shadow()))
                .cursor_pointer()
                .text_size(px(11.5))
                .font_weight(if active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(if active {
                    if *val == "auto" {
                        palette.status_ok
                    } else {
                        palette.accent_amber
                    }
                } else {
                    palette.text_muted
                })
                .on_click(move |_, _, cx| {
                    let v = next_val.clone();
                    let _ = this_pick.update(cx, |w, cx| {
                        w.settings.ide_split_fallback = v;
                        w.send_cmd(BackendCmd::SaveSettings(w.settings.clone()));
                        cx.notify();
                    });
                })
                .child(*label),
        );
    }

    let this_toggle_builtin = this.clone();
    let this_go_logs = this.clone();
    let show_builtin = ws.routing_show_builtin;
    let active_proxy_label = ws
        .ide_router
        .proxy_name
        .clone()
        .unwrap_or_else(|| "未绑定账号".into());

    let top_row = h_flex()
        .w_full()
        .items_center()
        .justify_between()
        .flex_wrap()
        .gap(px(10.))
        .child(
            h_flex()
                .items_center()
                .flex_wrap()
                .gap(px(12.))
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(7.))
                        .child(
                            div()
                                .text_size(px(12.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child("出站模式"),
                        )
                        .child(mode_pills),
                )
                .child(div().w(px(1.)).h(px(18.)).bg(palette.divider))
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(7.))
                        .child(
                            div()
                                .text_size(px(12.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.text_secondary)
                                .child("非规则默认"),
                        )
                        .child(fallback_pills),
                ),
        )
        .child(
            h_flex()
                .items_center()
                .gap(px(7.))
                .child(
                    div()
                        .id("routing-toggle-builtin")
                        .px(px(9.))
                        .py(px(4.5))
                        .rounded_lg()
                        .bg(if show_builtin {
                            palette.indigo_tint
                        } else {
                            palette.subtle_bg
                        })
                        .border_1()
                        .border_color(if show_builtin {
                            palette.accent_indigo.opacity(0.35)
                        } else {
                            palette.border
                        })
                        .cursor_pointer()
                        .text_size(px(11.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if show_builtin {
                            palette.accent_indigo
                        } else {
                            palette.text_secondary
                        })
                        .on_click(move |_, _, cx| {
                            let _ = this_toggle_builtin.update(cx, |w, cx| {
                                w.routing_show_builtin = !w.routing_show_builtin;
                                cx.notify();
                            });
                        })
                        .child(if show_builtin {
                            "隐藏内置规则 ▴"
                        } else {
                            "查看内置规则 ▾"
                        }),
                )
                .child(
                    h_flex()
                        .id("routing-open-proxy-logs")
                        .items_center()
                        .gap(px(5.))
                        .px(px(9.))
                        .py(px(4.5))
                        .rounded_lg()
                        .bg(palette.subtle_bg)
                        .border_1()
                        .border_color(palette.border)
                        .cursor_pointer()
                        .hover(|s| s.bg(palette.card_solid_bg))
                        .on_click(move |_, window, cx| {
                            let _ = this_go_logs.update(cx, |w, cx| {
                                w.events_tab = EventsViewTab::Proxy;
                                w.switch_tab(NavTab::Events, window, cx);
                            });
                        })
                        .child(lucide_icon(CatalogIcon::FileText, 12., palette.text_secondary))
                        .child(
                            div()
                                .text_size(px(11.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.text_secondary)
                                .child("代理日志"),
                        ),
                ),
        );

    let this_add_acc = this.clone();
    let this_add_hop = this.clone();
    let this_add_dir = this.clone();

    let draft_norm = normalize_custom_domain(&ws.rule_domain_draft);
    let draft_locked = !draft_norm.is_empty() && is_core_protected_domain(&draft_norm);
    let live_preview = if !draft_norm.is_empty() {
        let (dec, reason) = policy.decide_with_reason(&draft_norm);
        let (tag, bg, fg, dest_txt) = match dec {
            OutboundDecision::AccountProxy => (
                "账号出口",
                palette.indigo_tint,
                palette.accent_indigo,
                format!("→ {active_proxy_label}"),
            ),
            OutboundDecision::LocalHop(ref h) => (
                "前置代理",
                palette.ok_tint,
                palette.status_ok,
                format!("→ {h}"),
            ),
            OutboundDecision::Direct => (
                "本机直连",
                palette.warn_tint,
                palette.accent_amber,
                "→ 直连目标".to_string(),
            ),
        };
        Some(
            h_flex()
                .w_full()
                .px(px(10.))
                .py(px(6.))
                .rounded_lg()
                .bg(palette.muted_surface_bg)
                .border_1()
                .border_color(palette.border)
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(7.))
                        .min_w_0()
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(palette.text_muted)
                                .child("命中检测"),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .truncate()
                                .child(draft_norm.clone()),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(palette.text_muted)
                                .child(dest_txt),
                        ),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(palette.text_muted)
                                .child(reason.label()),
                        )
                        .child(
                            div()
                                .px(px(7.5))
                                .py(px(1.5))
                                .rounded_full()
                                .bg(bg)
                                .text_size(px(10.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(fg)
                                .child(tag),
                        ),
                ),
        )
    } else {
        None
    };

    let input_row = v_flex()
        .w_full()
        .gap(px(6.))
        .pt(px(10.))
        .border_t_1()
        .border_color(palette.divider)
        .child(
            h_flex()
                .w_full()
                .gap(px(7.))
                .items_center()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Input::new(&ws.rule_domain_input)),
                )
                .child(
                    h_flex()
                        .id("btn-rule-add-account")
                        .test_support()
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(4.))
                        .px(px(10.))
                        .py(px(6.5))
                        .rounded_lg()
                        .bg(palette.indigo_tint)
                        .border_1()
                        .border_color(palette.border_strong)
                        .cursor_pointer()
                        .hover(|s| s.bg(palette.subtle_bg))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.accent_indigo)
                        .on_click(move |_, window, cx| {
                            let _ = this_add_acc.update(cx, |w, cx| {
                                w.add_custom_route_rule(RouteRuleTarget::Account, window, cx);
                            });
                        })
                        .child("+ 账号出口"),
                )
                .child(
                    h_flex()
                        .id("btn-rule-add-hop")
                        .test_support()
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(4.))
                        .px(px(10.))
                        .py(px(6.5))
                        .rounded_lg()
                        .bg(palette.ok_tint)
                        .border_1()
                        .border_color(palette.status_ok.opacity(0.45))
                        .when(draft_locked, |el| el.opacity(0.45))
                        .cursor_pointer()
                        .hover(|s| s.opacity(0.85))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.status_ok)
                        .on_click(move |_, window, cx| {
                            let _ = this_add_hop.update(cx, |w, cx| {
                                w.add_custom_route_rule(RouteRuleTarget::Hop, window, cx);
                            });
                        })
                        .child("+ 前置代理"),
                )
                .child(
                    h_flex()
                        .id("btn-rule-add-direct")
                        .test_support()
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(4.))
                        .px(px(10.))
                        .py(px(6.5))
                        .rounded_lg()
                        .bg(palette.warn_tint)
                        .border_1()
                        .border_color(palette.accent_amber.opacity(0.45))
                        .when(draft_locked, |el| el.opacity(0.45))
                        .cursor_pointer()
                        .hover(|s| s.opacity(0.85))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.accent_amber)
                        .on_click(move |_, window, cx| {
                            let _ = this_add_dir.update(cx, |w, cx| {
                                w.add_custom_route_rule(RouteRuleTarget::Direct, window, cx);
                            });
                        })
                        .child("+ 本机直连"),
                ),
        )
        .when_some(live_preview, |el, p| el.child(p));

    let control_card = v_flex()
        .w_full()
        .flex_shrink_0()
        .p(px(14.))
        .gap(px(10.))
        .rounded_2xl()
        .bg(palette.card_bg)
        .border_1()
        .border_color(palette.border)
        .shadow(palette.card_shadow(false))
        .child(top_row)
        .child(input_row);

    // ---------- 公共芯片渲染辅助 ----------
    let static_chip = |label: String| {
        div()
            .px(px(7.5))
            .py(px(2.5))
            .rounded_md()
            .bg(palette.subtle_bg)
            .border_1()
            .border_color(palette.border)
            .text_size(px(11.))
            .text_color(palette.text_secondary)
            .child(label)
    };

    let custom_chip = |id_prefix: &'static str,
                       idx: usize,
                       dom: String,
                       target: RouteRuleTarget,
                       bg: Hsla,
                       border: Hsla,
                       fg: Hsla| {
        let d_rm = dom.clone();
        let this_rm = this.clone();
        h_flex()
            .id((id_prefix, idx))
            .items_center()
            .gap(px(5.))
            .px(px(8.))
            .py(px(3.))
            .rounded_md()
            .bg(bg)
            .border_1()
            .border_color(border)
            .cursor_pointer()
            .hover(|s| s.opacity(0.8))
            .text_size(px(11.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(fg)
            .on_click(move |_, _, cx| {
                let name = d_rm.clone();
                let _ = this_rm.update(cx, |w, cx| {
                    w.remove_custom_route_rule(target, &name, cx);
                });
            })
            .child(dom)
            .child(lucide_icon(CatalogIcon::X, 10., fg))
    };

    // ---------- 第 1 栏：账号出口（常驻） ----------
    let mut col1_custom = h_flex().w_full().flex_wrap().gap(px(5.));
    for (idx, dom) in extra_account_list.iter().enumerate() {
        col1_custom = col1_custom.child(custom_chip(
            "rule-acc-chip",
            idx,
            dom.clone(),
            RouteRuleTarget::Account,
            palette.indigo_tint,
            palette.border_strong,
            palette.accent_indigo,
        ));
    }

    let mut core_chips = h_flex().w_full().flex_wrap().gap(px(5.));
    for d in builtin_google_core_domains() {
        let label = if *d == "google" || *d == "goog" {
            format!("*.{d}")
        } else {
            (*d).to_string()
        };
        core_chips = core_chips.child(static_chip(label));
    }
    core_chips = core_chips.child(static_chip("公网纯 IP".into()));

    // 如果用户把某个 Google 周边遥测域显式移入前置代理或本机直连，则左栏不再重复展示
    let mut adj_chips = h_flex().w_full().flex_wrap().gap(px(5.));
    let mut adj_visible = 0usize;
    for d in builtin_google_adjacent_domains() {
        let moved = hop_list.iter().any(|x| x == d)
            || direct_list.iter().any(|x| x == d)
            || legacy_bypass_list.iter().any(|x| x == d);
        if moved {
            continue;
        }
        adj_visible += 1;
        adj_chips = adj_chips.child(static_chip((*d).to_string()));
    }

    let col1 = v_flex()
        .flex_1()
        .min_w_0()
        .h_full()
        .rounded_2xl()
        .bg(palette.card_bg)
        .border_1()
        .border_color(if egress_enabled && !is_split {
            palette.border_strong
        } else {
            palette.border
        })
        .shadow(palette.card_shadow(false))
        .when(!egress_enabled, |el| el.opacity(0.58))
        .child(
            // 栏头
            h_flex()
                .w_full()
                .flex_shrink_0()
                .px(px(14.))
                .py(px(11.))
                .border_b_1()
                .border_color(palette.divider)
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    v_flex()
                        .min_w_0()
                        .gap(px(2.))
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(6.))
                                .child(status_dot(
                                    if egress_enabled {
                                        palette.accent_indigo
                                    } else {
                                        palette.status_idle
                                    },
                                    egress_enabled,
                                    7.,
                                ))
                                .child(
                                    div()
                                        .text_size(px(13.))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(palette.text_primary)
                                        .child("账号出口"),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(palette.text_muted)
                                .truncate()
                                .child(if !egress_enabled {
                                    if has_hop {
                                        format!("已关闭 · 流量转 {hop_display}")
                                    } else {
                                        "已关闭 · 回落本机直连".to_string()
                                    }
                                } else {
                                    active_proxy_label.clone()
                                }),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .px(px(7.5))
                        .py(px(2.5))
                        .rounded_full()
                        .bg(if !egress_enabled {
                            palette.warn_tint
                        } else if !is_split {
                            palette.primary_bg
                        } else {
                            palette.indigo_tint
                        })
                        .text_size(px(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if !egress_enabled {
                            palette.accent_amber
                        } else if !is_split {
                            palette.primary_fg
                        } else {
                            palette.accent_indigo
                        })
                        .child(if !egress_enabled {
                            if has_hop {
                                "已关闭 → 走前置"
                            } else {
                                "已关闭 → 直连"
                            }
                        } else if !is_split {
                            "全局接管 (*)"
                        } else {
                            "Fail-Closed"
                        }),
                ),
        )
        .child(
            div()
                .id("routing-col1-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .p(px(12.))
                .child(
                    v_flex()
                        .w_full()
                        .gap(px(12.))
                        .when(egress_enabled && !is_split, |el| {
                            el.child(
                                div()
                                    .w_full()
                                    .px(px(10.))
                                    .py(px(7.))
                                    .rounded_xl()
                                    .bg(palette.indigo_tint)
                                    .border_1()
                                    .border_color(palette.border_strong)
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_primary)
                                    .child("全部外网 (*) → 账号出口"),
                            )
                        })
                        .child(
                            v_flex()
                                .w_full()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(palette.text_primary)
                                        .child(format!(
                                            "自定义规则 ({})",
                                            extra_account_list.len()
                                        )),
                                )
                                .child(if extra_account_list.is_empty() {
                                    div()
                                        .w_full()
                                        .px(px(9.))
                                        .py(px(7.))
                                        .rounded_lg()
                                        .bg(palette.muted_surface_bg)
                                        .border_1()
                                        .border_dashed()
                                        .border_color(palette.border)
                                        .text_size(px(11.))
                                        .text_color(palette.text_faint)
                                        .child("留空 · 可加 claude.ai 等")
                                        .into_any_element()
                                } else {
                                    col1_custom.into_any_element()
                                }),
                        )
                        .when(show_builtin, |el| {
                            el.child(
                                v_flex()
                                    .w_full()
                                    .pt(px(8.))
                                    .border_t_1()
                                    .border_color(palette.divider)
                                    .gap(px(6.))
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(palette.text_secondary)
                                            .child("Google / Antigravity 核心（锁定）"),
                                    )
                                    .child(core_chips),
                            )
                            .when(adj_visible > 0, |el2| {
                                el2.child(
                                    v_flex()
                                        .w_full()
                                        .pt(px(8.))
                                        .border_t_1()
                                        .border_color(palette.divider)
                                        .gap(px(6.))
                                        .child(
                                            div()
                                                .text_size(px(11.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(palette.text_muted)
                                                .child("Google 遥测与周边（默认）"),
                                        )
                                        .child(adj_chips),
                                )
                            })
                        }),
                ),
        );

    // ---------- 第 2 栏：前置代理（常驻） ----------
    let mut col2_custom = h_flex().w_full().flex_wrap().gap(px(5.));
    for (idx, dom) in hop_list.iter().enumerate() {
        col2_custom = col2_custom.child(custom_chip(
            "rule-hop-chip",
            idx,
            dom.clone(),
            RouteRuleTarget::Hop,
            palette.ok_tint,
            palette.status_ok.opacity(0.4),
            palette.status_ok,
        ));
    }
    // 兼容旧配置 bypass_domains（当默认兜底为前置时归入展示并允许点击清除）
    let mut col2_legacy_cnt = 0usize;
    if !fallback_is_direct {
        for (idx, dom) in legacy_bypass_list.iter().enumerate() {
            if hop_list.iter().any(|x| x == dom) || direct_list.iter().any(|x| x == dom) {
                continue;
            }
            col2_legacy_cnt += 1;
            col2_custom = col2_custom.child(custom_chip(
                "rule-hop-legacy-chip",
                idx,
                dom.clone(),
                RouteRuleTarget::Hop,
                palette.ok_tint,
                palette.status_ok.opacity(0.35),
                palette.status_ok,
            ));
        }
    }
    let col2_count = hop_list.len() + col2_legacy_cnt;

    let (col2_badge_txt, col2_badge_bg, col2_badge_fg) = if !egress_enabled {
        if has_hop {
            ("当前主出口（含 Google）", palette.ok_tint, palette.status_ok)
        } else {
            ("未配跳板 · 回落直连", palette.warn_tint, palette.status_warn)
        }
    } else if !is_split {
        ("全局模式暂停", palette.subtle_bg, palette.text_faint)
    } else if !has_hop {
        ("未配跳板 · 回落直连", palette.warn_tint, palette.status_warn)
    } else if effective_default_hop {
        ("未命中默认兜底", palette.ok_tint, palette.status_ok)
    } else {
        ("仅以下规则生效", palette.subtle_bg, palette.text_muted)
    };

    let col2 = v_flex()
        .flex_1()
        .min_w_0()
        .h_full()
        .rounded_2xl()
        .bg(palette.card_bg)
        .border_1()
        .border_color(if (!egress_enabled && has_hop) || effective_default_hop {
            palette.status_ok.opacity(0.55)
        } else {
            palette.border
        })
        .shadow(palette.card_shadow(false))
        .when(egress_enabled && !is_split, |el| el.opacity(0.75))
        .child(
            h_flex()
                .w_full()
                .flex_shrink_0()
                .px(px(14.))
                .py(px(11.))
                .border_b_1()
                .border_color(palette.divider)
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    v_flex()
                        .min_w_0()
                        .gap(px(2.))
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(6.))
                                .child(status_dot(
                                    if has_hop {
                                        palette.status_ok
                                    } else {
                                        palette.status_idle
                                    },
                                    effective_default_hop && ws.hop_status.online,
                                    7.,
                                ))
                                .child(
                                    div()
                                        .text_size(px(13.))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(palette.text_primary)
                                        .child("前置代理"),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(palette.text_muted)
                                .truncate()
                                .child(if has_hop {
                                    hop_display.clone()
                                } else {
                                    "未配置本机跳板".to_string()
                                }),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .px(px(7.5))
                        .py(px(2.5))
                        .rounded_full()
                        .bg(col2_badge_bg)
                        .text_size(px(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(col2_badge_fg)
                        .child(col2_badge_txt),
                ),
        )
        .child(
            div()
                .id("routing-col2-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .p(px(12.))
                .child(
                    v_flex()
                        .w_full()
                        .gap(px(12.))
                        .child(
                            v_flex()
                                .w_full()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(palette.text_primary)
                                        .child(format!("自定义规则 ({col2_count})")),
                                )
                                .child(if col2_count == 0 {
                                    div()
                                        .w_full()
                                        .px(px(9.))
                                        .py(px(7.))
                                        .rounded_lg()
                                        .bg(palette.muted_surface_bg)
                                        .border_1()
                                        .border_dashed()
                                        .border_color(palette.border)
                                        .text_size(px(11.))
                                        .text_color(palette.text_faint)
                                        .child(if !egress_enabled && has_hop {
                                            "代理出口已关闭，Google 生态与未命中流量统一走此前置代理"
                                        } else if effective_default_hop {
                                            "未命中流量默认走前置"
                                        } else {
                                            "留空 · 可加 github.com 等"
                                        })
                                        .into_any_element()
                                } else {
                                    col2_custom.into_any_element()
                                }),
                        ),
                ),
        );

    // ---------- 第 3 栏：本机直连（常驻） ----------
    let mut col3_custom = h_flex().w_full().flex_wrap().gap(px(5.));
    for (idx, dom) in direct_list.iter().enumerate() {
        col3_custom = col3_custom.child(custom_chip(
            "rule-direct-chip",
            idx,
            dom.clone(),
            RouteRuleTarget::Direct,
            palette.warn_tint,
            palette.accent_amber.opacity(0.4),
            palette.accent_amber,
        ));
    }
    let mut col3_legacy_cnt = 0usize;
    if fallback_is_direct {
        for (idx, dom) in legacy_bypass_list.iter().enumerate() {
            if hop_list.iter().any(|x| x == dom) || direct_list.iter().any(|x| x == dom) {
                continue;
            }
            col3_legacy_cnt += 1;
            col3_custom = col3_custom.child(custom_chip(
                "rule-direct-legacy-chip",
                idx,
                dom.clone(),
                RouteRuleTarget::Direct,
                palette.warn_tint,
                palette.accent_amber.opacity(0.35),
                palette.accent_amber,
            ));
        }
    }
    let col3_count = direct_list.len() + col3_legacy_cnt;

    let mut local_chips = h_flex().w_full().flex_wrap().gap(px(5.));
    for d in builtin_local_direct_domains() {
        local_chips = local_chips.child(static_chip((*d).to_string()));
    }

    let (col3_badge_txt, col3_badge_bg, col3_badge_fg) = if egress_enabled && !is_split {
        ("全局模式暂停", palette.subtle_bg, palette.text_faint)
    } else if effective_default_direct {
        ("未命中默认兜底", palette.warn_tint, palette.accent_amber)
    } else {
        ("单独直连例外", palette.subtle_bg, palette.text_muted)
    };

    let col3 = v_flex()
        .flex_1()
        .min_w_0()
        .h_full()
        .rounded_2xl()
        .bg(palette.card_bg)
        .border_1()
        .border_color(if effective_default_direct {
            palette.accent_amber.opacity(0.5)
        } else {
            palette.border
        })
        .shadow(palette.card_shadow(false))
        .when(egress_enabled && !is_split, |el| el.opacity(0.75))
        .child(
            h_flex()
                .w_full()
                .flex_shrink_0()
                .px(px(14.))
                .py(px(11.))
                .border_b_1()
                .border_color(palette.divider)
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    v_flex()
                        .min_w_0()
                        .gap(px(2.))
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(6.))
                                .child(status_dot(
                                    palette.accent_amber,
                                    effective_default_direct,
                                    7.,
                                ))
                                .child(
                                    div()
                                        .text_size(px(13.))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(palette.text_primary)
                                        .child("本机直连"),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(palette.text_muted)
                                .child("直连目标"),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .px(px(7.5))
                        .py(px(2.5))
                        .rounded_full()
                        .bg(col3_badge_bg)
                        .text_size(px(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(col3_badge_fg)
                        .child(col3_badge_txt),
                ),
        )
        .child(
            div()
                .id("routing-col3-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .p(px(12.))
                .child(
                    v_flex()
                        .w_full()
                        .gap(px(12.))
                        .child(
                            v_flex()
                                .w_full()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(palette.text_primary)
                                        .child(format!("自定义规则 ({col3_count})")),
                                )
                                .child(if col3_count == 0 {
                                    div()
                                        .w_full()
                                        .px(px(9.))
                                        .py(px(7.))
                                        .rounded_lg()
                                        .bg(palette.muted_surface_bg)
                                        .border_1()
                                        .border_dashed()
                                        .border_color(palette.border)
                                        .text_size(px(11.))
                                        .text_color(palette.text_faint)
                                        .child(if effective_default_hop {
                                            "留空 · 可加 aliyun.com 等直连域名"
                                        } else {
                                            "未命中流量默认直连"
                                        })
                                        .into_any_element()
                                } else {
                                    col3_custom.into_any_element()
                                }),
                        )
                        .when(show_builtin, |el| {
                            el.child(
                                v_flex()
                                    .w_full()
                                    .pt(px(8.))
                                    .border_t_1()
                                    .border_color(palette.divider)
                                    .gap(px(6.))
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(palette.text_secondary)
                                            .child("本地与局域网（内置）"),
                                    )
                                    .child(local_chips),
                            )
                        }),
                ),
        );

    let columns = h_flex()
        .flex_1()
        .min_h_0()
        .w_full()
        .gap(px(12.))
        .child(col1)
        .child(col2)
        .child(col3);

    let egress_off_banner = if !egress_enabled {
        let this_reopen = this.clone();
        let target_desc = if has_hop {
            format!("前置代理 {hop_addr}")
        } else {
            "本机直连（系统网络 / TUN）".to_string()
        };
        Some(
            h_flex()
                .w_full()
                .flex_shrink_0()
                .px(px(14.))
                .py(px(10.))
                .rounded_2xl()
                .bg(palette.warn_tint)
                .border_1()
                .border_color(palette.status_warn.opacity(0.45))
                .items_center()
                .justify_between()
                .gap(px(12.))
                .child(
                    h_flex()
                        .min_w_0()
                        .flex_1()
                        .items_center()
                        .gap(px(9.))
                        .child(status_dot(palette.accent_amber, true, 7.))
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
                                            "账号代理出口已关闭 · 当前统一走 {target_desc}"
                                        )),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(palette.text_secondary)
                                        .child("已停止全部本地 :109XX 节点代理并保留现存出站分流设置（域名透传至前置代理，Clash 域名分流正常生效；本机直连例外继续生效）"),
                                ),
                        ),
                )
                .child(
                    div()
                        .id("routing-reopen-egress")
                        .flex_shrink_0()
                        .px(px(11.))
                        .py(px(5.5))
                        .rounded_lg()
                        .bg(palette.card_solid_bg)
                        .border_1()
                        .border_color(palette.border_strong)
                        .cursor_pointer()
                        .hover(|s| s.bg(palette.subtle_bg))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary)
                        .on_click(move |_, _, cx| {
                            let _ = this_reopen.update(cx, |w, cx| {
                                w.toggle_proxy_egress(true, cx);
                            });
                        })
                        .child("重新开启代理出口"),
                ),
        )
    } else {
        None
    };

    let hop_offline_banner = if hop_offline {
        let this_fix_direct = this.clone();
        let this_fix_mihomo = this.clone();
        let has_mihomo_hop = ws.settings.has_mihomo_hop();
        Some(
            h_flex()
                .w_full()
                .min_w_0()
                .flex_wrap()
                .px(px(14.))
                .py(px(10.))
                .rounded_2xl()
                .bg(palette.err_tint)
                .border_1()
                .border_color(palette.status_err.opacity(0.45))
                .items_center()
                .justify_between()
                .gap(px(10.))
                .child(
                    h_flex()
                        .flex_1()
                        .min_w(px(240.))
                        .items_center()
                        .gap(px(9.))
                        .child(status_dot(palette.status_err, true, 7.))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(palette.status_err)
                                        .child(format!(
                                            "当前前置代理 {hop_display} 已离线（若已关闭本机 Clash，分流与旧手动节点将断网）"
                                        )),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(palette.text_secondary)
                                        .child(format!(
                                            "点击右侧可一键切为「本机直连」或「{builtin_hop_name}前置」，并自动清理旧手动节点残留跳板，避免反重力反复重连。"
                                        )),
                                ),
                        ),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(7.))
                        .child(
                            div()
                                .id("routing-fix-direct")
                                .px(px(10.))
                                .py(px(5.5))
                                .rounded_lg()
                                .bg(palette.card_solid_bg)
                                .border_1()
                                .border_color(palette.border_strong)
                                .cursor_pointer()
                                .hover(|s| s.bg(palette.subtle_bg))
                                .text_size(px(11.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .on_click(move |_, _, cx| {
                                    let _ = this_fix_direct.update(cx, |w, _| {
                                        w.send_cmd(BackendCmd::SwitchLocalHopMode {
                                            addr: String::new(),
                                            sync_manual_nodes: true,
                                        });
                                    });
                                })
                                .child("一键切本机直连"),
                        )
                        .child(
                            div()
                                .id("routing-fix-mihomo")
                                .px(px(10.))
                                .py(px(5.5))
                                .rounded_lg()
                                .bg(palette.primary_bg)
                                .cursor_pointer()
                                .hover(|s| s.opacity(0.9))
                                .text_size(px(11.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.primary_fg)
                                .on_click(move |_, window, cx| {
                                    let _ = this_fix_mihomo.update(cx, |w, cx| {
                                        if w.settings.has_mihomo_hop() {
                                            w.send_cmd(BackendCmd::SwitchLocalHopMode {
                                                addr: AppSettings::mihomo_hop_addr(),
                                                sync_manual_nodes: true,
                                            });
                                        } else {
                                            w.open_mihomo_hop_picker_modal(
                                                Some("请选择 1 个订阅节点作为内置全局前置，立刻恢复联网：".into()),
                                                None,
                                                window,
                                                cx,
                                            );
                                        }
                                    });
                                })
                                .child(if has_mihomo_hop {
                                    format!("切{builtin_hop_name}")
                                } else {
                                    "去设内置前置".to_string()
                                }),
                        ),
                ),
        )
    } else {
        None
    };

    v_flex()
        .size_full()
        .min_h_0()
        .gap(px(12.))
        .when_some(hop_offline_banner, |el, b| el.child(b))
        .when_some(egress_off_banner, |el, b| el.child(b))
        .child(control_card)
        .child(columns)
}
