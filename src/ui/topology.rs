//! 实时网络链路可视化拓扑图组件（GPUI 原生绘制，深浅主题自适应）：
//! - 以 4 个图形节点卡片 + 彩色实体连线与箭头胶囊呈现完整流量路径：
//!   `Antigravity (:18921)` ──▶ `中转层 (内置Clash / 本机Clash / 直连)` ──▶ `落地层 (家宽 / 订阅出口 / 已关)` ──▶ `Google / AI & 其余`
//! - 支持点击任意节点直达对应弹窗或分流页（点中转弹选内置节点、点落地弹选家宽出口、点入口进出站分流）。

use gpui_kit::StatefulInteractiveElement as _;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::core::models::MIHOMO_HOP_PORT;
use crate::ui::assets::{CatalogIcon, lucide_icon};
use crate::ui::palette::Palette;
use crate::ui::widgets::status_dot;
use crate::ui::workspace::{NavTab, Workspace};

#[derive(Clone, Copy, PartialEq, Eq)]
enum NodeTone {
    Ok,
    Warn,
    Err,
    Muted,
    Accent,
}

impl NodeTone {
    fn colors(self, palette: &Palette) -> (Hsla, Hsla, Hsla) {
        // (主色调, 浅底色, 边框色)
        match self {
            Self::Ok => (
                palette.status_ok,
                palette.ok_tint,
                palette.status_ok.opacity(0.42),
            ),
            Self::Warn => (
                palette.status_warn,
                palette.warn_tint,
                palette.status_warn.opacity(0.48),
            ),
            Self::Err => (
                palette.status_err,
                palette.err_tint,
                palette.status_err.opacity(0.55),
            ),
            Self::Muted => (palette.text_muted, palette.subtle_bg, palette.border),
            Self::Accent => (
                palette.accent_indigo,
                palette.indigo_tint,
                palette.accent_indigo.opacity(0.42),
            ),
        }
    }
}

