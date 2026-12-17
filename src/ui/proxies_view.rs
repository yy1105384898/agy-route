use gpui_kit::StatefulInteractiveElement as _;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::core::models::{AccountRecord, BridgeMode, ProxyNode};
use crate::daemon::BackendCmd;
use crate::ui::assets::{CatalogIcon, lucide_icon};
use crate::ui::palette::Palette;
use crate::ui::widgets::{format_bytes, status_dot, tier_badge};
use crate::ui::workspace::{AccountViewMode, ProxyBindStats, ProxyFilter, ToastKind, Workspace};

/// 代理桥接控制台：双列紧凑卡片网格 + 紧凑表格视图 + 多号拥挤风控预警 + 卡片内一键展开改绑。
pub fn render(
    ws: &Workspace,
    this: &Entity<Workspace>,
    palette: &Palette,
) -> impl IntoElement {
    let this_add = this.clone();
    let this_batch = this.clone();
    let this_sync = this.clone();
    let this_local_px = this.clone();
    let this_grid = this.clone();
    let this_table = this.clone();

    let count_all = ws.proxies.len();
    let count_healthy = ws
        .proxies
        .iter()
        .filter(|p| p.enabled && p.hk_redirected != Some(true))
        .count();
    let count_bound = ws
        .proxies
        .iter()
        .filter(|p| ws.proxy_bind_stats(&p.id).active > 0)
        .count();
    let count_crowded = ws
        .proxies
        .iter()
        .filter(|p| {
            !(p.source == "local_proxy" || p.nature.contains("本机代理"))
                && ws.proxy_bind_stats(&p.id).active >= 3
        })
        .count();
    let count_free = ws
        .proxies
        .iter()
        .filter(|p| {
            p.enabled && p.hk_redirected != Some(true) && ws.proxy_bind_stats(&p.id).active == 0
        })
        .count();
    let count_risky = ws
        .proxies
        .iter()
        .filter(|p| !p.enabled || p.hk_redirected == Some(true))
        .count();

    let filtered_proxies: Vec<&ProxyNode> = ws
        .proxies
        .iter()
        .filter(|p| {
            let bind_stats = ws.proxy_bind_stats(&p.id);
            let match_filter = match ws.proxy_filter {
                ProxyFilter::All => true,
                ProxyFilter::Healthy => p.enabled && p.hk_redirected != Some(true),
                ProxyFilter::Bound => bind_stats.active > 0,
                ProxyFilter::Crowded => {
                    !(p.source == "local_proxy" || p.nature.contains("本机代理"))
                        && bind_stats.active >= 3
                }
                ProxyFilter::Free => {
                    p.enabled && p.hk_redirected != Some(true) && bind_stats.active == 0
                }
                ProxyFilter::Risky => !p.enabled || p.hk_redirected == Some(true),
            };
            if !match_filter {
                return false;
            }
            if ws.search_query.is_empty() {
                return true;
            }
            let q = &ws.search_query;
            p.name.to_ascii_lowercase().contains(q)
                || p.nature.to_ascii_lowercase().contains(q)
                || p.effective_port().to_string().contains(q)
                || p.masked_upstream().to_ascii_lowercase().contains(q)
                || p.last_egress_ip
                    .as_deref()
                    .map(|ip| ip.to_ascii_lowercase().contains(q))
                    .unwrap_or(false)
                || p.country_code
                    .as_deref()
                    .map(|cc| cc.to_ascii_lowercase().contains(q))
                    .unwrap_or(false)
                || p.isp
                    .as_deref()
                    .map(|isp| isp.to_ascii_lowercase().contains(q))
                    .unwrap_or(false)
                || ws
                    .occupants_for_proxy(&p.id)
                    .iter()
                    .any(|a| a.email.to_ascii_lowercase().contains(q))
        })
        .collect();

    // 1. 页面主标题行（对齐账号页：左侧标题 + 计数 + 卡片/列表切换；右侧操作按钮）
    let header = h_flex()
        .w_full()
        .mb(px(10.))
        .items_center()
        .justify_between()
        .gap(px(12.))
        .child(
            h_flex()
                .items_center()
                .gap(px(10.))
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .text_size(px(16.))
                                .font_weight(FontWeight::BOLD)
                                .text_color(palette.text_primary)
                                .child("代理桥接"),
                        )
                        .child(
                            div()
                                .px(px(8.))
                                .py(px(2.))
                                .rounded_full()
                                .bg(palette.subtle_bg)
                                .text_size(px(11.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.text_muted)
                                .child(format!("{} / {}", filtered_proxies.len(), count_all)),
                        ),
                )
                .child(
                    h_flex()
                        .p(px(3.))
                        .rounded_lg()
                        .bg(palette.subtle_bg)
                        .border_1()
                        .border_color(palette.border)
                        .gap(px(2.))
                        .child(
                            h_flex()
                                .id("btn-proxy-view-grid")
                                .items_center()
                                .gap(px(4.))
                                .px(px(8.))
                                .py(px(4.))
                                .rounded_md()
                                .cursor_pointer()
                                .bg(if ws.proxy_view_mode == AccountViewMode::Grid {
                                    palette.card_solid_bg
                                } else {
                                    Hsla::transparent_black()
                                })
                                .text_size(px(11.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if ws.proxy_view_mode == AccountViewMode::Grid {
                                    palette.text_primary
                                } else {
                                    palette.text_muted
                                })
                                .on_click(move |_, _, cx| {
                                    let _ = this_grid.update(cx, |w, cx| {
                                        w.proxy_view_mode = AccountViewMode::Grid;
                                        cx.notify();
                                    });
                                })
                                .child(lucide_icon(
                                    CatalogIcon::LayoutGrid,
                                    12.,
                                    if ws.proxy_view_mode == AccountViewMode::Grid {
                                        palette.accent_indigo
                                    } else {
                                        palette.text_muted
                                    },
                                ))
                                .child("卡片"),
                        )
                        .child(
                            h_flex()
                                .id("btn-proxy-view-table")
                                .items_center()
                                .gap(px(4.))
                                .px(px(8.))
                                .py(px(4.))
                                .rounded_md()
                                .cursor_pointer()
                                .bg(if ws.proxy_view_mode == AccountViewMode::Table {
                                    palette.card_solid_bg
                                } else {
                                    Hsla::transparent_black()
                                })
                                .text_size(px(11.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if ws.proxy_view_mode == AccountViewMode::Table {
                                    palette.text_primary
                                } else {
                                    palette.text_muted
                                })
                                .on_click(move |_, _, cx| {
                                    let _ = this_table.update(cx, |w, cx| {
                                        w.proxy_view_mode = AccountViewMode::Table;
                                        cx.notify();
                                    });
                                })
                                .child(lucide_icon(
                                    CatalogIcon::List,
                                    12.,
                                    if ws.proxy_view_mode == AccountViewMode::Table {
                                        palette.accent_indigo
                                    } else {
                                        palette.text_muted
                                    },
                                ))
                                .child("列表"),
                        ),
                ),
        )
        .child(
            h_flex()
                .gap(px(7.))
                .child(
                    h_flex()
                        .id("btn-proxy-sync")
                        .test_support()
                        .items_center()
                        .justify_center()
                        .size(px(30.))
                        .rounded_lg()
                        .border_1()
                        .border_color(palette.border)
                        .bg(palette.card_solid_bg)
                        .cursor_pointer()
                        .hover(|s| s.bg(palette.subtle_bg))
                        .on_click(move |_, _, cx| {
                            let _ = this_sync.update(cx, |w, _| {
                                w.send_cmd(BackendCmd::SyncBridges);
                            });
                        })
                        .child(lucide_icon(CatalogIcon::RefreshCw, 13., palette.text_secondary)),
                )
                .child(
                    h_flex()
                        .id("btn-proxy-local-quick")
                        .test_support()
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
                        .text_size(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.text_primary)
                        .on_click(move |_, _, cx| {
                            let _ = this_local_px.update(cx, |w, _| {
                                w.send_cmd(BackendCmd::CreateLocalProxyNode {
                                    addr: None,
                                    bind_unbound_accounts: false,
                                });
                            });
                        })
                        .child(lucide_icon(CatalogIcon::Zap, 12.5, palette.text_secondary))
                        .child("本机代理"),
                )
                .child(
                    h_flex()
                        .id("btn-proxy-batch")
                        .test_support()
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
                        .text_size(px(12.))
                        .text_color(palette.text_primary)
                        .on_click(move |_, window, cx| {
                            let _ = this_batch.update(cx, |w, cx| {
                                w.open_proxy_modal(None, true, window, cx);
                            });
                        })
                        .child(lucide_icon(CatalogIcon::FolderInput, 12.5, palette.text_secondary))
                        .child("批量导入"),
                )
                .child(
                    h_flex()
                        .id("btn-proxy-add")
                        .test_support()
                        .items_center()
                        .gap(px(5.))
                        .px(px(12.))
                        .py(px(6.))
                        .rounded_lg()
                        .bg(palette.brand_gradient())
                        .cursor_pointer()
                        .shadow(palette.button_shadow())
                        .text_size(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.primary_fg)
                        .on_click(move |_, window, cx| {
                            let _ = this_add.update(cx, |w, cx| {
                                w.open_proxy_modal(None, false, window, cx);
                            });
                        })
                        .child(lucide_icon(CatalogIcon::Plus, 13., palette.primary_fg))
                        .child("新增节点"),
                ),
        );

    // 2. 紧凑筛选栏：告别 6 个平铺胶囊，改为「空闲可绑」快捷切换 +「线路状态」下拉菜单
    let cur_filter = ws.proxy_filter;
    let free_active = cur_filter == ProxyFilter::Free;
    let this_free = this.clone();
    let free_quick_btn = h_flex()
        .id("px-flt-quick-free")
        .h(px(30.))
        .px(px(10.))
        .gap(px(5.))
        .items_center()
        .rounded_lg()
        .border_1()
        .border_color(if free_active {
            palette.status_ok.opacity(0.45)
        } else {
            palette.border
        })
        .bg(if free_active {
            palette.ok_tint
        } else {
            palette.card_solid_bg
        })
        .cursor_pointer()
        .hover(|s| {
            s.bg(if free_active {
                palette.ok_tint
            } else {
                palette.subtle_bg
            })
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_click(move |_, _, cx| {
            let _ = this_free.update(cx, |w, cx| {
                w.proxy_filter_menu_open = false;
                w.proxy_filter = if w.proxy_filter == ProxyFilter::Free {
                    ProxyFilter::All
                } else {
                    ProxyFilter::Free
                };
                cx.notify();
            });
        })
        .child(
            div()
                .text_size(px(12.))
                .font_weight(if free_active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(if free_active {
                    palette.status_ok
                } else {
                    palette.text_primary
                })
                .child("空闲可绑"),
        )
        .child(
            div()
                .px(px(5.5))
                .py(px(0.5))
                .rounded_full()
                .bg(if free_active {
                    palette.status_ok.opacity(0.14)
                } else {
                    palette.subtle_bg
                })
                .text_size(px(10.))
                .font_weight(FontWeight::BOLD)
                .text_color(if free_active {
                    palette.status_ok
                } else {
                    palette.text_muted
                })
                .child(count_free.to_string()),
        );

    let filter_label = match cur_filter {
        ProxyFilter::All => "全部",
        ProxyFilter::Healthy => "可用健康",
        ProxyFilter::Bound => "在用已绑",
        ProxyFilter::Crowded => "在用拥挤 (≥3)",
        ProxyFilter::Free => "空闲可绑",
        ProxyFilter::Risky => "已拦截 / 停用",
    };
    let is_menu_open = ws.proxy_filter_menu_open;
    let dropdown_active = cur_filter != ProxyFilter::All || is_menu_open;
    let this_toggle_menu = this.clone();

    let px_menu_item = |id: &'static str, label: &'static str, cnt: usize, f: ProxyFilter| {
        let selected = cur_filter == f;
        let this_f = this.clone();
        h_flex()
            .id(id)
            .w_full()
            .h(px(30.))
            .px(px(8.))
            .rounded_lg()
            .items_center()
            .justify_between()
            .gap(px(10.))
            .cursor_pointer()
            .bg(if selected {
                palette.subtle_bg
            } else {
                Hsla::transparent_black()
            })
            .hover(|s| s.bg(palette.subtle_bg))
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_click(move |_, _, cx| {
                let _ = this_f.update(cx, |w, cx| {
                    w.proxy_filter = f;
                    w.proxy_filter_menu_open = false;
                    cx.notify();
                });
            })
            .child(
                h_flex()
                    .items_center()
                    .gap(px(6.))
                    .child(if selected {
                        lucide_icon(CatalogIcon::Check, 12., palette.text_primary)
                            .into_any_element()
                    } else {
                        div().w(px(12.)).into_any_element()
                    })
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(if selected {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(if selected {
                                palette.text_primary
                            } else {
                                palette.text_secondary
                            })
                            .child(label),
                    ),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .font_weight(if selected {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(if cnt == 0 {
                        palette.text_faint
                    } else {
                        palette.text_muted
                    })
                    .child(cnt.to_string()),
            )
    };

    let status_dropdown = div()
        .relative()
        .child(
            h_flex()
                .id("px-flt-menu-trigger")
                .h(px(30.))
                .px(px(10.))
                .gap(px(5.))
                .items_center()
                .rounded_lg()
                .border_1()
                .border_color(if dropdown_active {
                    palette.border_strong
                } else {
                    palette.border
                })
                .bg(if dropdown_active {
                    palette.subtle_bg
                } else {
                    palette.card_solid_bg
                })
                .cursor_pointer()
                .hover(|s| s.bg(palette.subtle_bg))
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .on_click(move |_, _, cx| {
                    let _ = this_toggle_menu.update(cx, |w, cx| {
                        w.proxy_filter_menu_open = !w.proxy_filter_menu_open;
                        cx.notify();
                    });
                })
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(palette.text_muted)
                        .child("状态"),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .font_weight(if cur_filter != ProxyFilter::All {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(if cur_filter != ProxyFilter::All {
                            palette.text_primary
                        } else {
                            palette.text_secondary
                        })
                        .child(filter_label),
                )
                .child(lucide_icon(
                    if is_menu_open {
                        CatalogIcon::ChevronUp
                    } else {
                        CatalogIcon::ChevronDown
                    },
                    12.,
                    palette.text_muted,
                )),
        )
        .when(is_menu_open, |el| {
            let panel = v_flex()
                .w(px(196.))
                .p(px(5.))
                .gap(px(2.))
                .rounded_xl()
                .bg(palette.card_solid_bg)
                .border_1()
                .border_color(palette.border_strong)
                .shadow(palette.card_shadow(true))
                .occlude()
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .child(px_menu_item("px-flt-all", "全部线路", count_all, ProxyFilter::All))
                .child(px_menu_item(
                    "px-flt-healthy",
                    "可用健康",
                    count_healthy,
                    ProxyFilter::Healthy,
                ))
                .child(px_menu_item(
                    "px-flt-bound",
                    "在用已绑",
                    count_bound,
                    ProxyFilter::Bound,
                ))
                .child(px_menu_item(
                    "px-flt-crowded",
                    "在用拥挤 (≥3)",
                    count_crowded,
                    ProxyFilter::Crowded,
                ))
                .child(px_menu_item(
                    "px-flt-free",
                    "空闲可绑",
                    count_free,
                    ProxyFilter::Free,
                ))
                .child(px_menu_item(
                    "px-flt-risky",
                    "已拦截 / 停用",
                    count_risky,
                    ProxyFilter::Risky,
                ));
            el.child(
                div()
                    .absolute()
                    .top_full()
                    .left_0()
                    .mt(px(5.))
                    .child(deferred(panel).with_priority(10)),
            )
        });

    let has_px_filter = cur_filter != ProxyFilter::All || !ws.search_query.is_empty();
    let this_px_reset = this.clone();
    let filter_bar = h_flex()
        .w_full()
        .mb(px(10.))
        .items_center()
        .justify_between()
        .gap(px(10.))
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap(px(7.))
                .child(free_quick_btn)
                .child(div().w(px(1.)).h(px(16.)).mx(px(2.)).bg(palette.border))
                .child(status_dropdown)
                .when(has_px_filter, |el| {
                    el.child(
                        h_flex()
                            .id("px-flt-reset-inline")
                            .h(px(28.))
                            .px(px(8.))
                            .gap(px(4.))
                            .items_center()
                            .rounded_lg()
                            .cursor_pointer()
                            .hover(|s| s.bg(palette.subtle_bg))
                            .text_size(px(11.5))
                            .text_color(palette.text_muted)
                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .on_click(move |_, window, cx| {
                                let _ = this_px_reset.update(cx, |w, cx| {
                                    w.proxy_filter = ProxyFilter::All;
                                    w.proxy_filter_menu_open = false;
                                    if !w.search_query.is_empty() {
                                        w.search_query.clear();
                                        w.search_input
                                            .update(cx, |s, cx| s.set_value("", window, cx));
                                    }
                                    cx.notify();
                                });
                            })
                            .child(lucide_icon(
                                CatalogIcon::RotateCcw,
                                11.,
                                palette.text_muted,
                            ))
                            .child("重置"),
                    )
                }),
        )
        .child(ws.render_search_box(this, palette));

    // 4. 内容区：空状态 / 双列卡片网格 / 紧凑表格列表
    let content: AnyElement = if filtered_proxies.is_empty() {
        let this_empty_sync = this.clone();
        v_flex()
            .id("proxies-empty-state")
            .test_support()
            .w_full()
            .p(px(40.))
            .gap(px(10.))
            .rounded_2xl()
            .border_1()
            .border_dashed()
            .border_color(palette.border)
            .bg(palette.card_bg)
            .items_center()
            .justify_center()
            .child(
                div()
                    .size(px(46.))
                    .rounded_2xl()
                    .bg(palette.indigo_tint)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(lucide_icon(CatalogIcon::Waypoints, 22., palette.accent_indigo)),
            )
            .child(
                div()
                    .text_size(px(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette.text_primary)
                    .child("暂无匹配的代理节点"),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(palette.text_muted)
                    .child("点击「新增节点」或「批量导入」添加代理"),
            )
            .when(ws.browser_registry.exists && ws.proxies.is_empty(), |el| {
                let total_nodes = ws.browser_registry.total_nodes;
                el.child(
                    h_flex()
                        .id("empty-sync-registry")
                        .mt(px(4.))
                        .items_center()
                        .gap(px(6.))
                        .px(px(14.))
                        .py(px(8.))
                        .rounded_xl()
                        .bg(palette.primary_bg)
                        .cursor_pointer()
                        .shadow(palette.button_shadow())
                        .text_size(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.primary_fg)
                        .on_click(move |_, _, cx| {
                            let _ = this_empty_sync.update(cx, |w, _| {
                                w.send_cmd(BackendCmd::SyncBrowserRegistry {
                                    mode: BridgeMode::Managed,
                                });
                            });
                        })
                        .child(lucide_icon(CatalogIcon::RefreshCw, 13., palette.primary_fg))
                        .child(format!("同步本地台账 ({total_nodes} 条)")),
                )
            })
            .into_any_element()
    } else if ws.proxy_view_mode == AccountViewMode::Table {
        render_table_view(ws, &filtered_proxies, this, palette).into_any_element()
    } else {
        let mut grid = v_flex().w_full().gap(px(10.)).pb(px(12.));
        for pair in filtered_proxies.chunks(2) {
            let mut row = h_flex().w_full().gap(px(10.)).items_stretch();
            row = row.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(render_bridge_card(ws, pair[0], this, palette)),
            );
            if pair.len() == 2 {
                row = row.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(render_bridge_card(ws, pair[1], this, palette)),
                );
            } else {
                row = row.child(div().flex_1().min_w_0());
            }
            grid = grid.child(row);
        }
        grid.into_any_element()
    };

    let egress_off_banner = if !ws.settings.proxy_egress_enabled {
        let this_reopen = this.clone();
        let target_desc = ws.egress_fallback_label();
        Some(
            h_flex()
                .w_full()
                .mb(px(10.))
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
                                            "账号代理出口已关闭 · 当前走 {target_desc}"
                                        )),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(palette.text_secondary)
                                        .child(if ws.settings.is_using_mihomo_hop() {
                                            format!(
                                                "已停止全部本地 :109XX 账号独立出口，当前全部流量由{} :{} 统一承载；下方节点配置与历史绑定均已保留，随时可重新开启。",
                                                ws.settings.builtin_hop_short_name(),
                                                crate::core::models::MIHOMO_HOP_PORT
                                            )
                                        } else {
                                            "已停止全部本地 :109XX 节点桥接，避免与本机 Clash 链式套娃；下方节点配置与历史绑定均已保留，随时可重新开启。".to_string()
                                        }),
                                ),
                        ),
                )
                .child(
                    div()
                        .id("proxies-reopen-egress")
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

    v_flex()
        .size_full()
        .min_h_0()
        .child(header)
        .when_some(egress_off_banner, |el, b| el.child(b))
        .child(filter_bar)
        .child(
            div()
                .id("proxies-scroll")
                .test_support()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .pr(px(4.))
                .child(content),
        )
}

/// 渲染极简绑定数胶囊：仅按「有效在用号」判断拥挤（≥3 黄点、≥5 红点），若含历史封禁/停用号则以 `在用 X / Y` 区分展示。
fn render_bind_count_badge(
    proxy_id: &str,
    stats: ProxyBindStats,
    is_local_shared: bool,
    expanded: bool,
    this: &Entity<Workspace>,
    palette: &Palette,
) -> AnyElement {
    let arrow = if expanded { "▴" } else { "▾" };
    let label = if stats.total == 0 {
        "空闲".to_string()
    } else if is_local_shared {
        if stats.active == stats.total {
            format!("共用 {} {arrow}", stats.active)
        } else {
            format!("共用 {} / {} {arrow}", stats.active, stats.total)
        }
    } else if stats.active == stats.total {
        format!("在用 {} {arrow}", stats.active)
    } else {
        format!("在用 {} / {} {arrow}", stats.active, stats.total)
    };
    let dot_opt = if is_local_shared || stats.active < 3 {
        None
    } else if stats.active < 5 {
        Some(palette.status_warn)
    } else {
        Some(palette.status_err)
    };

    let pid = proxy_id.to_string();
    let this_toggle = this.clone();
    let mut pill = h_flex()
        .id(SharedString::from(format!("px-bind-toggle-{proxy_id}")))
        .flex_shrink_0()
        .items_center()
        .gap(px(5.))
        .px(px(8.))
        .py(px(2.5))
        .rounded_full()
        .bg(palette.subtle_bg)
        .border_1()
        .border_color(palette.border)
        .text_size(px(10.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(if stats.active == 0 {
            palette.text_faint
        } else {
            palette.text_secondary
        })
        .when_some(dot_opt, |el, c| el.child(status_dot(c, false, 5.5)))
        .child(label);

    if stats.total > 0 {
        pill = pill
            .cursor_pointer()
            .hover(|s| s.opacity(0.85))
            .on_click(move |_, _, cx| {
                let id_c = pid.clone();
                let _ = this_toggle.update(cx, |w, cx| {
                    if !w.expanded_proxy_bindings.remove(&id_c) {
                        w.expanded_proxy_bindings.insert(id_c);
                    }
                    cx.notify();
                });
            });
    }
    pill.into_any_element()
}

/// 展开后的已绑账号明细面板：在用账号排前、异常/封禁/停用排后，支持一键解绑已封禁/停用账号。
fn render_expanded_occupants(
    ws: &Workspace,
    proxy_id: &str,
    stats: ProxyBindStats,
    occupants: &[&AccountRecord],
    this: &Entity<Workspace>,
    palette: &Palette,
) -> AnyElement {
    let summary_text = if stats.inactive() == 0 {
        format!("在用 {} 个账号", stats.active)
    } else {
        format!(
            "在用 {} · 停用/异常 {}（共 {}）",
            stats.active,
            stats.inactive(),
            stats.total
        )
    };
    let pid_clean = proxy_id.to_string();
    let this_clean = this.clone();
    let mut panel = v_flex()
        .w_full()
        .p(px(8.))
        .gap(px(5.))
        .rounded_xl()
        .bg(palette.subtle_bg)
        .border_1()
        .border_color(palette.border)
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    div()
                        .text_size(px(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.text_secondary)
                        .child(summary_text),
                )
                .when(stats.cleanable_dead > 0, |el| {
                    let dead_n = stats.cleanable_dead;
                    el.child(
                        div()
                            .id(SharedString::from(format!("px-clean-dead-{proxy_id}")))
                            .flex_shrink_0()
                            .px(px(7.))
                            .py(px(2.))
                            .rounded_md()
                            .bg(palette.card_solid_bg)
                            .border_1()
                            .border_color(palette.border)
                            .cursor_pointer()
                            .hover(|s| s.border_color(palette.border_strong).bg(palette.subtle_bg))
                            .text_size(px(10.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.text_secondary)
                            .on_click(move |_, _, cx| {
                                let p = pid_clean.clone();
                                let _ = this_clean.update(cx, |w, _| {
                                    w.send_cmd(BackendCmd::UnbindDeadAccountsOnProxy(p));
                                });
                            })
                            .child(format!("解绑封禁/停用 ({dead_n})")),
                    )
                }),
        );

    for acc in occupants {
        let aid = acc.id.clone();
        let this_open = this.clone();
        let issue = acc.quota.as_ref().and_then(|q| q.short_issue_badge());
        let is_dead = acc.disabled || acc.quota.as_ref().is_some_and(|q| q.is_banned());
        panel = panel.child(
            h_flex()
                .id(SharedString::from(format!("px-occ-{proxy_id}-{}", acc.id)))
                .w_full()
                .px(px(8.))
                .py(px(5.))
                .rounded_lg()
                .bg(palette.card_solid_bg)
                .border_1()
                .border_color(palette.border)
                .when(is_dead, |el| el.opacity(0.68))
                .items_center()
                .justify_between()
                .gap(px(6.))
                .cursor_pointer()
                .hover(|s| s.border_color(palette.accent_indigo))
                .on_click(move |_, window, cx| {
                    let id_c = aid.clone();
                    let _ = this_open.update(cx, |w, cx| {
                        w.open_account_manage_modal(id_c, window, cx);
                    });
                })
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(6.))
                        .min_w_0()
                        .flex_1()
                        .child(tier_badge(acc.tier_label(), palette))
                        .child(
                            div()
                                .text_size(px(11.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if is_dead {
                                    palette.text_faint
                                } else {
                                    palette.text_primary
                                })
                                .truncate()
                                .child(ws.display_email(&acc.email)),
                        )
                        .when(acc.disabled, |el| {
                            el.child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(5.))
                                    .py(px(1.))
                                    .rounded_full()
                                    .bg(palette.subtle_bg)
                                    .text_size(px(9.5))
                                    .text_color(palette.text_faint)
                                    .child("已停用"),
                            )
                        })
                        .when_some(issue, |el, badge| {
                            let is_warn = badge == "需验证" || badge == "地区受限";
                            el.child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(5.))
                                    .py(px(1.))
                                    .rounded_full()
                                    .bg(if is_warn {
                                        palette.warn_tint
                                    } else {
                                        palette.err_tint
                                    })
                                    .text_size(px(9.5))
                                    .text_color(if is_warn {
                                        palette.status_warn
                                    } else {
                                        palette.status_err
                                    })
                                    .child(badge),
                            )
                        }),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(10.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.accent_indigo)
                        .child("改绑 →"),
                ),
        );
    }

    panel.into_any_element()
}

/// 双列模式单张代理卡片：3 层干净布局（身份+风控绑定徽章 -> 出口/上游信息盒 -> 极简流量与精简操作栏）。
fn render_bridge_card(
    ws: &Workspace,
    p: &ProxyNode,
    this: &Entity<Workspace>,
    palette: &Palette,
) -> impl IntoElement {
    let snap = ws.bridge_snapshot(&p.id);
    let listening = snap.map(|s| s.listening).unwrap_or(false);
    let probing = ws.probing_proxies.contains(&p.id);
    let occupants = ws.occupants_for_proxy(&p.id);
    let bind_stats = ws.proxy_bind_stats(&p.id);
    let expanded = ws.expanded_proxy_bindings.contains(&p.id) && bind_stats.total > 0;

    let hk_bad = p.hk_redirected == Some(true);
    let is_hk_cc = p
        .country_code
        .as_deref()
        .is_some_and(|c| c.eq_ignore_ascii_case("HK") || c.eq_ignore_ascii_case("CN"));
    let eff_port = p.effective_port();
    let egress_enabled = ws.settings.proxy_egress_enabled;
    let eff_hop_sid = ws
        .mihomo
        .hop_sub_id
        .as_deref()
        .unwrap_or(ws.settings.mihomo_hop_sub_id.trim());
    let eff_hop_name = ws
        .mihomo
        .hop_node_name
        .as_deref()
        .unwrap_or(ws.settings.mihomo_hop_node_name.trim());
    let is_active_builtin_hop = ws.settings.is_using_mihomo_hop()
        && ws.mihomo.hop_active
        && p.mihomo_ref()
            .is_some_and(|(sid, n)| sid == eff_hop_sid && n == eff_hop_name);
    let standby_by_egress_off = !egress_enabled && !listening && !is_active_builtin_hop;

    let dot_color = if !p.enabled || hk_bad {
        palette.status_err
    } else if is_active_builtin_hop {
        palette.status_ok
    } else if standby_by_egress_off {
        palette.status_idle
    } else if is_hk_cc || !listening {
        palette.status_warn
    } else {
        palette.status_ok
    };

    let pid_probe = p.id.clone();
    let pid_toggle = p.id.clone();
    let pid_del = p.id.clone();
    let p_edit = p.clone();
    let p_toggle = p.clone();
    let socks_url = p.local_socks5h_url();
    let del_armed = ws.is_delete_proxy_armed(&p.id);

    let this_probe = this.clone();
    let this_edit = this.clone();
    let this_toggle = this.clone();
    let this_del = this.clone();
    let this_copy_socks = this.clone();

    let ip_disp = p.last_egress_ip.as_deref().unwrap_or("待实测公网出口");
    let latency_opt = p.last_latency_ms;
    let upstream_masked = p.masked_upstream();

    // 仅在跳板与全局默认不同时显示差异标签，并提供一键对齐按钮消除隐形跳板冲突
    let default_hop = ws.settings.default_local_hop.trim();
    let node_hop = p.local_hop.as_deref().unwrap_or("").trim();
    let hop_mismatch = !p.is_mihomo()
        && p.source != "local_proxy"
        && !node_hop.eq_ignore_ascii_case(default_hop);
    let hop_diff_tag = if p.is_mihomo() {
        None
    } else if node_hop.is_empty() && !default_hop.is_empty() {
        Some("当前节点: 直连（未走全局前置）".to_string())
    } else if !node_hop.is_empty() && !node_hop.eq_ignore_ascii_case(default_hop) {
        Some(format!("当前节点跳板: {node_hop}（与全局不一致）"))
    } else {
        None
    };

    let sub_meta = {
        let mut parts = Vec::new();
        let nature_trim = p.nature.trim();
        if !nature_trim.is_empty() {
            let nature_disp = if p.is_mihomo() {
                if let Some(rest) = nature_trim.strip_prefix("Mihomo · ") {
                    format!("订阅 · {rest}")
                } else {
                    nature_trim.to_string()
                }
            } else {
                nature_trim.to_string()
            };
            parts.push(nature_disp);
        }
        parts.push(upstream_masked);
        if let Some(tag) = hop_diff_tag {
            parts.push(tag);
        }
        if p.prefer_ipv6_local_dns {
            parts.push(p.dns_mode_label().to_string());
        }
        parts.join(" · ")
    };

    let active_c = snap.map(|s| s.active_conns).unwrap_or(0);
    let total_c = snap.map(|s| s.total_conns).unwrap_or(0);
    let total_b = snap.map(|s| s.bytes_tx + s.bytes_rx).unwrap_or(0);
    let stats_text = if !p.enabled {
        "已停用".to_string()
    } else if is_active_builtin_hop && !egress_enabled {
        let role = if ws.mihomo.hop_failover_active {
            "暂代前置"
        } else {
            "全局前置"
        };
        format!(
            "{role} :{} 运行中（账号出口 :{eff_port} 待机）",
            crate::core::models::MIHOMO_HOP_PORT
        )
    } else if standby_by_egress_off {
        "账号出口已关 · 待机".to_string()
    } else if p.bridge_mode == BridgeMode::External {
        if listening {
            format!("外部复用 :{eff_port} 在线")
        } else {
            format!("外部端口 :{eff_port} 未监听")
        }
    } else if listening {
        format!(
            "活跃 {active_c} · 累计 {total_c} 次 · {}",
            format_bytes(total_b)
        )
    } else {
        "端口未监听".to_string()
    };

    v_flex()
        .id(SharedString::from(format!("proxy-card-{}", p.id)))
        .w_full()
        .h_full()
        .p(px(13.))
        .gap(px(9.))
        .rounded_2xl()
        .bg(palette.card_bg)
        .border_1()
        .border_color(if hk_bad {
            palette.status_err.opacity(0.55)
        } else {
            palette.border
        })
        .shadow(palette.card_shadow(false))
        // 1. 顶部：状态灯 + 名称 + 端口 + 地区/送中徽章 + 右侧风控分级绑定胶囊
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(6.))
                        .min_w_0()
                        .flex_1()
                        .child(status_dot(
                            dot_color,
                            (listening || is_active_builtin_hop)
                                && p.enabled
                                && !hk_bad
                                && !is_hk_cc,
                            8.,
                        ))
                        .child(
                            div()
                                .text_size(px(13.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(if p.enabled {
                                    palette.text_primary
                                } else {
                                    palette.text_muted
                                })
                                .truncate()
                                .child(p.name.clone()),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .px(px(6.))
                                .py(px(1.5))
                                .rounded_md()
                                .bg(if p.bridge_mode == BridgeMode::External {
                                    palette.cyan_tint
                                } else {
                                    palette.subtle_bg
                                })
                                .border_1()
                                .border_color(palette.border)
                                .text_size(px(10.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if p.bridge_mode == BridgeMode::External {
                                    palette.accent_cyan
                                } else {
                                    palette.text_secondary
                                })
                                .child(format!(":{eff_port}")),
                        )
                        .when(p.is_mihomo(), |el| {
                            el.child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(5.5))
                                    .py(px(1.5))
                                    .rounded_md()
                                    .bg(palette.indigo_tint)
                                    .border_1()
                                    .border_color(palette.border)
                                    .text_size(px(9.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.accent_indigo)
                                    .child(ws.settings.active_kernel_display_name()),
                            )
                        })
                        .when(is_active_builtin_hop, |el| {
                            el.child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(6.))
                                    .py(px(1.5))
                                    .rounded_md()
                                    .bg(palette.ok_tint)
                                    .border_1()
                                    .border_color(palette.status_ok.opacity(0.45))
                                    .text_size(px(9.5))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(palette.status_ok)
                                    .child(format!(
                                        "{} :{}",
                                        if ws.mihomo.hop_failover_active {
                                            "暂代前置"
                                        } else {
                                            "全局前置"
                                        },
                                        crate::core::models::MIHOMO_HOP_PORT
                                    )),
                            )
                        })
                        .when(hk_bad, |el| {
                            el.child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(6.))
                                    .py(px(1.5))
                                    .rounded_full()
                                    .bg(palette.err_tint)
                                    .text_size(px(10.))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(palette.status_err)
                                    .child("送中拦截"),
                            )
                        })
                        .when(!hk_bad && p.country_code.is_some(), |el| {
                            let cc = p.country_code.as_deref().unwrap_or("");
                            el.child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(5.5))
                                    .py(px(1.))
                                    .rounded_md()
                                    .bg(palette.subtle_bg)
                                    .text_size(px(10.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if is_hk_cc {
                                        palette.status_warn
                                    } else {
                                        palette.text_muted
                                    })
                                    .child(cc.to_string()),
                            )
                        }),
                )
                .child(render_bind_count_badge(
                    &p.id,
                    bind_stats,
                    p.source == "local_proxy" || p.nature.contains("本机代理"),
                    expanded,
                    this,
                    palette,
                )),
        )
        // 2. 中部：第 1 行纯公网 IP + 右对齐延迟，第 2 行 ISP · 备注/上游
        .child({
            let detail_line = match p.isp.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(isp) => format!("{isp} · {sub_meta}"),
                None => sub_meta,
            };
            v_flex()
                .w_full()
                .px(px(2.))
                .gap(px(3.))
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if hk_bad {
                                    palette.status_err
                                } else if p.last_egress_ip.is_some() {
                                    palette.text_primary
                                } else {
                                    palette.text_faint
                                })
                                .truncate()
                                .child(ip_disp.to_string()),
                        )
                        .when_some(latency_opt, |el, ms| {
                            let lat_color = if ms >= 2500 {
                                palette.status_warn
                            } else {
                                palette.text_muted
                            };
                            el.child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(lat_color)
                                    .child(format!("{ms}ms")),
                            )
                        }),
                )
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(palette.text_muted)
                        .truncate()
                        .child(detail_line),
                )
        })
        // 按需展开的全部已绑账号清单（点击绑定胶囊触发）
        .when(expanded, |el| {
            el.child(render_expanded_occupants(
                ws, &p.id, bind_stats, &occupants, this, palette,
            ))
        })
        // 节点跳板与当前全局前置不一致时，直接亮出醒目警告与一键对齐按钮
        .when(hop_mismatch, |el| {
            let pid_align = p.id.clone();
            let this_align = this.clone();
            let target_desc = if default_hop.is_empty() {
                "直连".to_string()
            } else {
                default_hop.to_string()
            };
            el.child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .justify_between()
                    .gap(px(6.))
                    .px(px(8.))
                    .py(px(5.))
                    .rounded_lg()
                    .bg(palette.warn_tint)
                    .border_1()
                    .border_color(palette.status_warn.opacity(0.4))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(5.))
                            .child(div().flex_shrink_0().child(lucide_icon(
                                CatalogIcon::CircleAlert,
                                11.,
                                palette.accent_amber,
                            )))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(10.5))
                                    .text_color(palette.text_primary)
                                    .child(format!(
                                        "跳板未对齐：当前为「{}」",
                                        if node_hop.is_empty() { "直连" } else { node_hop }
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("px-align-hop-{}", p.id)))
                            .flex_shrink_0()
                            .px(px(7.))
                            .py(px(2.))
                            .rounded_md()
                            .bg(palette.card_solid_bg)
                            .border_1()
                            .border_color(palette.border_strong)
                            .cursor_pointer()
                            .hover(|s| s.bg(palette.subtle_bg))
                            .text_size(px(10.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text_primary)
                            .on_click(move |_, _, cx| {
                                let pid_c = pid_align.clone();
                                let _ = this_align.update(cx, |w, _| {
                                    w.send_cmd(BackendCmd::AlignProxyHopToGlobal {
                                        proxy_id: pid_c,
                                    });
                                });
                            })
                            .child(format!("对齐为 {target_desc}")),
                    ),
            )
        })
        // 备注/异常提示
        .when(!p.notes.is_empty(), |el| {
            el.child(
                h_flex()
                    .items_center()
                    .gap(px(5.))
                    .px(px(8.))
                    .py(px(4.))
                    .rounded_lg()
                    .bg(if hk_bad || !p.enabled {
                        palette.err_tint
                    } else {
                        palette.subtle_bg
                    })
                    .child(lucide_icon(
                        CatalogIcon::CircleAlert,
                        11.,
                        if hk_bad || !p.enabled {
                            palette.status_err
                        } else {
                            palette.text_muted
                        },
                    ))
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(if hk_bad || !p.enabled {
                                palette.status_err
                            } else {
                                palette.text_muted
                            })
                            .truncate()
                            .child(p.notes.clone()),
                    ),
            )
        })
        // 3. 底部：极简流量统计 + 紧凑操作栏
        .child(
            h_flex()
                .mt_auto()
                .pt(px(4.))
                .border_t_1()
                .border_color(palette.divider)
                .w_full()
                .items_center()
                .justify_between()
                .gap(px(6.))
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .text_size(px(10.5))
                        .text_color(if is_active_builtin_hop && !egress_enabled {
                            palette.status_ok
                        } else if !listening && p.enabled && !standby_by_egress_off {
                            palette.status_warn
                        } else {
                            palette.text_faint
                        })
                        .truncate()
                        .child(stats_text),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(4.))
                        .child(
                            h_flex()
                                .id(SharedString::from(format!("proxy-probe-{}", p.id)))
                                .items_center()
                                .gap(px(3.5))
                                .px(px(8.))
                                .py(px(4.))
                                .rounded_lg()
                                .bg(palette.indigo_tint)
                                .border_1()
                                .border_color(palette.accent_indigo.opacity(0.24))
                                .cursor_pointer()
                                .hover(|s| s.bg(palette.blue_tint))
                                .text_size(px(11.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.accent_indigo)
                                .on_click(move |_, _, cx| {
                                    if probing {
                                        return;
                                    }
                                    let id_c = pid_probe.clone();
                                    let _ = this_probe.update(cx, |w, cx| {
                                        w.trigger_probe_proxy(id_c, cx);
                                    });
                                })
                                .child(lucide_icon(CatalogIcon::Zap, 11., palette.accent_indigo))
                                .child(if probing { "实测中" } else { "实测" }),
                        )
                        .child(
                            h_flex()
                                .id(SharedString::from(format!("copy-socks-{}", p.id)))
                                .items_center()
                                .justify_center()
                                .size(px(24.))
                                .rounded_lg()
                                .border_1()
                                .border_color(palette.border)
                                .bg(palette.card_solid_bg)
                                .cursor_pointer()
                                .hover(|s| s.bg(palette.subtle_bg))
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        socks_url.clone(),
                                    ));
                                    let _ = this_copy_socks.update(cx, |w, cx| {
                                        w.set_toast(ToastKind::Ok, format!("已复制 {socks_url}"));
                                        cx.notify();
                                    });
                                })
                                .child(lucide_icon(CatalogIcon::Copy, 11.5, palette.text_secondary)),
                        )
                        .child(
                            h_flex()
                                .id(SharedString::from(format!("proxy-edit-{}", p.id)))
                                .items_center()
                                .justify_center()
                                .size(px(24.))
                                .rounded_lg()
                                .border_1()
                                .border_color(palette.border)
                                .bg(palette.card_solid_bg)
                                .cursor_pointer()
                                .hover(|s| s.bg(palette.subtle_bg))
                                .on_click(move |_, window, cx| {
                                    let node_c = p_edit.clone();
                                    let _ = this_edit.update(cx, |w, cx| {
                                        w.open_proxy_modal(Some(&node_c), false, window, cx);
                                    });
                                })
                                .child(lucide_icon(
                                    CatalogIcon::Pencil,
                                    11.5,
                                    palette.text_secondary,
                                )),
                        )
                        .child(
                            h_flex()
                                .id(SharedString::from(format!("proxy-toggle-{}", pid_toggle)))
                                .items_center()
                                .gap(px(3.))
                                .px(px(7.))
                                .py(px(4.))
                                .rounded_lg()
                                .border_1()
                                .border_color(palette.border)
                                .bg(palette.card_solid_bg)
                                .cursor_pointer()
                                .hover(|s| s.bg(palette.subtle_bg))
                                .text_size(px(10.5))
                                .text_color(if p.enabled {
                                    palette.text_secondary
                                } else {
                                    palette.status_ok
                                })
                                .on_click(move |_, _, cx| {
                                    let mut n = p_toggle.clone();
                                    n.enabled = !n.enabled;
                                    let _ = this_toggle.update(cx, |w, _| {
                                        w.send_cmd(BackendCmd::UpsertProxy(n));
                                    });
                                })
                                .child(lucide_icon(
                                    CatalogIcon::Power,
                                    11.,
                                    if p.enabled {
                                        palette.text_secondary
                                    } else {
                                        palette.status_ok
                                    },
                                ))
                                .child(if p.enabled { "停用" } else { "启用" }),
                        )
                        .child(
                            h_flex()
                                .id(SharedString::from(format!("proxy-del-{}", pid_del)))
                                .items_center()
                                .justify_center()
                                .gap(px(3.))
                                .px(px(if del_armed { 7. } else { 6. }))
                                .py(px(4.))
                                .rounded_lg()
                                .border_1()
                                .border_color(if del_armed {
                                    palette.status_err
                                } else {
                                    palette.border
                                })
                                .bg(if del_armed {
                                    palette.status_err
                                } else {
                                    palette.card_solid_bg
                                })
                                .cursor_pointer()
                                .hover(|s| {
                                    s.bg(if del_armed {
                                        palette.status_err
                                    } else {
                                        palette.err_tint
                                    })
                                })
                                .text_size(px(10.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(Hsla::from(rgb(0xffffff)))
                                .on_click(move |_, _, cx| {
                                    let id_c = pid_del.clone();
                                    let _ = this_del.update(cx, |w, cx| {
                                        w.request_delete_proxy_with_confirm(id_c, cx);
                                    });
                                })
                                .child(lucide_icon(
                                    CatalogIcon::X,
                                    11.5,
                                    if del_armed {
                                        Hsla::from(rgb(0xffffff))
                                    } else {
                                        palette.text_muted
                                    },
                                ))
                                .when(del_armed, |el| el.child("删?")),
                        ),
                ),
        )
}

