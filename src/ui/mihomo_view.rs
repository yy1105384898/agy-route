use gpui_kit::StatefulInteractiveElement as _;
use gpui_kit::component::input::Input;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::core::models::{
    AppSettings, MIHOMO_DIALER_DIRECT_SENTINEL, MIHOMO_HOP_PORT, MihomoNodeSummary,
    MihomoSubscriptionSummary,
};
use crate::daemon::BackendCmd;
use crate::ui::assets::{CatalogIcon, lucide_icon};
use crate::ui::palette::Palette;
use crate::ui::widgets::{format_bytes, status_dot};
use crate::ui::workspace::Workspace;

const MAX_RENDERED_NODES: usize = 300;

/// 「网络 → 订阅内核」受管 Mihomo 订阅、节点与链式前置控制面板。
pub fn render(
    ws: &Workspace,
    this: &Entity<Workspace>,
    palette: &Palette,
) -> impl IntoElement {
    let m = &ws.mihomo;

    let selected_sub: Option<&MihomoSubscriptionSummary> = ws
        .mihomo_selected_sub_id
        .as_deref()
        .and_then(|sid| m.subscriptions.iter().find(|s| s.id == sid))
        .or_else(|| m.subscriptions.first());

    let total_enabled_nodes: usize = m
        .subscriptions
        .iter()
        .map(|s| s.enabled_node_count)
        .sum();

    let kernel_card = render_kernel_status_card(ws, this, palette, total_enabled_nodes);

    let body: AnyElement = if m.subscriptions.is_empty() {
        render_empty_subscriptions(this, palette).into_any_element()
    } else if let Some(sub) = selected_sub {
        v_flex()
            .w_full()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .gap(px(10.))
            .child(render_subscription_tabs(ws, sub, this, palette))
            .child(render_subscription_meta_bar(ws, sub, this, palette))
            .child(render_nodes_panel(ws, sub, this, palette))
            .into_any_element()
    } else {
        render_empty_subscriptions(this, palette).into_any_element()
    };

    let logs_section = if !m.recent_logs.is_empty() {
        let this_toggle_logs = this.clone();
        let expanded = ws.mihomo_logs_expanded;
        let log_count = m.recent_logs.len();
        Some(
            v_flex()
                .w_full()
                .min_w_0()
                .rounded_xl()
                .bg(palette.card_bg)
                .border_1()
                .border_color(palette.border)
                .overflow_hidden()
                .child(
                    h_flex()
                        .id("mihomo-toggle-logs")
                        .w_full()
                        .px(px(12.))
                        .py(px(7.))
                        .items_center()
                        .justify_between()
                        .cursor_pointer()
                        .hover(|s| s.bg(palette.subtle_bg))
                        .on_click(move |_, _, cx| {
                            let _ = this_toggle_logs.update(cx, |w, cx| {
                                w.mihomo_logs_expanded = !w.mihomo_logs_expanded;
                                cx.notify();
                            });
                        })
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(6.))
                                .child(lucide_icon(
                                    CatalogIcon::FileText,
                                    12.5,
                                    palette.text_muted,
                                ))
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette.text_secondary)
                                        .child(format!("内核运行日志（最近 {log_count} 条）")),
                                ),
                        )
                        .child(lucide_icon(
                            if expanded {
                                CatalogIcon::ChevronUp
                            } else {
                                CatalogIcon::ChevronDown
                            },
                            13.,
                            palette.text_muted,
                        )),
                )
                .when(expanded, |el| {
                    let mut list = v_flex()
                        .id("mihomo-logs-scroll")
                        .w_full()
                        .max_h(px(140.))
                        .overflow_y_scroll()
                        .px(px(12.))
                        .py(px(8.))
                        .gap(px(3.))
                        .bg(palette.muted_surface_bg)
                        .border_t_1()
                        .border_color(palette.divider);
                    for line in m.recent_logs.iter().rev().take(30) {
                        list = list.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .text_size(px(10.5))
                                .text_color(palette.text_muted)
                                .truncate()
                                .child(line.clone()),
                        );
                    }
                    el.child(list)
                }),
        )
    } else {
        None
    };

    v_flex()
        .size_full()
        .min_h_0()
        .min_w_0()
        .gap(px(10.))
        .child(kernel_card)
        .child(body)
        .when_some(logs_section, |el, l| el.child(l))
}