/// 渲染紧凑可视化实时链路拓扑卡片（总览页常驻，网络页可折叠展开）。
pub fn render(
    ws: &Workspace,
    this: &Entity<Workspace>,
    palette: &Palette,
    show_go_network_btn: bool,
) -> impl IntoElement {
    let egress_enabled = ws.settings.proxy_egress_enabled;
    let hop_raw = ws.settings.default_local_hop.trim();
    let hop_direct = hop_raw.is_empty();
    let using_mihomo = ws.settings.is_using_mihomo_hop();
    let has_mihomo_hop = ws.settings.has_mihomo_hop();
    let hop_ok = hop_direct || ws.hop_status.online || (using_mihomo && ws.mihomo.hop_active);
    let split_is_global = ws.settings.ide_route_mode.eq_ignore_ascii_case("global");
    let fallback_direct = ws
        .settings
        .ide_split_fallback
        .eq_ignore_ascii_case("direct");

    let active_proxy = ws
        .ide_router
        .proxy_id
        .as_deref()
        .and_then(|pid| ws.proxies.iter().find(|p| p.id == pid));
    let active_bridge = active_proxy.and_then(|p| {
        ws.bridges
            .iter()
            .find(|b| b.proxy_id == p.id || b.local_port == p.effective_port())
    });

    let builtin_name = ws.settings.builtin_hop_short_name();
    // 当前场景模式胶囊名称与颜色
    let (mode_name, mode_tone) = if !egress_enabled {
        if hop_direct {
            ("代理出口已关 · 本机直连".to_string(), NodeTone::Warn)
        } else if using_mihomo {
            (
                format!("仅走{builtin_name}"),
                if hop_ok { NodeTone::Ok } else { NodeTone::Err },
            )
        } else {
            (
                "仅走本机Clash".to_string(),
                if hop_ok { NodeTone::Ok } else { NodeTone::Err },
            )
        }
    } else if using_mihomo && has_mihomo_hop {
        (
            format!("{builtin_name}-家宽落地"),
            if hop_ok { NodeTone::Ok } else { NodeTone::Err },
        )
    } else if hop_direct {
        ("直连-家宽落地".to_string(), NodeTone::Ok)
    } else {
        (
            "本机Clash-家宽落地".to_string(),
            if hop_ok { NodeTone::Ok } else { NodeTone::Err },
        )
    };
    let (mode_fg, mode_bg, mode_bd) = mode_tone.colors(palette);

    // ---------- 节点 1：Antigravity 客户端 + :18921 入口 ----------
    let ide_tone = if !ws.ide_router.listening {
        NodeTone::Err
    } else if ws.ide_runtime.running && !ws.ide_runtime.managed {
        NodeTone::Warn
    } else {
        NodeTone::Accent
    };
    let ide_badge = if !ws.ide_router.listening {
        "入口未监听".to_string()
    } else if ws.ide_runtime.running && ws.ide_runtime.managed {
        "已托管".to_string()
    } else if ws.ide_runtime.running {
        "未托管".to_string()
    } else {
        "待机中".to_string()
    };
    let router_conns =
        ws.ide_router.total_conns + ws.bridges.iter().map(|b| b.total_conns).sum::<u64>();
    let ide_sub = format!("入口 :{} · 累计 {router_conns} 连接", ws.ide_router.port);

    let builtin_hop_name = ws.settings.builtin_hop_short_name();
    // ---------- 节点 2：中转层（内置sing-box / 内置Clash / 本机Clash / 直连） ----------
    let (hop_title, hop_badge, hop_sub, hop_tone, hop_dimmed) = if hop_direct {
        (
            "直连（无中转）".to_string(),
            "已跳过".to_string(),
            format!("点击可切{builtin_hop_name}"),
            NodeTone::Muted,
            true,
        )
    } else if using_mihomo {
        let node_name = ws
            .mihomo
            .hop_node_name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("未选节点");
        let hop_ms = ws.mihomo.hop_delay_ms;
        let hop_failover = ws.mihomo.hop_failover_active;
        let hop_dead = ws.mihomo.hop_alive == Some(false);
        let (badge, tone) = if !has_mihomo_hop {
            ("待选节点".to_string(), NodeTone::Warn)
        } else if !hop_ok {
            (format!(":{MIHOMO_HOP_PORT} 离线"), NodeTone::Err)
        } else if hop_failover {
            let b = match hop_ms {
                Some(ms) => format!("暂切 · {ms}ms"),
                None => format!("暂切 :{MIHOMO_HOP_PORT}"),
            };
            (b, NodeTone::Warn)
        } else if hop_dead {
            (format!(":{MIHOMO_HOP_PORT} · 失活"), NodeTone::Err)
        } else if let Some(ms) = hop_ms {
            let t = if ms < 180 {
                NodeTone::Ok
            } else if ms < 450 {
                NodeTone::Warn
            } else {
                NodeTone::Err
            };
            (format!(":{MIHOMO_HOP_PORT} · {ms}ms"), t)
        } else {
            (format!(":{MIHOMO_HOP_PORT} 在线"), NodeTone::Ok)
        };
        let sub_text = if hop_failover {
            format!("{node_name} (暂代)")
        } else {
            node_name.to_string()
        };
        (
            builtin_name.to_string(),
            badge,
            sub_text,
            tone,
            false,
        )
    } else {
        let lat = ws
            .hop_status
            .latency_ms
            .map(|ms| format!("{ms}ms"))
            .unwrap_or_else(|| "在线".into());
        let (badge, tone) = if ws.hop_status.online {
            (lat, NodeTone::Ok)
        } else {
            ("已离线".to_string(), NodeTone::Err)
        };
        (
            "本机Clash".to_string(),
            badge,
            hop_raw.to_string(),
            tone,
            false,
        )
    };

    // ---------- 节点 3：落地层（家宽 / 订阅出口 / 已关） ----------
    let (egress_title, egress_badge, egress_sub, egress_tone, egress_dimmed) = if !egress_enabled {
        (
            "家宽落地".to_string(),
            "已关闭".to_string(),
            "点击开启并选家宽".to_string(),
            NodeTone::Muted,
            true,
        )
    } else if let Some(p) = active_proxy {
        let is_hk = p.hk_redirected == Some(true);
        let listening = active_bridge.is_some_and(|b| b.listening);
        let kind_title = if p.is_mihomo() {
            "订阅出口"
        } else {
            "家宽落地"
        };
        let ip_part = p
            .last_egress_ip
            .as_deref()
            .unwrap_or("待测IP");
        let egress_ms = p
            .mihomo_ref()
            .and_then(|(sid, nname)| {
                ws.mihomo
                    .subscriptions
                    .iter()
                    .find(|s| s.id == sid)
                    .and_then(|s| s.nodes.iter().find(|n| n.name == nname))
                    .and_then(|n| n.delay_ms)
            })
            .or(p.last_latency_ms);
        let (badge, tone) = if is_hk {
            ("已送中".to_string(), NodeTone::Err)
        } else if listening {
            if let Some(ms) = egress_ms {
                let t = if ms < 220 {
                    NodeTone::Ok
                } else if ms < 500 {
                    NodeTone::Warn
                } else {
                    NodeTone::Err
                };
                (format!(":{} · {ms}ms", p.effective_port()), t)
            } else {
                (format!(":{} 在线", p.effective_port()), NodeTone::Ok)
            }
        } else {
            (format!(":{} 待就绪", p.effective_port()), NodeTone::Warn)
        };
        (
            kind_title.to_string(),
            badge,
            format!("{} · {ip_part}", p.name),
            tone,
            false,
        )
    } else {
        (
            "家宽落地".to_string(),
            "未绑定".to_string(),
            "点此为当前账号选家宽".to_string(),
            NodeTone::Warn,
            false,
        )
    };

    // ---------- 节点 4：目标互联网与分流说明 ----------
    let other_dest = if !egress_enabled {
        if hop_direct {
            "全部 → 本机直连".to_string()
        } else if using_mihomo {
            format!("全部 → {builtin_name}")
        } else {
            "全部 → 本机Clash".to_string()
        }
    } else if split_is_global {
        "全部流量走落地".to_string()
    } else if fallback_direct || hop_direct {
        "其余 → 本机直连".to_string()
    } else if using_mihomo {
        format!("其余 → {builtin_name}")
    } else {
        "其余 → 本机Clash".to_string()
    };
    let overall_ok = ws.ide_router.listening
        && hop_ok
        && (!egress_enabled
            || active_proxy.is_some_and(|p| p.hk_redirected != Some(true)));
    let target_tone = if overall_ok {
        NodeTone::Ok
    } else {
        NodeTone::Warn
    };

    // ---------- 连线状态与标签 ----------
    let link1_label = if !egress_enabled {
        "全部转发"
    } else if split_is_global {
        "全局代理"
    } else {
        "智能分流"
    };
    let link1_tone = if !ws.ide_router.listening {
        NodeTone::Err
    } else if hop_dimmed {
        NodeTone::Muted
    } else if hop_ok {
        NodeTone::Ok
    } else {
        NodeTone::Err
    };

    let link2_label = if !egress_enabled {
        "跳过落地"
    } else if hop_direct {
        "直连落地"
    } else if active_proxy.is_some_and(|p| !p.is_mihomo()) {
        "链式转发"
    } else {
        "Google/AI"
    };
    let link2_tone = if !egress_enabled {
        NodeTone::Muted
    } else if !hop_ok {
        NodeTone::Err
    } else if active_proxy.is_some() {
        egress_tone
    } else {
        NodeTone::Warn
    };

    let link3_label = if !egress_enabled {
        "直出互联网"
    } else {
        "Google/AI"
    };
    let link3_tone = if !egress_enabled {
        if hop_ok { NodeTone::Ok } else { NodeTone::Err }
    } else {
        egress_tone
    };

    let this_routing = this.clone();
    let this_hop = this.clone();
    let this_egress = this.clone();
    let this_go_net = this.clone();
    let this_target = this.clone();

    let node1 = topo_node_card(
        "topo-node-client",
        CatalogIcon::Monitor,
        "Antigravity",
        &ide_badge,
        &ide_sub,
        "分流",
        ide_tone,
        false,
        palette,
        move |window, cx| {
            let _ = this_routing.update(cx, |w, cx| {
                w.switch_tab(NavTab::Routing, window, cx);
            });
        },
    );

    let node2 = topo_node_card(
        "topo-node-hop",
        CatalogIcon::Waypoints,
        &hop_title,
        &hop_badge,
        &hop_sub,
        "换节点",
        hop_tone,
        hop_dimmed,
        palette,
        move |window, cx| {
            let _ = this_hop.update(cx, |w, cx| {
                let hop_label = w.settings.builtin_hop_short_name();
                w.open_mihomo_hop_picker_modal(
                    Some(format!(
                        "选择 1 个订阅节点作为{hop_label}中转（选完立即生效）："
                    )),
                    None,
                    window,
                    cx,
                );
            });
        },
    );

    let node3 = topo_node_card(
        "topo-node-egress",
        CatalogIcon::Globe,
        &egress_title,
        &egress_badge,
        &egress_sub,
        if egress_enabled { "换家宽" } else { "开启" },
        egress_tone,
        egress_dimmed,
        palette,
        move |window, cx| {
            let _ = this_egress.update(cx, |w, cx| {
                let reason = if !w.settings.proxy_egress_enabled {
                    Some("选择任意家宽节点将自动开启「家宽落地」并热切换路由：".into())
                } else {
                    None
                };
                w.open_account_egress_picker_modal(reason, window, cx);
            });
        },
    );

    let node4 = topo_node_card(
        "topo-node-target",
        CatalogIcon::Sparkles,
        "Google / AI",
        if overall_ok { "链路正常" } else { "待检查" },
        &other_dest,
        "分流",
        target_tone,
        false,
        palette,
        move |window, cx| {
            let _ = this_target.update(cx, |w, cx| {
                w.switch_tab(NavTab::Routing, window, cx);
            });
        },
    );

    v_flex()
        .id("live-topology-card")
        .w_full()
        .min_w_0()
        .p(px(14.))
        .gap(px(11.))
        .rounded_2xl()
        .bg(palette.card_bg)
        .border_1()
        .border_color(palette.border)
        .shadow(palette.card_shadow(false))
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .justify_between()
                .items_center()
                .gap(px(8.))
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(7.))
                        .child(lucide_icon(
                            CatalogIcon::Network,
                            14.5,
                            palette.accent_indigo,
                        ))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(palette.text_primary)
                                .child("实时链路拓扑"),
                        )
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(5.))
                                .px(px(8.))
                                .py(px(2.))
                                .rounded_full()
                                .bg(mode_bg)
                                .border_1()
                                .border_color(mode_bd)
                                .child(status_dot(mode_fg, mode_tone == NodeTone::Ok, 5.5))
                                .child(
                                    div()
                                        .text_size(px(10.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(mode_fg)
                                        .child(mode_name),
                                ),
                        ),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .text_size(px(10.5))
                                .text_color(palette.text_muted)
                                .child("点任意节点可直接切换"),
                        )
                        .when(show_go_network_btn, |el| {
                            el.child(
                                h_flex()
                                    .id("topo-go-network")
                                    .items_center()
                                    .gap(px(3.))
                                    .px(px(8.))
                                    .py(px(2.5))
                                    .rounded_lg()
                                    .bg(palette.subtle_bg)
                                    .border_1()
                                    .border_color(palette.border)
                                    .cursor_pointer()
                                    .hover(|s| s.bg(palette.card_solid_bg))
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_secondary)
                                    .on_click(move |_, window, cx| {
                                        let _ = this_go_net.update(cx, |w, cx| {
                                            w.switch_tab(NavTab::Proxies, window, cx);
                                        });
                                    })
                                    .child("场景模式")
                                    .child(lucide_icon(
                                        CatalogIcon::ArrowRight,
                                        11.,
                                        palette.text_muted,
                                    )),
                            )
                        }),
                ),
        )
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .gap(px(4.))
                .child(node1)
                .child(topo_connector(link1_label, link1_tone, hop_dimmed, palette))
                .child(node2)
                .child(topo_connector(
                    link2_label,
                    link2_tone,
                    !egress_enabled,
                    palette,
                ))
                .child(node3)
                .child(topo_connector(link3_label, link3_tone, false, palette))
                .child(node4),
        )
}