/// 紧凑 7 列严格垂直对齐表格视图：节点/端口 | 地区 | 公网 IP | ISP | 延迟 | 绑定 | 操作。
fn render_table_view(
    ws: &Workspace,
    proxies: &[&ProxyNode],
    this: &Entity<Workspace>,
    palette: &Palette,
) -> impl IntoElement {
    let mut table = v_flex()
        .w_full()
        .rounded_2xl()
        .bg(palette.card_bg)
        .border_1()
        .border_color(palette.border)
        .overflow_hidden()
        .child(
            h_flex()
                .w_full()
                .px(px(14.))
                .py(px(8.5))
                .bg(palette.subtle_bg)
                .border_b_1()
                .border_color(palette.divider)
                .gap(px(10.))
                .text_size(px(11.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette.text_muted)
                .child(div().w(px(195.)).flex_shrink_0().child("节点 / 端口"))
                .child(div().w(px(52.)).flex_shrink_0().child("地区"))
                .child(div().w(px(185.)).flex_shrink_0().child("公网 IP"))
                .child(div().flex_1().min_w_0().child("ISP / 运营商"))
                .child(
                    div()
                        .w(px(62.))
                        .flex_shrink_0()
                        .flex()
                        .justify_end()
                        .child("延迟"),
                )
                .child(div().w(px(88.)).flex_shrink_0().child("绑定"))
                .child(
                    div()
                        .w(px(210.))
                        .flex_shrink_0()
                        .flex()
                        .justify_end()
                        .child("操作"),
                ),
        );

    for (idx, p) in proxies.iter().enumerate() {
        let snap = ws.bridge_snapshot(&p.id);
        let listening = snap.map(|s| s.listening).unwrap_or(false);
        let probing = ws.probing_proxies.contains(&p.id);
        let occupants = ws.occupants_for_proxy(&p.id);
        let bind_stats = ws.proxy_bind_stats(&p.id);
        let expanded = ws.expanded_proxy_bindings.contains(&p.id) && bind_stats.total > 0;
        let hk_bad = p.hk_redirected == Some(true);
        let is_hk_cc = p
            .country_code
            .as_deref()
            .is_some_and(|c| c.eq_ignore_ascii_case("HK") || c.eq_ignore_ascii_case("CN"));
        let eff_port = p.effective_port();
        let tbl_egress_enabled = ws.settings.proxy_egress_enabled;
        let tbl_eff_hop_sid = ws
            .mihomo
            .hop_sub_id
            .as_deref()
            .unwrap_or(ws.settings.mihomo_hop_sub_id.trim());
        let tbl_eff_hop_name = ws
            .mihomo
            .hop_node_name
            .as_deref()
            .unwrap_or(ws.settings.mihomo_hop_node_name.trim());
        let tbl_is_builtin_hop = ws.settings.is_using_mihomo_hop()
            && ws.mihomo.hop_active
            && p.mihomo_ref()
                .is_some_and(|(sid, n)| sid == tbl_eff_hop_sid && n == tbl_eff_hop_name);
        let tbl_standby = !tbl_egress_enabled && !listening && !tbl_is_builtin_hop;
        let dot_color = if !p.enabled || hk_bad {
            palette.status_err
        } else if tbl_is_builtin_hop {
            palette.status_ok
        } else if tbl_standby {
            palette.status_idle
        } else if is_hk_cc || !listening {
            palette.status_warn
        } else {
            palette.status_ok
        };

        let pid_probe = p.id.clone();
        let pid_copy = p.id.clone();
        let pid_toggle = p.id.clone();
        let pid_del = p.id.clone();
        let p_edit = (*p).clone();
        let p_toggle = (*p).clone();
        let del_armed = ws.is_delete_proxy_armed(&p.id);
        let this_probe = this.clone();
        let this_copy = this.clone();
        let this_edit = this.clone();
        let this_toggle = this.clone();
        let this_del = this.clone();

        let ip_text = p.last_egress_ip.as_deref().unwrap_or("—");
        let cc_text = if hk_bad {
            "送中".to_string()
        } else {
            p.country_code
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("—")
                .to_string()
        };
        let isp_text = p
            .isp
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("—");
        let lat_opt = p.last_latency_ms;

        table = table.child(
            v_flex()
                .w_full()
                .when(idx > 0, |el| el.border_t_1().border_color(palette.divider))
                .child(
                    h_flex()
                        .w_full()
                        .px(px(14.))
                        .py(px(8.5))
                        .gap(px(10.))
                        .items_center()
                        .hover(|s| s.bg(palette.subtle_bg.opacity(0.6)))
                        // 列 1：节点 / 端口
                        .child(
                            h_flex()
                                .w(px(195.))
                                .flex_shrink_0()
                                .items_center()
                                .gap(px(7.))
                                .min_w_0()
                                .child(status_dot(
                                    dot_color,
                                    (listening || tbl_is_builtin_hop)
                                        && p.enabled
                                        && !hk_bad
                                        && !is_hk_cc,
                                    7.,
                                ))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(px(12.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(if p.enabled {
                                            palette.text_primary
                                        } else {
                                            palette.text_muted
                                        })
                                        .truncate()
                                        .child(p.name.clone()),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .px(px(5.))
                                        .py(px(1.))
                                        .rounded_md()
                                        .bg(palette.subtle_bg)
                                        .text_size(px(10.))
                                        .text_color(palette.text_muted)
                                        .child(format!(":{eff_port}")),
                                ),
                        )
                        // 列 2：地区（严格对齐）
                        .child(
                            h_flex()
                                .w(px(52.))
                                .flex_shrink_0()
                                .items_center()
                                .child(
                                    div()
                                        .px(px(6.))
                                        .py(px(1.))
                                        .rounded_md()
                                        .bg(if hk_bad {
                                            palette.err_tint
                                        } else if cc_text == "—" {
                                            Hsla::transparent_black()
                                        } else {
                                            palette.subtle_bg
                                        })
                                        .text_size(px(10.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(if hk_bad {
                                            palette.status_err
                                        } else if is_hk_cc {
                                            palette.status_warn
                                        } else if cc_text == "—" {
                                            palette.text_faint
                                        } else {
                                            palette.text_secondary
                                        })
                                        .child(cc_text),
                                ),
                        )
                        // 列 3：公网 IP（严格对齐）
                        .child(
                            div()
                                .w(px(185.))
                                .flex_shrink_0()
                                .text_size(px(11.5))
                                .font_weight(if p.last_egress_ip.is_some() {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(if hk_bad {
                                    palette.status_err
                                } else if p.last_egress_ip.is_some() {
                                    palette.text_primary
                                } else {
                                    palette.text_faint
                                })
                                .truncate()
                                .child(ip_text.to_string()),
                        )
                        // 列 4：ISP / 运营商（弹性列）
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(11.5))
                                .text_color(if isp_text == "—" {
                                    palette.text_faint
                                } else {
                                    palette.text_muted
                                })
                                .truncate()
                                .child(isp_text.to_string()),
                        )
                        // 列 5：延迟（右对齐）
                        .child(
                            div()
                                .w(px(62.))
                                .flex_shrink_0()
                                .flex()
                                .justify_end()
                                .text_size(px(11.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(match lat_opt {
                                    Some(ms) if ms >= 2500 => palette.status_warn,
                                    Some(_) => palette.text_muted,
                                    None => palette.text_faint,
                                })
                                .child(
                                    lat_opt
                                        .map(|ms| format!("{ms}ms"))
                                        .unwrap_or_else(|| "—".into()),
                                ),
                        )
                        // 列 6：绑定（自然宽紧凑胶囊，不再被 120px 拉长变形）
                        .child(
                            h_flex()
                                .w(px(88.))
                                .flex_shrink_0()
                                .items_center()
                                .child(render_bind_count_badge(
                                    &p.id,
                                    bind_stats,
                                    p.source == "local_proxy" || p.nature.contains("本机代理"),
                                    expanded,
                                    this,
                                    palette,
                                )),
                        )
                        // 列 7：操作（右对齐）
                        .child(
                            h_flex()
                                .w(px(210.))
                                .flex_shrink_0()
                                .justify_end()
                                .items_center()
                                .gap(px(4.))
                                .child(
                                    h_flex()
                                        .id(SharedString::from(format!("tbl-px-probe-{}", p.id)))
                                        .items_center()
                                        .gap(px(3.))
                                        .px(px(7.))
                                        .py(px(3.5))
                                        .rounded_lg()
                                        .bg(palette.indigo_tint)
                                        .cursor_pointer()
                                        .text_size(px(10.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette.accent_indigo)
                                        .on_click(move |_, _, cx| {
                                            if probing {
                                                return;
                                            }
                                            let id_c = pid_probe.clone();
                                            let _ = this_probe.update(cx, |w, cx| {
                                                w.trigger_probe_proxy(id_c, cx);
                                            });
                                        })
                                        .child(if probing { "实测中" } else { "实测" }),
                                )
                                .child(
                                    h_flex()
                                        .id(SharedString::from(format!("tbl-px-copy-{pid_copy}")))
                                        .items_center()
                                        .justify_center()
                                        .size(px(24.))
                                        .rounded_lg()
                                        .border_1()
                                        .border_color(palette.border)
                                        .bg(palette.card_solid_bg)
                                        .cursor_pointer()
                                        .hover(|s| s.bg(palette.subtle_bg))
                                        .on_click(move |_, _, cx| {
                                            let socks = format!("socks5://127.0.0.1:{eff_port}");
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                socks.clone(),
                                            ));
                                            let _ = this_copy.update(cx, |w, cx| {
                                                w.set_toast(ToastKind::Ok, format!("已复制 {socks}"));
                                                cx.notify();
                                            });
                                        })
                                        .child(lucide_icon(
                                            CatalogIcon::Copy,
                                            11.5,
                                            palette.text_secondary,
                                        )),
                                )
                                .child(
                                    h_flex()
                                        .id(SharedString::from(format!("tbl-px-edit-{}", p.id)))
                                        .items_center()
                                        .justify_center()
                                        .size(px(24.))
                                        .rounded_lg()
                                        .border_1()
                                        .border_color(palette.border)
                                        .bg(palette.card_solid_bg)
                                        .cursor_pointer()
                                        .hover(|s| s.bg(palette.subtle_bg))
                                        .on_click(move |_, window, cx| {
                                            let node_c = p_edit.clone();
                                            let _ = this_edit.update(cx, |w, cx| {
                                                w.open_proxy_modal(Some(&node_c), false, window, cx);
                                            });
                                        })
                                        .child(lucide_icon(
                                            CatalogIcon::Pencil,
                                            11.5,
                                            palette.text_secondary,
                                        )),
                                )
                                .child(
                                    h_flex()
                                        .id(SharedString::from(format!("tbl-px-tog-{pid_toggle}")))
                                        .items_center()
                                        .px(px(6.5))
                                        .py(px(3.5))
                                        .rounded_lg()
                                        .border_1()
                                        .border_color(palette.border)
                                        .bg(palette.card_solid_bg)
                                        .cursor_pointer()
                                        .hover(|s| s.bg(palette.subtle_bg))
                                        .text_size(px(10.5))
                                        .text_color(if p.enabled {
                                            palette.text_secondary
                                        } else {
                                            palette.status_ok
                                        })
                                        .on_click(move |_, _, cx| {
                                            let mut n = p_toggle.clone();
                                            n.enabled = !n.enabled;
                                            let _ = this_toggle.update(cx, |w, _| {
                                                w.send_cmd(BackendCmd::UpsertProxy(n));
                                            });
                                        })
                                        .child(if p.enabled { "停用" } else { "启用" }),
                                )
                                .child(
                                    h_flex()
                                        .id(SharedString::from(format!("tbl-px-del-{pid_del}")))
                                        .items_center()
                                        .justify_center()
                                        .gap(px(2.5))
                                        .px(px(6.))
                                        .py(px(3.5))
                                        .rounded_lg()
                                        .border_1()
                                        .border_color(if del_armed {
                                            palette.status_err
                                        } else {
                                            palette.border
                                        })
                                        .bg(if del_armed {
                                            palette.status_err
                                        } else {
                                            palette.card_solid_bg
                                        })
                                        .cursor_pointer()
                                        .hover(|s| {
                                            s.bg(if del_armed {
                                                palette.status_err
                                            } else {
                                                palette.err_tint
                                            })
                                        })
                                        .on_click(move |_, _, cx| {
                                            let id_c = pid_del.clone();
                                            let _ = this_del.update(cx, |w, cx| {
                                                w.request_delete_proxy_with_confirm(id_c, cx);
                                            });
                                        })
                                        .child(lucide_icon(
                                            CatalogIcon::X,
                                            11.5,
                                            if del_armed {
                                                Hsla::from(rgb(0xffffff))
                                            } else {
                                                palette.text_muted
                                            },
                                        ))
                                        .when(del_armed, |el| {
                                            el.child(
                                                div()
                                                    .text_size(px(10.5))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(rgb(0xffffff))
                                                    .child("删?"),
                                            )
                                        }),
                                ),
                        ),
                )
                .when(expanded, |el| {
                    el.child(
                        div()
                            .px(px(14.))
                            .pb(px(10.))
                            .child(render_expanded_occupants(
                                ws, &p.id, bind_stats, &occupants, this, palette,
                            )),
                    )
                }),
        );
    }

    table
}