fn render_kernel_status_card(
    ws: &Workspace,
    this: &Entity<Workspace>,
    palette: &Palette,
    total_enabled_nodes: usize,
) -> impl IntoElement {
    let m = &ws.mihomo;
    let is_singbox = ws.settings.is_singbox_engine();
    let engine_name = ws.settings.active_kernel_display_name();
    let this_dl = this.clone();
    let this_pick = this.clone();
    let this_start = this.clone();
    let this_stop = this.clone();
    let this_add = this.clone();
    let this_eng_m = this.clone();
    let this_eng_s = this.clone();

    let (dot_color, glow, status_label, status_bg, status_fg) = if m.downloading {
        (
            palette.accent_amber,
            true,
            "正在下载内核…".to_string(),
            palette.warn_tint,
            palette.accent_amber,
        )
    } else if m.running {
        let port_str = m
            .control_port
            .map(|p| format!("控制口 :{p}"))
            .unwrap_or_default();
        let pid_str = m.pid.map(|p| format!("PID {p}")).unwrap_or_default();
        let hop_tag = if m.hop_active {
            format!(" · 内置前置 :{MIHOMO_HOP_PORT}")
        } else {
            String::new()
        };
        let skip_tag = if is_singbox && m.skipped_nodes_count > 0 {
            format!(" · 跳过 {} 冷门节点", m.skipped_nodes_count)
        } else {
            String::new()
        };
        let egress_listeners = m
            .active_listeners
            .saturating_sub(usize::from(m.hop_active));
        (
            palette.status_ok,
            true,
            format!(
                "运行中 · {pid_str} · {port_str}{hop_tag} · {egress_listeners} 个账号出口{skip_tag}"
            ),
            palette.ok_tint,
            palette.status_ok,
        )
    } else if m.kernel_available {
        (
            palette.status_idle,
            false,
            if total_enabled_nodes == 0 {
                "已就绪（按需懒启动，零端口占用）".to_string()
            } else {
                format!("已就绪（已停机，待拉起 {total_enabled_nodes} 个出口）")
            },
            palette.subtle_bg,
            palette.text_secondary,
        )
    } else {
        (
            palette.status_warn,
            false,
            format!("未检测到 {engine_name} 内核"),
            palette.warn_tint,
            palette.accent_amber,
        )
    };

    let subline = if let Some(ref path) = m.kernel_path {
        let ver = m
            .kernel_version
            .as_deref()
            .map(|v| format!("{v} · "))
            .unwrap_or_default();
        format!("{ver}{path}")
    } else {
        format!(
            "完全独立隔离运行（绝不开 TUN / 绝不改系统代理 / 绝不占 7890），点击右侧「下载官方内核」即可获取 {engine_name}"
        )
    };

    let engine_switcher = h_flex()
        .p(px(2.5))
        .rounded_lg()
        .bg(palette.subtle_bg)
        .border_1()
        .border_color(palette.border)
        .gap(px(2.))
        .child(
            h_flex()
                .id("kernel-engine-singbox")
                .items_center()
                .gap(px(4.))
                .px(px(8.5))
                .py(px(3.))
                .rounded_md()
                .cursor_pointer()
                .bg(if is_singbox {
                    palette.primary_bg
                } else {
                    Hsla::transparent_black()
                })
                .text_size(px(11.))
                .font_weight(if is_singbox {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(if is_singbox {
                    palette.primary_fg
                } else {
                    palette.text_secondary
                })
                .on_click(move |_, _, cx| {
                    let _ = this_eng_s.update(cx, |w, _| {
                        if !w.settings.is_singbox_engine() {
                            w.send_cmd(BackendCmd::SetProxyKernelEngine("singbox".into()));
                        }
                    });
                })
                .child("sing-box (内置)"),
        )
        .child(
            h_flex()
                .id("kernel-engine-mihomo")
                .items_center()
                .gap(px(4.))
                .px(px(8.5))
                .py(px(3.))
                .rounded_md()
                .cursor_pointer()
                .bg(if !is_singbox {
                    palette.primary_bg
                } else {
                    Hsla::transparent_black()
                })
                .text_size(px(11.))
                .font_weight(if !is_singbox {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(if !is_singbox {
                    palette.primary_fg
                } else {
                    palette.text_secondary
                })
                .on_click(move |_, _, cx| {
                    let _ = this_eng_m.update(cx, |w, _| {
                        if w.settings.is_singbox_engine() {
                            w.send_cmd(BackendCmd::SetProxyKernelEngine("mihomo".into()));
                        }
                    });
                })
                .child("Mihomo (可选)"),
        );

    v_flex()
        .w_full()
        .min_w_0()
        .p(px(14.))
        .gap(px(10.))
        .rounded_2xl()
        .bg(palette.card_bg)
        .border_1()
        .border_color(palette.border)
        .shadow(palette.card_shadow(false))
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(10.))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w(px(260.))
                        .gap(px(4.))
                        .child(
                            h_flex()
                                .min_w_0()
                                .flex_wrap()
                                .items_center()
                                .gap(px(8.))
                                .child(status_dot(dot_color, glow, 8.))
                                .child(
                                    div()
                                        .text_size(px(14.5))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(palette.text_primary)
                                        .child(format!("内嵌 {engine_name} 内核")),
                                )
                                .child(engine_switcher)
                                .child(
                                    div()
                                        .px(px(8.))
                                        .py(px(2.))
                                        .rounded_full()
                                        .bg(status_bg)
                                        .text_size(px(10.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(status_fg)
                                        .child(status_label),
                                ),
                        )
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .text_size(px(11.))
                                .text_color(palette.text_muted)
                                .truncate()
                                .child(subline),
                        ),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .flex_wrap()
                        .items_center()
                        .gap(px(7.))
                        .child(
                            h_flex()
                                .id("mihomo-btn-download")
                                .flex_shrink_0()
                                .items_center()
                                .gap(px(5.))
                                .px(px(10.))
                                .py(px(6.))
                                .rounded_lg()
                                .border_1()
                                .border_color(if !m.kernel_available {
                                    palette.primary_bg
                                } else {
                                    palette.border
                                })
                                .bg(if !m.kernel_available {
                                    palette.primary_bg
                                } else {
                                    palette.card_solid_bg
                                })
                                .cursor_pointer()
                                .hover(|s| s.opacity(0.9))
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if !m.kernel_available {
                                    palette.primary_fg
                                } else {
                                    palette.text_primary
                                })
                                .on_click(move |_, _, cx| {
                                    let _ = this_dl.update(cx, |w, _| {
                                        if !w.mihomo.downloading {
                                            if w.settings.is_singbox_engine() {
                                                w.send_cmd(BackendCmd::DownloadSingboxKernel);
                                            } else {
                                                w.send_cmd(BackendCmd::DownloadMihomoKernel);
                                            }
                                        }
                                    });
                                })
                                .child(lucide_icon(
                                    CatalogIcon::Download,
                                    12.5,
                                    if !m.kernel_available {
                                        palette.primary_fg
                                    } else {
                                        palette.text_secondary
                                    },
                                ))
                                .child(if m.downloading {
                                    "下载中…"
                                } else if m.kernel_available {
                                    "更新内核"
                                } else {
                                    "下载官方内核"
                                }),
                        )
                        .child(
                            h_flex()
                                .id("mihomo-btn-pick-bin")
                                .flex_shrink_0()
                                .items_center()
                                .gap(px(5.))
                                .px(px(10.))
                                .py(px(6.))
                                .rounded_lg()
                                .border_1()
                                .border_color(palette.border)
                                .bg(palette.card_solid_bg)
                                .cursor_pointer()
                                .hover(|s| s.bg(palette.subtle_bg))
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.text_secondary)
                                .on_click(move |_, _, cx| {
                                    let _ = this_pick.update(cx, |w, _| {
                                        if w.settings.is_singbox_engine() {
                                            w.send_cmd(BackendCmd::PickSingboxExecutable);
                                        } else {
                                            w.send_cmd(BackendCmd::PickExecutablePath {
                                                target: "mihomo".into(),
                                            });
                                        }
                                    });
                                })
                                .child(lucide_icon(
                                    CatalogIcon::FolderInput,
                                    12.5,
                                    palette.text_muted,
                                ))
                                .child("指定路径"),
                        )
                        .when(m.kernel_available && !m.running, |el| {
                            el.child(
                                h_flex()
                                    .id("mihomo-btn-start")
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap(px(5.))
                                    .px(px(10.))
                                    .py(px(6.))
                                    .rounded_lg()
                                    .border_1()
                                    .border_color(palette.border)
                                    .bg(palette.card_solid_bg)
                                    .cursor_pointer()
                                    .hover(|s| s.bg(palette.subtle_bg))
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.status_ok)
                                    .on_click(move |_, _, cx| {
                                        let _ = this_start.update(cx, |w, _| {
                                            w.send_cmd(BackendCmd::SyncMihomoKernel {
                                                force_run: true,
                                            });
                                        });
                                    })
                                    .child(lucide_icon(CatalogIcon::Power, 12.5, palette.status_ok))
                                    .child("启动内核"),
                            )
                        })
                        .when(m.running, |el| {
                            let this_reload = this.clone();
                            el.child(
                                h_flex()
                                    .id("mihomo-btn-reload")
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap(px(5.))
                                    .px(px(10.))
                                    .py(px(6.))
                                    .rounded_lg()
                                    .border_1()
                                    .border_color(palette.border)
                                    .bg(palette.card_solid_bg)
                                    .cursor_pointer()
                                    .hover(|s| s.bg(palette.subtle_bg))
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_secondary)
                                    .on_click(move |_, _, cx| {
                                        let _ = this_reload.update(cx, |w, _| {
                                            w.send_cmd(BackendCmd::SyncMihomoKernel {
                                                force_run: true,
                                            });
                                        });
                                    })
                                    .child(lucide_icon(
                                        CatalogIcon::RefreshCw,
                                        12.,
                                        palette.text_muted,
                                    ))
                                    .child("重载"),
                            )
                            .child(
                                h_flex()
                                    .id("mihomo-btn-stop")
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap(px(5.))
                                    .px(px(10.))
                                    .py(px(6.))
                                    .rounded_lg()
                                    .border_1()
                                    .border_color(palette.status_err.opacity(0.4))
                                    .bg(palette.err_tint)
                                    .cursor_pointer()
                                    .hover(|s| s.opacity(0.9))
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.status_err)
                                    .on_click(move |_, _, cx| {
                                        let _ = this_stop.update(cx, |w, _| {
                                            w.send_cmd(BackendCmd::StopMihomoKernel);
                                        });
                                    })
                                    .child(lucide_icon(
                                        CatalogIcon::Power,
                                        12.5,
                                        palette.status_err,
                                    ))
                                    .child("停止"),
                            )
                        })
                        .child(
                            h_flex()
                                .id("mihomo-btn-add-sub")
                                .flex_shrink_0()
                                .items_center()
                                .gap(px(5.))
                                .px(px(12.))
                                .py(px(6.))
                                .rounded_lg()
                                .bg(palette.primary_bg)
                                .cursor_pointer()
                                .shadow(palette.button_shadow())
                                .hover(|s| s.opacity(0.9))
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.primary_fg)
                                .on_click(move |_, window, cx| {
                                    let _ = this_add.update(cx, |w, cx| {
                                        w.open_mihomo_sub_modal(window, cx);
                                    });
                                })
                                .child(lucide_icon(CatalogIcon::Plus, 13., palette.primary_fg))
                                .child("添加订阅"),
                        ),
                ),
        )
        .child({
            let using_mihomo_hop = ws.settings.is_using_mihomo_hop();
            let hc_enabled = ws.settings.mihomo_hop_health_check_enabled;
            let hc_interval = ws.settings.mihomo_hop_health_check_interval_secs.clamp(10, 300);
            let failover_active = m.hop_failover_active;
            let hop_dead = m.hop_alive == Some(false) && !failover_active;
            let primary_name = m
                .hop_primary_node_name
                .as_deref()
                .unwrap_or(ws.settings.mihomo_hop_node_name.trim());
            let delay_suffix = match m.hop_delay_ms {
                Some(ms) => format!(" · 延迟 {ms}ms"),
                None if m.hop_alive == Some(false) => " · 测活超时".to_string(),
                None => String::new(),
            };
            let this_use_hop = this.clone();
            let this_clear_hop = this.clone();
            let this_hc_toggle = this.clone();
            let this_hc_now = this.clone();
            let this_restore = this.clone();
            h_flex()
                .w_full()
                .min_w_0()
                .flex_wrap()
                .px(px(11.))
                .py(px(7.5))
                .gap(px(8.))
                .rounded_xl()
                .bg(if failover_active {
                    palette.warn_tint
                } else if hop_dead {
                    palette.err_tint
                } else if m.hop_active {
                    palette.ok_tint
                } else {
                    palette.subtle_bg
                })
                .border_1()
                .border_color(if failover_active {
                    palette.accent_amber.opacity(0.45)
                } else if hop_dead {
                    palette.status_err.opacity(0.45)
                } else if m.hop_active {
                    palette.status_ok.opacity(0.4)
                } else {
                    palette.border
                })
                .items_center()
                .justify_between()
                .child(
                    h_flex()
                        .flex_1()
                        .min_w(px(220.))
                        .items_center()
                        .gap(px(7.))
                        .child(status_dot(
                            if failover_active {
                                palette.accent_amber
                            } else if hop_dead {
                                palette.status_err
                            } else if m.hop_active {
                                palette.status_ok
                            } else if m.hop_node_name.is_some() {
                                palette.accent_amber
                            } else {
                                palette.status_idle
                            },
                            m.hop_active,
                            6.5,
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(11.5))
                                .text_color(palette.text_primary)
                                .child(match m.hop_node_name.as_deref() {
                                    Some(hn) if failover_active => format!(
                                        "内置前置 :{MIHOMO_HOP_PORT} [测活已暂切] -> {hn}{delay_suffix}（原主前置「{primary_name}」失活，恢复后自动切回）"
                                    ),
                                    Some(hn) if hop_dead => format!(
                                        "内置前置 :{MIHOMO_HOP_PORT} 测活异常 -> {hn}（{}）",
                                        m.hop_failover_reason
                                            .as_deref()
                                            .unwrap_or("节点测活超时")
                                    ),
                                    Some(hn) if m.hop_active => format!(
                                        "内置前置 :{MIHOMO_HOP_PORT} 运行中 -> {hn}{delay_suffix}（挂了自动切已加账号出口，主节点恢复自动切回）"
                                    ),
                                    Some(hn) if using_mihomo_hop => format!(
                                        "内置前置 :{MIHOMO_HOP_PORT} 待拉起 -> {hn}"
                                    ),
                                    Some(hn) => format!(
                                        "已选内置前置节点：{hn}（当前顶栏前置未切至内置 :{MIHOMO_HOP_PORT}）"
                                    ),
                                    None => "全局前置（替代本机 Clash :7890）：未指定 — 对下方任意稳定中转节点点「设为全局前置」即可彻底独立运行".to_string(),
                                }),
                        ),
                )
                .when(m.hop_node_name.is_some(), |el| {
                    let mut bar = h_flex()
                        .flex_shrink_0()
                        .flex_wrap()
                        .items_center()
                        .gap(px(5.));
                    // 测活开关
                    bar = bar.child(
                        h_flex()
                            .id("mihomo-hop-hc-toggle")
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(4.))
                            .px(px(8.))
                            .py(px(4.))
                            .rounded_lg()
                            .border_1()
                            .border_color(if hc_enabled {
                                palette.status_ok.opacity(0.45)
                            } else {
                                palette.border
                            })
                            .bg(if hc_enabled {
                                palette.ok_tint
                            } else {
                                palette.card_solid_bg
                            })
                            .cursor_pointer()
                            .hover(|s| s.opacity(0.9))
                            .text_size(px(10.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if hc_enabled {
                                palette.status_ok
                            } else {
                                palette.text_muted
                            })
                            .on_click(move |_, _, cx| {
                                let _ = this_hc_toggle.update(cx, |w, _| {
                                    w.send_cmd(BackendCmd::SetMihomoHopHealthCheck {
                                        enabled: !hc_enabled,
                                        interval_secs: None,
                                    });
                                });
                            })
                            .child(status_dot(
                                if hc_enabled {
                                    palette.status_ok
                                } else {
                                    palette.status_idle
                                },
                                false,
                                5.5,
                            ))
                            .child(if hc_enabled { "测活:开" } else { "测活:关" }),
                    );
                    if hc_enabled {
                        for secs in [15u64, 30u64, 60u64] {
                            let active = hc_interval == secs;
                            let this_iv = this.clone();
                            bar = bar.child(
                                div()
                                    .id(SharedString::from(format!("mihomo-hop-hc-iv-{secs}")))
                                    .flex_shrink_0()
                                    .px(px(6.5))
                                    .py(px(4.))
                                    .rounded_lg()
                                    .border_1()
                                    .border_color(if active {
                                        palette.accent_indigo
                                    } else {
                                        palette.border
                                    })
                                    .bg(if active {
                                        palette.primary_bg
                                    } else {
                                        palette.card_solid_bg
                                    })
                                    .cursor_pointer()
                                    .hover(|s| s.opacity(0.9))
                                    .text_size(px(10.))
                                    .font_weight(if active {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(if active {
                                        palette.primary_fg
                                    } else {
                                        palette.text_muted
                                    })
                                    .on_click(move |_, _, cx| {
                                        let _ = this_iv.update(cx, |w, _| {
                                            w.send_cmd(BackendCmd::SetMihomoHopHealthCheck {
                                                enabled: true,
                                                interval_secs: Some(secs),
                                            });
                                        });
                                    })
                                    .child(format!("{secs}s")),
                            );
                        }
                    }
                    if using_mihomo_hop {
                        bar = bar.child(
                            div()
                                .id("mihomo-hop-hc-now")
                                .flex_shrink_0()
                                .px(px(8.))
                                .py(px(4.))
                                .rounded_lg()
                                .border_1()
                                .border_color(palette.border)
                                .bg(palette.card_solid_bg)
                                .cursor_pointer()
                                .hover(|s| s.bg(palette.subtle_bg))
                                .text_size(px(10.5))
                                .text_color(palette.text_primary)
                                .on_click(move |_, _, cx| {
                                    let _ = this_hc_now.update(cx, |w, _| {
                                        w.send_cmd(BackendCmd::TriggerMihomoHopHealthCheckNow);
                                    });
                                })
                                .child("立即测活"),
                        );
                    }
                    if failover_active {
                        bar = bar.child(
                            div()
                                .id("mihomo-hop-restore-primary")
                                .flex_shrink_0()
                                .px(px(8.5))
                                .py(px(4.))
                                .rounded_lg()
                                .bg(palette.primary_bg)
                                .cursor_pointer()
                                .hover(|s| s.opacity(0.9))
                                .text_size(px(10.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.primary_fg)
                                .on_click(move |_, _, cx| {
                                    let _ = this_restore.update(cx, |w, _| {
                                        w.send_cmd(BackendCmd::RestorePrimaryMihomoHop);
                                    });
                                })
                                .child("切回主节点"),
                        );
                    }
                    bar = bar
                        .when(!using_mihomo_hop, |el2| {
                            el2.child(
                                div()
                                    .id("mihomo-activate-hop")
                                    .flex_shrink_0()
                                    .px(px(9.))
                                    .py(px(4.))
                                    .rounded_lg()
                                    .bg(palette.primary_bg)
                                    .cursor_pointer()
                                    .hover(|s| s.opacity(0.9))
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.primary_fg)
                                    .on_click(move |_, _, cx| {
                                        let _ = this_use_hop.update(cx, |w, _| {
                                            w.send_cmd(BackendCmd::SwitchLocalHopMode {
                                                addr: AppSettings::mihomo_hop_addr(),
                                                sync_manual_nodes: true,
                                            });
                                        });
                                    })
                                    .child("切为当前前置"),
                            )
                        })
                        .child(
                            div()
                                .id("mihomo-clear-hop")
                                .flex_shrink_0()
                                .px(px(9.))
                                .py(px(4.))
                                .rounded_lg()
                                .border_1()
                                .border_color(palette.border)
                                .bg(palette.card_solid_bg)
                                .cursor_pointer()
                                .hover(|s| s.bg(palette.subtle_bg))
                                .text_size(px(11.))
                                .text_color(palette.text_secondary)
                                .on_click(move |_, _, cx| {
                                    let _ = this_clear_hop.update(cx, |w, _| {
                                        w.send_cmd(BackendCmd::ClearMihomoHopNode);
                                    });
                                })
                                .child("停用前置"),
                        );
                    el.child(bar)
                })
        })
        .when_some(m.last_error.clone(), |el, err| {
            el.child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .px(px(10.))
                    .py(px(7.))
                    .gap(px(7.))
                    .rounded_xl()
                    .bg(palette.err_tint)
                    .border_1()
                    .border_color(palette.status_err.opacity(0.35))
                    .items_center()
                    .child(div().flex_shrink_0().child(lucide_icon(
                        CatalogIcon::CircleAlert,
                        13.5,
                        palette.status_err,
                    )))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(11.))
                            .text_color(palette.status_err)
                            .child(err),
                    ),
            )
        })
}