#[allow(clippy::too_many_arguments)]
fn topo_node_card(
    id: &'static str,
    icon: CatalogIcon,
    title: &str,
    badge: &str,
    subtitle: &str,
    action_hint: &'static str,
    tone: NodeTone,
    dimmed: bool,
    palette: &Palette,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let (fg, tint, bd) = tone.colors(palette);
    v_flex()
        .id(id)
        .flex_1()
        .min_w_0()
        .px(px(11.))
        .py(px(9.))
        .gap(px(6.))
        .rounded_xl()
        .bg(if dimmed {
            palette.muted_surface_bg
        } else {
            palette.card_solid_bg
        })
        .border_1()
        .border_color(bd)
        .when(dimmed, |el| el.opacity(0.72))
        .cursor_pointer()
        .hover(|s| s.bg(palette.subtle_bg))
        .on_click(move |_, window, cx| {
            on_click(window, cx);
        })
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .justify_between()
                .items_center()
                .gap(px(6.))
                .child(
                    h_flex()
                        .min_w_0()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            div()
                                .flex_shrink_0()
                                .size(px(24.))
                                .rounded_lg()
                                .bg(tint)
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(lucide_icon(icon, 13., fg)),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(12.))
                                .font_weight(FontWeight::BOLD)
                                .text_color(palette.text_primary)
                                .child(title.to_string()),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .px(px(5.5))
                        .py(px(1.))
                        .rounded_md()
                        .bg(palette.subtle_bg)
                        .text_size(px(9.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.text_muted)
                        .child(action_hint),
                ),
        )
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .gap(px(5.))
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(4.))
                        .px(px(6.))
                        .py(px(1.5))
                        .rounded_full()
                        .bg(tint)
                        .child(status_dot(
                            fg,
                            matches!(tone, NodeTone::Ok | NodeTone::Accent),
                            5.,
                        ))
                        .child(
                            div()
                                .text_size(px(10.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(fg)
                                .child(badge.to_string()),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(10.5))
                        .text_color(palette.text_secondary)
                        .child(subtitle.to_string()),
                ),
        )
}

fn topo_connector(
    label: &'static str,
    tone: NodeTone,
    muted_line: bool,
    palette: &Palette,
) -> impl IntoElement {
    let (fg, tint, bd) = tone.colors(palette);
    let line_color = if muted_line {
        palette.border
    } else {
        fg.opacity(0.65)
    };
    v_flex()
        .flex_shrink_0()
        .w(px(64.))
        .items_center()
        .justify_center()
        .gap(px(3.))
        .child(
            div()
                .px(px(5.))
                .py(px(1.))
                .rounded_full()
                .bg(if muted_line { palette.subtle_bg } else { tint })
                .border_1()
                .border_color(if muted_line { palette.border } else { bd })
                .text_size(px(9.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if muted_line { palette.text_muted } else { fg })
                .child(label),
        )
        .child(
            h_flex()
                .w_full()
                .items_center()
                .child(
                    div()
                        .flex_1()
                        .h(px(if muted_line { 1.5 } else { 2. }))
                        .rounded_full()
                        .bg(line_color),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .ml(px(-2.))
                        .child(lucide_icon(
                            CatalogIcon::ArrowRight,
                            12.,
                            if muted_line { palette.text_muted } else { fg },
                        )),
                ),
        )
}