fn render_empty_subscriptions(
    this: &Entity<Workspace>,
    palette: &Palette,
) -> impl IntoElement {
    let this_add = this.clone();
    v_flex()
        .w_full()
        .flex_1()
        .min_h(px(260.))
        .p(px(28.))
        .gap(px(10.))
        .rounded_2xl()
        .bg(palette.card_bg)
        .border_1()
        .border_color(palette.border)
        .items_center()
        .justify_center()
        .child(
            div()
                .flex()
                .size(px(46.))
                .rounded_2xl()
                .bg(palette.subtle_bg)
                .border_1()
                .border_color(palette.border)
                .items_center()
                .justify_center()
                .child(lucide_icon(
                    CatalogIcon::Waypoints,
                    22.,
                    palette.accent_indigo,
                )),
        )
        .child(
            div()
                .text_size(px(15.))
                .font_weight(FontWeight::BOLD)
                .text_color(palette.text_primary)
                .child("尚未添加订阅或节点配置"),
        )
        .child(
            div()
                .max_w(px(560.))
                .text_size(px(12.))
                .text_color(palette.text_muted)
                .child("支持 Clash / Mihomo YAML 订阅链接、Base64 订阅及多行分享链接（VLESS / VMess / Trojan / SS / Hysteria2 / TUIC / SOCKS5 / HTTP），原生支持 dialer-proxy 链式落地。"),
        )
        .child(
            div()
                .max_w(px(560.))
                .text_size(px(11.5))
                .text_color(palette.text_faint)
                .child("添加订阅后，仅需对想要绑定给账号的节点点「启用出口」，即可在账号管理中直接选定并走全套 :18921 分流与送中探针，与本机 Clash Verge 100% 物理隔离。"),
        )
        .child(
            h_flex()
                .id("mihomo-empty-add-sub")
                .mt(px(6.))
                .items_center()
                .gap(px(6.))
                .px(px(16.))
                .py(px(9.))
                .rounded_xl()
                .bg(palette.primary_bg)
                .cursor_pointer()
                .shadow(palette.button_shadow())
                .hover(|s| s.opacity(0.92))
                .text_size(px(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette.primary_fg)
                .on_click(move |_, window, cx| {
                    let _ = this_add.update(cx, |w, cx| {
                        w.open_mihomo_sub_modal(window, cx);
                    });
                })
                .child(lucide_icon(CatalogIcon::Plus, 14., palette.primary_fg))
                .child("添加订阅 / 导入节点"),
        )
}

fn render_subscription_tabs(
    ws: &Workspace,
    selected: &MihomoSubscriptionSummary,
    this: &Entity<Workspace>,
    palette: &Palette,
) -> impl IntoElement {
    let mut row = h_flex().w_full().min_w_0().flex_wrap().items_center().gap(px(7.));
    for sub in &ws.mihomo.subscriptions {
        let active = sub.id == selected.id;
        let sid = sub.id.clone();
        let this_sel = this.clone();
        row = row.child(
            h_flex()
                .id(SharedString::from(format!("mihomo-sub-tab-{}", sub.id)))
                .flex_shrink_0()
                .items_center()
                .gap(px(6.))
                .px(px(11.))
                .py(px(6.))
                .rounded_xl()
                .cursor_pointer()
                .bg(if active {
                    palette.card_solid_bg
                } else {
                    palette.subtle_bg
                })
                .border_1()
                .border_color(if active {
                    palette.border_strong
                } else {
                    palette.border
                })
                .hover(|s| s.bg(palette.card_solid_bg))
                .on_click(move |_, _, cx| {
                    let sid_c = sid.clone();
                    let _ = this_sel.update(cx, |w, cx| {
                        w.mihomo_selected_sub_id = Some(sid_c);
                        cx.notify();
                    });
                })
                .child(
                    div()
                        .max_w(px(200.))
                        .truncate()
                        .text_size(px(12.))
                        .font_weight(if active {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(if active {
                            palette.text_primary
                        } else {
                            palette.text_secondary
                        })
                        .child(sub.name.clone()),
                )
                .child(
                    div()
                        .px(px(6.))
                        .py(px(1.))
                        .rounded_full()
                        .bg(if sub.enabled_node_count > 0 {
                            palette.ok_tint
                        } else {
                            palette.muted_surface_bg
                        })
                        .text_size(px(10.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if sub.enabled_node_count > 0 {
                            palette.status_ok
                        } else {
                            palette.text_muted
                        })
                        .child(format!("{}/{}", sub.enabled_node_count, sub.node_count)),
                ),
        );
    }
    row
}

fn render_subscription_meta_bar(
    ws: &Workspace,
    sub: &MihomoSubscriptionSummary,
    this: &Entity<Workspace>,
    palette: &Palette,
) -> impl IntoElement {
    let sid_edit = sub.id.clone();
    let sub_name_edit = sub.name.clone();
    let sub_masked_edit = sub.masked_url.clone();
    let sid_refresh = sub.id.clone();
    let sid_test = sub.id.clone();
    let sid_del = sub.id.clone();
    let sub_name_del = sub.name.clone();
    let del_key = format!("del-mihomo-sub:{}", sub.id);
    let del_armed = ws.is_confirm_armed(&del_key);

    let this_edit = this.clone();
    let this_refresh = this.clone();
    let this_test = this.clone();
    let this_del = this.clone();

    let mut meta_parts: Vec<String> = vec![sub.masked_url.clone()];
    if let Some(total) = sub.total_bytes {
        let used = sub.upload_bytes.unwrap_or(0) + sub.download_bytes.unwrap_or(0);
        meta_parts.push(format!(
            "流量 {} / {}",
            format_bytes(used),
            format_bytes(total)
        ));
    }
    if let Some(exp) = sub.expire_unix {
        if let Some(dt) = chrono::DateTime::from_timestamp(exp, 0) {
            let local = dt.with_timezone(&chrono::Local);
            meta_parts.push(format!("到期 {}", local.format("%Y-%m-%d")));
        }
    }
    if sub.updated_at > 0 {
        if let Some(dt) = chrono::DateTime::from_timestamp(sub.updated_at, 0) {
            let local = dt.with_timezone(&chrono::Local);
            meta_parts.push(format!("更新 {}", local.format("%m-%d %H:%M")));
        }
    }

    v_flex()
        .w_full()
        .min_w_0()
        .px(px(13.))
        .py(px(10.))
        .gap(px(6.))
        .rounded_xl()
        .bg(palette.card_bg)
        .border_1()
        .border_color(palette.border)
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(10.))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w(px(220.))
                        .gap(px(2.))
                        .child(
                            h_flex()
                                .min_w_0()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .text_size(px(13.))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(palette.text_primary)
                                        .truncate()
                                        .child(sub.name.clone()),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .px(px(7.))
                                        .py(px(1.5))
                                        .rounded_full()
                                        .bg(palette.subtle_bg)
                                        .text_size(px(10.))
                                        .text_color(palette.text_muted)
                                        .child(format!(
                                            "{} 个节点 · 已启用 {} 个出口",
                                            sub.node_count, sub.enabled_node_count
                                        )),
                                ),
                        )
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .text_size(px(11.))
                                .text_color(palette.text_muted)
                                .truncate()
                                .child(meta_parts.join("  ·  ")),
                        ),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            h_flex()
                                .id("mihomo-sub-edit")
                                .flex_shrink_0()
                                .items_center()
                                .gap(px(5.))
                                .px(px(10.))
                                .py(px(5.5))
                                .rounded_lg()
                                .border_1()
                                .border_color(palette.border)
                                .bg(palette.card_solid_bg)
                                .cursor_pointer()
                                .hover(|s| s.bg(palette.subtle_bg))
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .on_click(move |_, window, cx| {
                                    let id_c = sid_edit.clone();
                                    let nm_c = sub_name_edit.clone();
                                    let url_c = sub_masked_edit.clone();
                                    let _ = this_edit.update(cx, |w, cx| {
                                        w.open_edit_mihomo_sub_modal(id_c, nm_c, url_c, window, cx);
                                    });
                                })
                                .child(lucide_icon(
                                    CatalogIcon::Pencil,
                                    12.,
                                    palette.text_secondary,
                                ))
                                .child("编辑"),
                        )
                        .when(sub.has_url, |el| {
                            el.child(
                                h_flex()
                                    .id("mihomo-sub-refresh")
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap(px(5.))
                                    .px(px(10.))
                                    .py(px(5.5))
                                    .rounded_lg()
                                    .border_1()
                                    .border_color(palette.border)
                                    .bg(palette.card_solid_bg)
                                    .cursor_pointer()
                                    .hover(|s| s.bg(palette.subtle_bg))
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_primary)
                                    .on_click(move |_, _, cx| {
                                        let id_c = sid_refresh.clone();
                                        let _ = this_refresh.update(cx, |w, _| {
                                            w.send_cmd(BackendCmd::RefreshMihomoSubscription(id_c));
                                        });
                                    })
                                    .child(lucide_icon(
                                        CatalogIcon::RefreshCw,
                                        12.,
                                        palette.text_secondary,
                                    ))
                                    .child("更新订阅"),
                            )
                        })
                        .child({
                            let enabled_targets: Vec<(String, String)> = sub
                                .nodes
                                .iter()
                                .filter(|n| n.enabled_proxy_id.is_some() || n.is_hop_node || n.is_primary_hop_node)
                                .map(|n| (sub.id.clone(), n.name.clone()))
                                .collect();
                            let fast_mode = ws.mihomo_only_enabled && !enabled_targets.is_empty();
                            h_flex()
                                .id("mihomo-sub-delay")
                                .flex_shrink_0()
                                .items_center()
                                .gap(px(5.))
                                .px(px(10.))
                                .py(px(5.5))
                                .rounded_lg()
                                .border_1()
                                .border_color(palette.border)
                                .bg(palette.card_solid_bg)
                                .cursor_pointer()
                                .hover(|s| s.bg(palette.subtle_bg))
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .on_click(move |_, _, cx| {
                                    let id_c = sid_test.clone();
                                    let tgts = enabled_targets.clone();
                                    let _ = this_test.update(cx, |w, _| {
                                        if w.mihomo_only_enabled && !tgts.is_empty() {
                                            w.send_cmd(BackendCmd::TestMihomoNodesDelays(tgts));
                                        } else {
                                            w.send_cmd(BackendCmd::TestMihomoSubscriptionDelays(id_c));
                                        }
                                    });
                                })
                                .child(lucide_icon(CatalogIcon::Zap, 12., palette.accent_amber))
                                .child(if fast_mode { "测已启用出口" } else { "批量测速" })
                        })
                        .child(
                            h_flex()
                                .id("mihomo-sub-delete")
                                .flex_shrink_0()
                                .items_center()
                                .gap(px(5.))
                                .px(px(10.))
                                .py(px(5.5))
                                .rounded_lg()
                                .border_1()
                                .border_color(if del_armed {
                                    palette.status_err
                                } else {
                                    palette.border
                                })
                                .bg(if del_armed {
                                    palette.err_tint
                                } else {
                                    palette.card_solid_bg
                                })
                                .cursor_pointer()
                                .hover(|s| s.bg(palette.err_tint))
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.status_err)
                                .on_click(move |_, _, cx| {
                                    let id_c = sid_del.clone();
                                    let key_c = del_key.clone();
                                    let name_c = sub_name_del.clone();
                                    let _ = this_del.update(cx, |w, cx| {
                                        if w.arm_or_confirm(
                                            &key_c,
                                            &format!(
                                                "再次点击确认删除订阅「{name_c}」并移出其派生的账号出口"
                                            ),
                                            cx,
                                        ) {
                                            w.send_cmd(BackendCmd::DeleteMihomoSubscription(id_c));
                                        }
                                    });
                                })
                                .child(lucide_icon(CatalogIcon::X, 12., palette.status_err))
                                .child(if del_armed { "确认删除" } else { "删除" }),
                        ),
                ),
        )
        .when_some(sub.last_error.clone(), |el, err| {
            el.child(
                div()
                    .w_full()
                    .min_w_0()
                    .text_size(px(11.))
                    .text_color(palette.status_err)
                    .child(format!("上次更新失败: {err}")),
            )
        })
}

fn render_nodes_panel(
    ws: &Workspace,
    sub: &MihomoSubscriptionSummary,
    this: &Entity<Workspace>,
    palette: &Palette,
) -> impl IntoElement {
    let q = ws.mihomo_search_query.trim();
    let only_enabled = ws.mihomo_only_enabled;
    let sort_by_delay = ws.mihomo_sort_by_delay;
    let this_toggle_enabled = this.clone();
    let this_toggle_sort = this.clone();

    let mut filtered: Vec<&MihomoNodeSummary> = sub
        .nodes
        .iter()
        .filter(|n| {
            if only_enabled && n.enabled_proxy_id.is_none() {
                return false;
            }
            if q.is_empty() {
                return true;
            }
            n.name.to_ascii_lowercase().contains(q)
                || n.protocol.to_ascii_lowercase().contains(q)
                || n.server_masked.to_ascii_lowercase().contains(q)
                || n.effective_dialer
                    .as_deref()
                    .map(|d| d.to_ascii_lowercase().contains(q))
                    .unwrap_or(false)
        })
        .collect();

    if sort_by_delay {
        filtered.sort_by(|a, b| {
            a.delay_ms
                .unwrap_or(u64::MAX)
                .cmp(&b.delay_ms.unwrap_or(u64::MAX))
                .then_with(|| b.is_hop_node.cmp(&a.is_hop_node))
                .then_with(|| b.is_primary_hop_node.cmp(&a.is_primary_hop_node))
                .then_with(|| a.name.cmp(&b.name))
        });
    }

    let total_matched = filtered.len();
    let truncated = total_matched > MAX_RENDERED_NODES;

    let toolbar = h_flex()
        .w_full()
        .min_w_0()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .child(
            h_flex()
                .flex_1()
                .min_w(px(220.))
                .items_center()
                .gap(px(8.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .max_w(px(360.))
                        .child(Input::new(&ws.mihomo_search_input)),
                )
                .child(
                    h_flex()
                        .id("mihomo-filter-enabled")
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(5.))
                        .px(px(10.))
                        .py(px(5.5))
                        .rounded_lg()
                        .cursor_pointer()
                        .bg(if only_enabled {
                            palette.ok_tint
                        } else {
                            palette.card_solid_bg
                        })
                        .border_1()
                        .border_color(if only_enabled {
                            palette.status_ok.opacity(0.45)
                        } else {
                            palette.border
                        })
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if only_enabled {
                            palette.status_ok
                        } else {
                            palette.text_secondary
                        })
                        .on_click(move |_, _, cx| {
                            let _ = this_toggle_enabled.update(cx, |w, cx| {
                                w.mihomo_only_enabled = !w.mihomo_only_enabled;
                                cx.notify();
                            });
                        })
                        .child(status_dot(
                            if only_enabled {
                                palette.status_ok
                            } else {
                                palette.status_idle
                            },
                            only_enabled,
                            6.,
                        ))
                        .child("仅看已启用出口"),
                )
                .child(
                    h_flex()
                        .id("mihomo-sort-delay")
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(5.))
                        .px(px(10.))
                        .py(px(5.5))
                        .rounded_lg()
                        .cursor_pointer()
                        .bg(if sort_by_delay {
                            palette.blue_tint
                        } else {
                            palette.card_solid_bg
                        })
                        .border_1()
                        .border_color(if sort_by_delay {
                            palette.accent_blue.opacity(0.45)
                        } else {
                            palette.border
                        })
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if sort_by_delay {
                            palette.text_primary
                        } else {
                            palette.text_secondary
                        })
                        .on_click(move |_, _, cx| {
                            let _ = this_toggle_sort.update(cx, |w, cx| {
                                w.mihomo_sort_by_delay = !w.mihomo_sort_by_delay;
                                cx.notify();
                            });
                        })
                        .child(lucide_icon(
                            CatalogIcon::Zap,
                            11.5,
                            if sort_by_delay {
                                palette.accent_amber
                            } else {
                                palette.text_muted
                            },
                        ))
                        .child(if sort_by_delay {
                            "按延迟低→高"
                        } else {
                            "按订阅原序"
                        }),
                ),
        )
        .child(
            div()
                .flex_shrink_0()
                .text_size(px(11.))
                .text_color(palette.text_muted)
                .child(format!("显示 {total_matched} / {} 个节点", sub.node_count)),
        );

    let mut list = v_flex()
        .id("mihomo-nodes-scroll")
        .w_full()
        .flex_1()
        .min_h_0()
        .min_w_0()
        .overflow_y_scroll()
        .gap(px(6.))
        .pr(px(4.));

    if filtered.is_empty() {
        list = list.child(
            v_flex()
                .w_full()
                .py(px(36.))
                .items_center()
                .justify_center()
                .gap(px(4.))
                .rounded_xl()
                .bg(palette.card_bg)
                .border_1()
                .border_color(palette.border)
                .child(
                    div()
                        .text_size(px(13.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.text_secondary)
                        .child("没有匹配的订阅节点"),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(palette.text_faint)
                        .child("尝试清空关键词或关闭「仅看已启用出口」过滤"),
                ),
        );
    } else {
        for (idx, node) in filtered.iter().take(MAX_RENDERED_NODES).enumerate() {
            list = list.child(render_node_row(ws, &sub.id, idx, node, this, palette));
        }
        if truncated {
            list = list.child(
                div()
                    .w_full()
                    .py(px(8.))
                    .px(px(12.))
                    .rounded_lg()
                    .bg(palette.subtle_bg)
                    .text_size(px(11.))
                    .text_color(palette.text_muted)
                    .child(format!(
                        "仅展示前 {MAX_RENDERED_NODES} 个节点（其余 {} 个请通过上方搜索框按地区/关键词过滤）",
                        total_matched - MAX_RENDERED_NODES
                    )),
            );
        }
    }

    v_flex()
        .w_full()
        .flex_1()
        .min_h_0()
        .min_w_0()
        .gap(px(8.))
        .child(toolbar)
        .child(list)
}

fn render_node_row(
    ws: &Workspace,
    sub_id: &str,
    idx: usize,
    node: &MihomoNodeSummary,
    this: &Entity<Workspace>,
    palette: &Palette,
) -> impl IntoElement {
    let is_enabled = node.enabled_proxy_id.is_some();
    let probing = node
        .enabled_proxy_id
        .as_deref()
        .map(|pid| ws.probing_proxies.contains(pid))
        .unwrap_or(false);

    let sub_id_toggle = sub_id.to_string();
    let node_name_toggle = node.name.clone();
    let this_toggle = this.clone();

    let sub_id_dialer = sub_id.to_string();
    let node_name_dialer = node.name.clone();
    let this_dialer = this.clone();

    let is_hop = node.is_hop_node;
    let is_primary_hop = node.is_primary_hop_node;
    let failover_active = ws.mihomo.hop_failover_active;
    let sub_id_hop = sub_id.to_string();
    let node_name_hop = node.name.clone();
    let this_hop = this.clone();
    let sub_id_delay = sub_id.to_string();
    let node_name_delay = node.name.clone();
    let this_delay_one = this.clone();

    let probe_pid = node.enabled_proxy_id.clone();
    let this_probe = this.clone();

    let proto_label = short_proto_label(&node.protocol);

    let (delay_text, delay_color) = match node.delay_ms {
        Some(ms) if ms < 180 => (format!("{ms}ms"), palette.status_ok),
        Some(ms) if ms < 450 => (format!("{ms}ms"), palette.accent_amber),
        Some(ms) => (format!("{ms}ms"), palette.status_err),
        None => ("--".to_string(), palette.text_faint),
    };

    let dialer_badge = match (
        node.override_dialer.as_deref(),
        node.effective_dialer.as_deref(),
    ) {
        (Some(v), _) if v == MIHOMO_DIALER_DIRECT_SENTINEL => {
            Some(("强制直连".to_string(), true))
        }
        (Some(_), Some(eff)) => Some((format!("链式前置: {eff}"), true)),
        (None, Some(eff)) => Some((format!("订阅链式: {eff}"), false)),
        _ => None,
    };

    h_flex()
        .id(SharedString::from(format!("mihomo-node-{idx}")))
        .w_full()
        .min_w_0()
        .px(px(12.))
        .py(px(9.))
        .gap(px(10.))
        .rounded_xl()
        .bg(if is_enabled || is_hop {
            palette.card_solid_bg
        } else {
            palette.card_bg
        })
        .border_1()
        .border_color(if is_enabled || is_hop {
            palette.status_ok.opacity(0.45)
        } else {
            palette.border
        })
        .items_center()
        .justify_between()
        // 左侧：状态灯 + 名称 + 协议 + 服务器 + 链式标签
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(3.))
                .child(
                    h_flex()
                        .min_w_0()
                        .items_center()
                        .gap(px(7.))
                        .child(status_dot(
                            if is_enabled || is_hop {
                                palette.status_ok
                            } else {
                                palette.status_idle
                            },
                            is_enabled || is_hop,
                            6.5,
                        ))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(node.name.clone()),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .px(px(5.5))
                                .py(px(1.))
                                .rounded_md()
                                .bg(palette.subtle_bg)
                                .border_1()
                                .border_color(palette.border)
                                .text_size(px(9.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text_secondary)
                                .child(proto_label),
                        )
                        .when(is_hop, |el| {
                            el.child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(6.))
                                    .py(px(1.))
                                    .rounded_md()
                                    .bg(if failover_active {
                                        palette.warn_tint
                                    } else {
                                        palette.blue_tint
                                    })
                                    .border_1()
                                    .border_color(if failover_active {
                                        palette.accent_amber.opacity(0.45)
                                    } else {
                                        palette.accent_blue.opacity(0.4)
                                    })
                                    .text_size(px(10.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(if failover_active {
                                        palette.accent_amber
                                    } else {
                                        palette.text_primary
                                    })
                                    .child(if failover_active {
                                        format!("暂代前置 :{MIHOMO_HOP_PORT}")
                                    } else {
                                        format!("内置前置 :{MIHOMO_HOP_PORT}")
                                    }),
                            )
                        })
                        .when(is_primary_hop && failover_active, |el| {
                            el.child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(6.))
                                    .py(px(1.))
                                    .rounded_md()
                                    .bg(palette.err_tint)
                                    .border_1()
                                    .border_color(palette.status_err.opacity(0.45))
                                    .text_size(px(10.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.status_err)
                                    .child("主前置·失活"),
                            )
                        })
                        .when_some(node.local_bridge_port, |el, lp| {
                            el.child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(6.))
                                    .py(px(1.))
                                    .rounded_md()
                                    .bg(palette.ok_tint)
                                    .text_size(px(10.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.status_ok)
                                    .child(format!("出口 :{lp}")),
                            )
                        }),
                )
                .child(
                    h_flex()
                        .min_w_0()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(10.5))
                                .text_color(palette.text_faint)
                                .child(node.server_masked.clone()),
                        )
                        .when_some(dialer_badge, |el, (label, is_override)| {
                            el.child(
                                div()
                                    .flex_shrink_0()
                                    .max_w(px(260.))
                                    .truncate()
                                    .px(px(6.))
                                    .py(px(1.))
                                    .rounded_md()
                                    .bg(if is_override {
                                        palette.blue_tint
                                    } else {
                                        palette.subtle_bg
                                    })
                                    .border_1()
                                    .border_color(if is_override {
                                        palette.accent_blue.opacity(0.4)
                                    } else {
                                        palette.border
                                    })
                                    .text_size(px(10.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if is_override {
                                        palette.text_primary
                                    } else {
                                        palette.text_muted
                                    })
                                    .child(label),
                            )
                        }),
                ),
        )
        // 右侧：延迟 + 设前置 + 探针 + 启用/移出出口
        .child(
            h_flex()
                .flex_shrink_0()
                .items_center()
                .gap(px(6.))
                .child(
                    div()
                        .id(SharedString::from(format!("mihomo-node-delay-{idx}")))
                        .min_w(px(54.))
                        .px(px(5.))
                        .py(px(3.))
                        .rounded_md()
                        .cursor_pointer()
                        .hover(|s| s.bg(palette.subtle_bg))
                        .text_right()
                        .text_size(px(11.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(delay_color)
                        .on_click(move |_, _, cx| {
                            let sid = sub_id_delay.clone();
                            let nm = node_name_delay.clone();
                            let _ = this_delay_one.update(cx, |w, _| {
                                w.send_cmd(BackendCmd::TestMihomoNodesDelays(vec![(sid, nm)]));
                            });
                        })
                        .child(delay_text),
                )
                .child(
                    h_flex()
                        .id(SharedString::from(format!("mihomo-node-dialer-{idx}")))
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(4.))
                        .px(px(8.))
                        .py(px(4.5))
                        .rounded_lg()
                        .border_1()
                        .border_color(palette.border)
                        .bg(palette.card_solid_bg)
                        .cursor_pointer()
                        .hover(|s| s.bg(palette.subtle_bg))
                        .text_size(px(11.))
                        .text_color(palette.text_secondary)
                        .on_click(move |_, window, cx| {
                            let sid = sub_id_dialer.clone();
                            let nm = node_name_dialer.clone();
                            let _ = this_dialer.update(cx, |w, cx| {
                                w.open_mihomo_dialer_modal(sid, nm, window, cx);
                            });
                        })
                        .child(lucide_icon(
                            CatalogIcon::SlidersHorizontal,
                            11.,
                            palette.text_muted,
                        ))
                        .child("链式跳板"),
                )
                .child(
                    h_flex()
                        .id(SharedString::from(format!("mihomo-node-hop-{idx}")))
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(4.))
                        .px(px(8.))
                        .py(px(4.5))
                        .rounded_lg()
                        .border_1()
                        .border_color(if is_primary_hop {
                            palette.status_ok.opacity(0.5)
                        } else {
                            palette.border
                        })
                        .bg(if is_primary_hop {
                            palette.ok_tint
                        } else {
                            palette.card_solid_bg
                        })
                        .cursor_pointer()
                        .hover(|s| s.opacity(0.9))
                        .text_size(px(11.))
                        .font_weight(if is_primary_hop {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if is_primary_hop {
                            palette.status_ok
                        } else {
                            palette.text_secondary
                        })
                        .on_click(move |_, _, cx| {
                            let sid = sub_id_hop.clone();
                            let nm = node_name_hop.clone();
                            let _ = this_hop.update(cx, |w, _| {
                                if is_primary_hop {
                                    w.send_cmd(BackendCmd::ClearMihomoHopNode);
                                } else {
                                    w.send_cmd(BackendCmd::SetMihomoHopNode {
                                        sub_id: sid,
                                        node_name: nm,
                                    });
                                }
                            });
                        })
                        .child(if is_primary_hop {
                            "全局前置"
                        } else {
                            "设为全局前置"
                        }),
                )
                .when_some(probe_pid, |el, pid| {
                    el.child(
                        h_flex()
                            .id(SharedString::from(format!("mihomo-node-probe-{idx}")))
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(4.))
                            .px(px(8.))
                            .py(px(4.5))
                            .rounded_lg()
                            .border_1()
                            .border_color(palette.border)
                            .bg(palette.card_solid_bg)
                            .cursor_pointer()
                            .hover(|s| s.bg(palette.subtle_bg))
                            .text_size(px(11.))
                            .text_color(palette.text_secondary)
                            .on_click(move |_, _, cx| {
                                let pid_c = pid.clone();
                                let _ = this_probe.update(cx, |w, cx| {
                                    w.probing_proxies.insert(pid_c.clone());
                                    w.send_cmd(BackendCmd::ProbeProxy(pid_c));
                                    cx.notify();
                                });
                            })
                            .child(if probing { "检测中…" } else { "实测" }),
                    )
                })
                .child(
                    h_flex()
                        .id(SharedString::from(format!("mihomo-node-toggle-{idx}")))
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(4.))
                        .px(px(10.))
                        .py(px(5.))
                        .rounded_lg()
                        .cursor_pointer()
                        .border_1()
                        .border_color(if is_enabled {
                            palette.border
                        } else {
                            palette.primary_bg
                        })
                        .bg(if is_enabled {
                            palette.subtle_bg
                        } else {
                            palette.primary_bg
                        })
                        .hover(|s| s.opacity(0.9))
                        .text_size(px(11.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if is_enabled {
                            palette.text_secondary
                        } else {
                            palette.primary_fg
                        })
                        .on_click(move |_, _, cx| {
                            let sid = sub_id_toggle.clone();
                            let nm = node_name_toggle.clone();
                            let _ = this_toggle.update(cx, |w, _| {
                                if is_enabled {
                                    w.send_cmd(BackendCmd::DisableMihomoNodeProxy {
                                        sub_id: sid,
                                        node_name: nm,
                                    });
                                } else {
                                    w.send_cmd(BackendCmd::EnableMihomoNodeAsProxy {
                                        sub_id: sid,
                                        node_name: nm,
                                    });
                                }
                            });
                        })
                        .child(if is_enabled {
                            "移出出口"
                        } else {
                            "加为账号出口"
                        }),
                ),
        )
}

fn short_proto_label(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "hysteria2" => "HY2".into(),
        "hysteria" => "HY".into(),
        "shadowsocks" | "ss" => "SS".into(),
        "shadowsocksr" | "ssr" => "SSR".into(),
        "wireguard" => "WG".into(),
        other if other.is_empty() => "PROXY".into(),
        other => other.to_ascii_uppercase(),
    }
}
