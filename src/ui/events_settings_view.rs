use gpui_kit::StatefulInteractiveElement as _;
use gpui_kit::component::input::Input;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::daemon::BackendCmd;
use crate::ui::assets::{CatalogIcon, lucide_icon};
use crate::ui::palette::Palette;
use crate::ui::widgets::{status_dot, toggle_switch};
use crate::ui::workspace::{
    EventsViewTab, ProxyLogFilter, SettingsSection, ToastKind, Workspace,
};

pub fn render_events(
    ws: &Workspace,
    this: &Entity<Workspace>,
    palette: &Palette,
) -> impl IntoElement {
    let q = ws.search_query.trim();

    // 汇总代理转发日志（Antigravity :18921 动态路由 + 所有 :109XX 单号桥接，按时间倒序）
    struct ProxyLogRow {
        port: u16,
        source_label: String,
        proto: String,
        target: String,
        route: String,
        egress: String,
        ok: bool,
        timestamp: i64,
    }
    let mut proxy_rows: Vec<ProxyLogRow> = Vec::new();
    for h in &ws.ide_router.recent_hosts {
        let egress = if h.egress.is_empty() {
            ws.ide_router.proxy_name.clone().unwrap_or_default()
        } else {
            h.egress.clone()
        };
        proxy_rows.push(ProxyLogRow {
            port: ws.ide_router.port,
            source_label: "Antigravity".into(),
            proto: h.proto.clone(),
            target: h.target.clone(),
            route: if h.route.is_empty() {
                "account".into()
            } else {
                h.route.clone()
            },
            egress,
            ok: h.ok,
            timestamp: h.timestamp,
        });
    }
    for b in &ws.bridges {
        let p_name = ws
            .proxies
            .iter()
            .find(|p| p.id == b.proxy_id)
            .map(|p| p.name.clone())
            .unwrap_or_else(|| format!("节点:{}", b.local_port));
        for h in &b.recent_hosts {
            let egress = if h.egress.is_empty() {
                p_name.clone()
            } else {
                h.egress.clone()
            };
            proxy_rows.push(ProxyLogRow {
                port: b.local_port,
                source_label: "桥接".into(),
                proto: h.proto.clone(),
                target: h.target.clone(),
                route: if h.route.is_empty() {
                    "account".into()
                } else {
                    h.route.clone()
                },
                egress,
                ok: h.ok,
                timestamp: h.timestamp,
            });
        }
    }
    proxy_rows.sort_by(|a, b| b.timestamp.cmp(&a.timestamp));

    let account_total = ws.events.len();
    let proxy_total = proxy_rows.len();

    let this_tab_acc = this.clone();
    let this_tab_px = this.clone();
    let this_refresh_px = this.clone();

    let tab_seg = h_flex()
        .p(px(3.))
        .rounded_lg()
        .bg(palette.subtle_bg)
        .border_1()
        .border_color(palette.border)
        .gap(px(2.))
        .child(
            h_flex()
                .id("events-tab-account")
                .test_support()
                .items_center()
                .gap(px(5.))
                .px(px(10.))
                .py(px(4.5))
                .rounded_md()
                .cursor_pointer()
                .bg(if ws.events_tab == EventsViewTab::Account {
                    palette.card_solid_bg
                } else {
                    Hsla::transparent_black()
                })
                .text_size(px(12.))
                .font_weight(if ws.events_tab == EventsViewTab::Account {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(if ws.events_tab == EventsViewTab::Account {
                    palette.text_primary
                } else {
                    palette.text_muted
                })
                .on_click(move |_, _, cx| {
                    let _ = this_tab_acc.update(cx, |w, cx| {
                        w.events_tab = EventsViewTab::Account;
                        cx.notify();
                    });
                })
                .child("账号审计")
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(palette.text_faint)
                        .child(account_total.to_string()),
                ),
        )
        .child(
            h_flex()
                .id("events-tab-proxy")
                .test_support()
                .items_center()
                .gap(px(5.))
                .px(px(10.))
                .py(px(4.5))
                .rounded_md()
                .cursor_pointer()
                .bg(if ws.events_tab == EventsViewTab::Proxy {
                    palette.card_solid_bg
                } else {
                    Hsla::transparent_black()
                })
                .text_size(px(12.))
                .font_weight(if ws.events_tab == EventsViewTab::Proxy {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(if ws.events_tab == EventsViewTab::Proxy {
                    palette.text_primary
                } else {
                    palette.text_muted
                })
                .on_click(move |_, _, cx| {
                    let _ = this_tab_px.update(cx, |w, cx| {
                        w.events_tab = EventsViewTab::Proxy;
                        w.send_cmd(BackendCmd::RefreshLiveTelemetry);
                        cx.notify();
                    });
                })
                .child("代理日志")
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(palette.text_faint)
                        .child(proxy_total.to_string()),
                ),
        );

    let header = h_flex()
        .w_full()
        .items_center()
        .justify_between()
        .gap(px(12.))
        .child(
            h_flex()
                .items_center()
                .gap(px(12.))
                .child(
                    div()
                        .text_size(px(16.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(palette.text_primary)
                        .child("审计日志"),
                )
                .child(tab_seg),
        )
        .child(
            h_flex()
                .items_center()
                .gap(px(8.))
                .child(ws.render_search_box(this, palette))
                .when(ws.events_tab == EventsViewTab::Proxy, |el| {
                    el.child(
                        h_flex()
                            .id("btn-proxy-log-refresh")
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
                            .text_color(palette.text_secondary)
                            .on_click(move |_, _, cx| {
                                let _ = this_refresh_px.update(cx, |w, _| {
                                    w.send_cmd(BackendCmd::RefreshLiveTelemetry);
                                });
                            })
                            .child(lucide_icon(
                                CatalogIcon::RefreshCw,
                                12.,
                                palette.text_secondary,
                            ))
                            .child("刷新"),
                    )
                }),
        );

    let body: AnyElement = match ws.events_tab {
        EventsViewTab::Account => {
            let filtered: Vec<_> = ws
                .events
                .iter()
                .filter(|ev| {
                    q.is_empty()
                        || ev.email.to_ascii_lowercase().contains(q)
                        || ev.target.to_ascii_lowercase().contains(q)
                        || ev.message.to_ascii_lowercase().contains(q)
                })
                .collect();

            let mut rows = v_flex().w_full().gap(px(7.)).pb(px(12.));
            if filtered.is_empty() {
                rows = rows.child(
                    v_flex()
                        .p(px(40.))
                        .gap(px(8.))
                        .rounded_2xl()
                        .border_1()
                        .border_dashed()
                        .border_color(palette.border)
                        .bg(palette.card_bg)
                        .items_center()
                        .justify_center()
                        .child(lucide_icon(CatalogIcon::FileText, 24., palette.text_faint))
                        .child(
                            div()
                                .text_size(px(13.))
                                .text_color(palette.text_muted)
                                .child(if ws.events.is_empty() {
                                    "暂无切换记录"
                                } else {
                                    "无匹配日志"
                                }),
                        ),
                );
            } else {
                for ev in filtered {
                    let ts = chrono::DateTime::from_timestamp(ev.created_at, 0)
                        .map(|d| {
                            d.with_timezone(&chrono::Local)
                                .format("%m-%d %H:%M:%S")
                                .to_string()
                        })
                        .unwrap_or_default();
                    let disp_email = ws.display_email(&ev.email);
                    let disp_msg = ws.display_text_redacted(&ev.message);
                    let copy_text = format!("[{ts}] {disp_email} ({}) {disp_msg}", ev.target);
                    let this_copy = this.clone();
                    rows = rows.child(
                        v_flex()
                            .id(SharedString::from(format!("ev-row-{}", ev.id)))
                            .w_full()
                            .px(px(14.))
                            .py(px(10.))
                            .gap(px(5.))
                            .rounded_xl()
                            .bg(palette.card_bg)
                            .border_1()
                            .border_color(palette.border)
                            .shadow(palette.card_shadow(false))
                            .cursor_pointer()
                            .hover(|s| s.bg(palette.subtle_bg))
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copy_text.clone()));
                                let _ = this_copy.update(cx, |w, cx| {
                                    w.set_toast(ToastKind::Ok, "已复制日志");
                                    cx.notify();
                                });
                            })
                            .child(
                                h_flex()
                                    .w_full()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(10.))
                                    .child(
                                        h_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .items_center()
                                            .gap(px(8.))
                                            .child(status_dot(
                                                if ev.success {
                                                    palette.status_ok
                                                } else {
                                                    palette.status_err
                                                },
                                                true,
                                                7.5,
                                            ))
                                            .child(
                                                div()
                                                    .text_size(px(12.5))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(palette.text_primary)
                                                    .truncate()
                                                    .child(disp_email),
                                            )
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .px(px(7.))
                                                    .py(px(1.5))
                                                    .rounded_full()
                                                    .bg(palette.indigo_tint)
                                                    .text_size(px(10.5))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(palette.accent_indigo)
                                                    .child(ev.target.clone()),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .text_size(px(11.))
                                            .text_color(palette.text_faint)
                                            .child(ts),
                                    ),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .pl(px(15.5))
                                    .text_size(px(12.))
                                    .text_color(if ev.success {
                                        palette.text_secondary
                                    } else {
                                        palette.status_err
                                    })
                                    .child(disp_msg),
                            ),
                    );
                }
            }
            div()
                .id("events-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .pr(px(4.))
                .child(rows)
                .into_any_element()
        }
        EventsViewTab::Proxy => {
            let cnt_acc = proxy_rows
                .iter()
                .filter(|r| r.ok && r.route == "account")
                .count();
            let cnt_hop = proxy_rows
                .iter()
                .filter(|r| r.ok && r.route == "hop")
                .count();
            let cnt_dir = proxy_rows
                .iter()
                .filter(|r| r.ok && r.route == "direct")
                .count();
            let cnt_blk = proxy_rows
                .iter()
                .filter(|r| !r.ok || r.route == "blocked")
                .count();

            let filter_pill =
                |id: &'static str, label: &'static str, cnt: usize, f: ProxyLogFilter| {
                    let active = ws.proxy_log_filter == f;
                    let this_f = this.clone();
                    h_flex()
                        .id(id)
                        .items_center()
                        .gap(px(5.))
                        .px(px(10.))
                        .py(px(4.5))
                        .rounded_full()
                        .border_1()
                        .border_color(if active {
                            palette.primary_bg
                        } else {
                            palette.border
                        })
                        .bg(if active {
                            palette.indigo_tint
                        } else {
                            palette.card_bg
                        })
                        .cursor_pointer()
                        .hover(|s| s.bg(palette.subtle_bg))
                        .text_size(px(11.5))
                        .font_weight(if active {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if active {
                            palette.accent_indigo
                        } else {
                            palette.text_secondary
                        })
                        .on_click(move |_, _, cx| {
                            let _ = this_f.update(cx, |w, cx| {
                                w.proxy_log_filter = f;
                                cx.notify();
                            });
                        })
                        .child(label)
                        .child(
                            div()
                                .text_size(px(10.))
                                .font_weight(FontWeight::BOLD)
                                .text_color(if active {
                                    palette.accent_indigo
                                } else {
                                    palette.text_faint
                                })
                                .child(cnt.to_string()),
                        )
                };

            let filter_bar = h_flex()
                .w_full()
                .gap(px(7.))
                .flex_wrap()
                .child(filter_pill("plog-all", "全部", proxy_total, ProxyLogFilter::All))
                .child(filter_pill(
                    "plog-acc",
                    "账号出口",
                    cnt_acc,
                    ProxyLogFilter::Account,
                ))
                .child(filter_pill(
                    "plog-hop",
                    "前置代理",
                    cnt_hop,
                    ProxyLogFilter::Hop,
                ))
                .child(filter_pill(
                    "plog-dir",
                    "本机直连",
                    cnt_dir,
                    ProxyLogFilter::Direct,
                ))
                .child(filter_pill(
                    "plog-blk",
                    "阻断 / 失败",
                    cnt_blk,
                    ProxyLogFilter::Blocked,
                ));

            let filtered: Vec<&ProxyLogRow> = proxy_rows
                .iter()
                .filter(|r| {
                    let route_ok = match ws.proxy_log_filter {
                        ProxyLogFilter::All => true,
                        ProxyLogFilter::Account => r.ok && r.route == "account",
                        ProxyLogFilter::Hop => r.ok && r.route == "hop",
                        ProxyLogFilter::Direct => r.ok && r.route == "direct",
                        ProxyLogFilter::Blocked => !r.ok || r.route == "blocked",
                    };
                    if !route_ok {
                        return false;
                    }
                    q.is_empty()
                        || r.target.to_ascii_lowercase().contains(q)
                        || r.egress.to_ascii_lowercase().contains(q)
                        || r.proto.to_ascii_lowercase().contains(q)
                        || r.route.to_ascii_lowercase().contains(q)
                        || r.port.to_string().contains(q)
                })
                .collect();

            let mut rows = v_flex().w_full().gap(px(6.)).pb(px(12.));
            if filtered.is_empty() {
                rows = rows.child(
                    v_flex()
                        .p(px(40.))
                        .gap(px(8.))
                        .rounded_2xl()
                        .border_1()
                        .border_dashed()
                        .border_color(palette.border)
                        .bg(palette.card_bg)
                        .items_center()
                        .justify_center()
                        .child(lucide_icon(CatalogIcon::Waypoints, 24., palette.text_faint))
                        .child(
                            div()
                                .text_size(px(13.))
                                .text_color(palette.text_muted)
                                .child(if proxy_rows.is_empty() {
                                    "暂无代理转发记录"
                                } else {
                                    "无匹配代理日志"
                                }),
                        ),
                );
            } else {
                for (idx, r) in filtered.into_iter().enumerate() {
                    let ts = chrono::DateTime::from_timestamp(r.timestamp, 0)
                        .map(|d| {
                            d.with_timezone(&chrono::Local)
                                .format("%H:%M:%S")
                                .to_string()
                        })
                        .unwrap_or_default();
                    let (route_label, badge_bg, badge_fg) = if !r.ok {
                        ("阻断", palette.err_tint, palette.status_err)
                    } else {
                        match r.route.as_str() {
                            "hop" => ("前置", palette.ok_tint, palette.status_ok),
                            "direct" => ("直连", palette.warn_tint, palette.accent_amber),
                            _ => ("账号", palette.indigo_tint, palette.accent_indigo),
                        }
                    };
                    let copy_text = format!(
                        "[{ts}] [{route_label}] {} :{} ({}) {} -> {}",
                        r.proto, r.port, r.source_label, r.target, r.egress
                    );
                    let this_copy = this.clone();
                    rows = rows.child(
                        h_flex()
                            .id(("proxy-log-row", idx))
                            .w_full()
                            .px(px(12.))
                            .py(px(8.5))
                            .gap(px(10.))
                            .rounded_xl()
                            .bg(palette.card_bg)
                            .border_1()
                            .border_color(palette.border)
                            .shadow(palette.card_shadow(false))
                            .items_center()
                            .justify_between()
                            .cursor_pointer()
                            .hover(|s| s.bg(palette.subtle_bg))
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copy_text.clone()));
                                let _ = this_copy.update(cx, |w, cx| {
                                    w.set_toast(ToastKind::Ok, "已复制代理日志");
                                    cx.notify();
                                });
                            })
                            .child(
                                h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(status_dot(
                                        if r.ok {
                                            palette.status_ok
                                        } else {
                                            palette.status_err
                                        },
                                        false,
                                        6.5,
                                    ))
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .px(px(6.))
                                            .py(px(1.5))
                                            .rounded_md()
                                            .bg(palette.subtle_bg)
                                            .text_size(px(10.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(palette.text_secondary)
                                            .child(r.proto.clone()),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .text_size(px(11.))
                                            .text_color(palette.text_faint)
                                            .child(format!(":{} {}", r.port, r.source_label)),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_size(px(12.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(palette.text_primary)
                                            .truncate()
                                            .child(r.target.clone()),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap(px(8.))
                                    .when(!r.egress.is_empty(), |el| {
                                        el.child(
                                            div()
                                                .max_w(px(160.))
                                                .truncate()
                                                .text_size(px(11.))
                                                .text_color(palette.text_muted)
                                                .child(format!("→ {}", r.egress)),
                                        )
                                    })
                                    .child(
                                        div()
                                            .px(px(7.))
                                            .py(px(1.5))
                                            .rounded_full()
                                            .bg(badge_bg)
                                            .text_size(px(10.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(badge_fg)
                                            .child(route_label),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.))
                                            .text_color(palette.text_faint)
                                            .child(ts),
                                    ),
                            ),
                    );
                }
            }

            v_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .gap(px(10.))
                .child(filter_bar)
                .child(
                    div()
                        .id("proxy-events-scroll")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .pr(px(4.))
                        .child(rows),
                )
                .into_any_element()
        }
    };

    v_flex()
        .size_full()
        .min_h_0()
        .gap(px(12.))
        .child(header)
        .child(body)
}

pub fn render_settings(
    ws: &Workspace,
    this: &Entity<Workspace>,
    palette: &Palette,
) -> impl IntoElement {
    let this_save = this.clone();

    let field = |label: &'static str, input: gpui_kit::component::input::Input| {
        v_flex()
            .w_full()
            .gap(px(5.))
            .child(
                div()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.text_secondary)
                    .child(label),
            )
            .child(input)
    };

    let section_header = |icon: CatalogIcon, title: &'static str| {
        h_flex()
            .w_full()
            .items_center()
            .gap(px(9.))
            .pb(px(10.))
            .border_b_1()
            .border_color(palette.divider)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(28.))
                    .rounded_lg()
                    .bg(palette.indigo_tint)
                    .child(lucide_icon(icon, 14., palette.accent_indigo)),
            )
            .child(
                div()
                    .text_size(px(13.5))
                    .font_weight(FontWeight::BOLD)
                    .text_color(palette.text_primary)
                    .child(title),
            )
    };

    let card_shell = || {
        v_flex()
            .w_full()
            .p(px(18.))
            .gap(px(12.))
            .rounded_2xl()
            .bg(palette.card_bg)
            .border_1()
            .border_color(palette.border)
            .shadow(palette.card_shadow(false))
    };

    let setting_row_base = |id: &'static str| {
        h_flex()
            .id(id)
            .w_full()
            .items_center()
            .justify_between()
            .gap(px(14.))
            .px(px(12.))
            .py(px(10.))
            .rounded_xl()
            .bg(palette.muted_surface_bg)
            .border_1()
            .border_color(palette.border)
            .hover(|s| s.bg(palette.subtle_bg))
            .cursor_pointer()
    };

    let categories: [(SettingsSection, &'static str, &'static str, CatalogIcon); 5] = [
        (
            SettingsSection::General,
            "settings-cat-general",
            "常规与托盘",
            CatalogIcon::Rocket,
        ),
        (
            SettingsSection::Proxy,
            "settings-cat-proxy",
            "代理与协议",
            CatalogIcon::Waypoints,
        ),
        (
            SettingsSection::Browser,
            "settings-cat-browser",
            "隔离浏览器",
            CatalogIcon::Globe,
        ),
        (
            SettingsSection::Sync,
            "settings-cat-sync",
            "跨端同步",
            CatalogIcon::RefreshCw,
        ),
        (
            SettingsSection::Security,
            "settings-cat-security",
            "安全与维护",
            CatalogIcon::ShieldCheck,
        ),
    ];

    let mut nav_rail = v_flex()
        .w(px(192.))
        .flex_shrink_0()
        .p(px(6.))
        .gap(px(4.))
        .rounded_2xl()
        .bg(palette.card_bg)
        .border_1()
        .border_color(palette.border)
        .shadow(palette.card_shadow(false));

    for (sec, id, title, icon) in categories {
        let active = ws.settings_section == sec;
        let this_sec = this.clone();
        nav_rail = nav_rail.child(
            h_flex()
                .id(id)
                .test_support()
                .w_full()
                .items_center()
                .gap(px(9.))
                .px(px(11.))
                .py(px(9.))
                .rounded_xl()
                .bg(if active {
                    palette.indigo_tint
                } else {
                    Hsla::transparent_black()
                })
                .hover(|s| {
                    if active {
                        s
                    } else {
                        s.bg(palette.subtle_bg)
                    }
                })
                .cursor_pointer()
                .on_click(move |_, _, cx| {
                    let _ = this_sec.update(cx, |w, cx| {
                        w.settings_section = sec;
                        cx.notify();
                    });
                })
                .child(lucide_icon(
                    icon,
                    14.5,
                    if active {
                        palette.accent_indigo
                    } else {
                        palette.text_muted
                    },
                ))
                .child(
                    div()
                        .text_size(px(12.5))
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
                        .child(title),
                ),
        );
    }

    let detail_panel: AnyElement = match ws.settings_section {
        SettingsSection::General => {
            let this_autostart = this.clone();
            let this_close_action = this.clone();
            let this_privacy_mask = this.clone();
            let this_open_onboarding = this.clone();

            v_flex()
                .w_full()
                .gap(px(14.))
                .child(
                    card_shell()
                        .child(section_header(CatalogIcon::Sparkles, "首次初始化与路径自愈"))
                        .child(
                            h_flex()
                                .w_full()
                                .px(px(12.))
                                .py(px(10.))
                                .rounded_xl()
                                .bg(palette.muted_surface_bg)
                                .border_1()
                                .border_color(palette.border)
                                .items_center()
                                .justify_between()
                                .gap(px(10.))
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
                                                .child("环境体检与一键接管向导"),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.))
                                                .text_color(palette.text_muted)
                                                .child("支持随时重跑环境探测与四件套配置；每次启动也会自动校准搬家后的快捷方式/自启/shims/statusLine 路径"),
                                        ),
                                )
                                .child(
                                    div()
                                        .id("btn-reopen-onboarding")
                                        .flex_shrink_0()
                                        .px(px(11.))
                                        .py(px(6.))
                                        .rounded_lg()
                                        .bg(palette.card_solid_bg)
                                        .border_1()
                                        .border_color(palette.border)
                                        .cursor_pointer()
                                        .hover(|s| s.bg(palette.subtle_bg))
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette.text_primary)
                                        .on_click(move |_, _, cx| {
                                            let _ = this_open_onboarding.update(cx, |w, cx| {
                                                w.send_cmd(BackendCmd::DetectEnvironment);
                                                w.open_onboarding_modal(cx);
                                            });
                                        })
                                        .child("打开初始化向导"),
                                ),
                        ),
                )
                .child(
                    card_shell()
                        .child(section_header(CatalogIcon::Rocket, "常规与托盘"))
                        .child(
                            setting_row_base("toggle-autostart")
                                .test_support()
                                .on_click(move |_, _, cx| {
                                    let _ = this_autostart.update(cx, |w, _| {
                                        w.send_cmd(BackendCmd::SetAutostart(!w.autostart_enabled));
                                    });
                                })
                                .child(
                                    v_flex()
                                        .gap(px(2.))
                                        .child(
                                            div()
                                                .text_size(px(12.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(palette.text_primary)
                                                .child("开机自动启动"),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.))
                                                .text_color(palette.text_muted)
                                                .child("登录系统后静默驻留托盘"),
                                        ),
                                )
                                .child(toggle_switch(ws.autostart_enabled, palette)),
                        )
                        .child(
                            setting_row_base("toggle-close-action")
                                .on_click(move |_, _, cx| {
                                    let _ = this_close_action.update(cx, |w, cx| {
                                        w.settings.close_action =
                                            if w.settings.close_action == "tray" {
                                                "exit".into()
                                            } else {
                                                "tray".into()
                                            };
                                        w.send_cmd(BackendCmd::SaveSettings(w.settings.clone()));
                                        cx.notify();
                                    });
                                })
                                .child(
                                    v_flex()
                                        .gap(px(2.))
                                        .child(
                                            div()
                                                .text_size(px(12.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(palette.text_primary)
                                                .child("关闭窗口时最小化到托盘"),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.))
                                                .text_color(palette.text_muted)
                                                .child("保持后台代理与路由运行"),
                                        ),
                                )
                                .child(toggle_switch(ws.settings.close_action == "tray", palette)),
                        )
                        .child(
                            setting_row_base("toggle-privacy-mask")
                                .test_support()
                                .on_click(move |_, _, cx| {
                                    let _ = this_privacy_mask.update(cx, |w, cx| {
                                        w.toggle_privacy_mask(cx);
                                    });
                                })
                                .child(
                                    v_flex()
                                        .gap(px(2.))
                                        .child(
                                            div()
                                                .text_size(px(12.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(palette.text_primary)
                                                .child("账号一键遮蔽（隐私模式）"),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.))
                                                .text_color(palette.text_muted)
                                                .child(if cfg!(target_os = "macos") {
                                                    "全界面即时脱敏邮箱、头像、备注与日志内嵌邮箱（顶栏眼睛图标 / ⌘⇧M）"
                                                } else {
                                                    "全界面即时脱敏邮箱、头像、备注与日志内嵌邮箱（顶栏眼睛图标 / Ctrl+Shift+M）"
                                                }),
                                        ),
                                )
                                .child(toggle_switch(ws.is_privacy_masked(), palette)),
                        )
                        .child(div().max_w(px(300.)).child(field(
                            "手动切换冷却提示（分钟，0 关闭）",
                            Input::new(&ws.settings_form.switch_cooldown_minutes),
                        ))),
                )
                .child({
                    let this_auto_upd = this.clone();
                    let this_check_upd = this.clone();
                    let this_open_upd = this.clone();
                    let this_reset_feed = this.clone();
                    let this_save_feed = this.clone();
                    let cur_ver = env!("CARGO_PKG_VERSION");
                    let cur_build = crate::core::models::APP_BUILD_ID;
                    let has_new = ws.update_info.as_ref().is_some_and(|u| u.has_update);

                    card_shell()
                        .child(section_header(CatalogIcon::RefreshCw, "软件联网更新"))
                        .child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .flex_wrap()
                                .px(px(12.))
                                .py(px(10.))
                                .rounded_xl()
                                .bg(palette.muted_surface_bg)
                                .border_1()
                                .border_color(palette.border)
                                .items_center()
                                .justify_between()
                                .gap(px(10.))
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
                                                    "当前版本 v{cur_ver} (build {cur_build})"
                                                )),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.))
                                                .text_color(palette.text_muted)
                                                .child(match ws.update_info.as_ref() {
                                                    Some(u) if u.has_update => format!(
                                                        "发现新版本 v{} ({})，支持 SHA-256 验签与原目录平滑升级",
                                                        u.latest_version, u.latest_tag
                                                    ),
                                                    Some(u) => format!(
                                                        "已是最新版本（来源：{}）",
                                                        u.source_label
                                                    ),
                                                    None => "支持 GitHub Releases 与任意自建静态服务器 latest.json 双源更新".into(),
                                                }),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .flex_shrink_0()
                                        .items_center()
                                        .gap(px(7.))
                                        .when(has_new, |el| {
                                            el.child(
                                                div()
                                                    .id("btn-settings-open-update")
                                                    .px(px(11.))
                                                    .py(px(6.))
                                                    .rounded_lg()
                                                    .bg(palette.primary_bg)
                                                    .cursor_pointer()
                                                    .hover(|s| s.opacity(0.9))
                                                    .text_size(px(11.5))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(palette.primary_fg)
                                                    .on_click(move |_, _, cx| {
                                                        let _ = this_open_upd.update(cx, |w, cx| {
                                                            w.open_update_modal(cx);
                                                        });
                                                    })
                                                    .child("查看并升级"),
                                            )
                                        })
                                        .child(
                                            div()
                                                .id("btn-settings-check-update")
                                                .px(px(11.))
                                                .py(px(6.))
                                                .rounded_lg()
                                                .bg(palette.card_solid_bg)
                                                .border_1()
                                                .border_color(palette.border)
                                                .cursor_pointer()
                                                .hover(|s| s.bg(palette.subtle_bg))
                                                .text_size(px(11.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(palette.text_primary)
                                                .on_click(move |_, _, cx| {
                                                    let _ = this_check_upd.update(cx, |w, cx| {
                                                        w.trigger_check_update(true, cx);
                                                    });
                                                })
                                                .child(if ws.update_checking {
                                                    "检查中…"
                                                } else {
                                                    "立即检查更新"
                                                }),
                                        ),
                                ),
                        )
                        .child(
                            setting_row_base("toggle-auto-check-update")
                                .on_click(move |_, _, cx| {
                                    let _ = this_auto_upd.update(cx, |w, cx| {
                                        w.settings.auto_check_update = !w.settings.auto_check_update;
                                        w.send_cmd(BackendCmd::SaveSettings(w.settings.clone()));
                                        cx.notify();
                                    });
                                })
                                .child(
                                    v_flex()
                                        .gap(px(2.))
                                        .child(
                                            div()
                                                .text_size(px(12.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(palette.text_primary)
                                                .child("启动时自动静默检查更新"),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.))
                                                .text_color(palette.text_muted)
                                                .child("启动 15 秒后在后台检测，仅在发现新版本时于顶栏轻提示"),
                                        ),
                                )
                                .child(toggle_switch(ws.settings.auto_check_update, palette)),
                        )
                        .child(
                            v_flex()
                                .w_full()
                                .min_w_0()
                                .gap(px(6.))
                                .child(field(
                                    "更新源地址（默认 GitHub Releases，或填自建服务器 https://域名/latest.json）",
                                    Input::new(&ws.settings_form.update_feed_url),
                                ))
                                .child(
                                    h_flex()
                                        .w_full()
                                        .items_center()
                                        .justify_end()
                                        .gap(px(7.))
                                        .child(
                                            div()
                                                .id("btn-reset-update-feed")
                                                .px(px(10.))
                                                .py(px(5.))
                                                .rounded_lg()
                                                .bg(palette.card_solid_bg)
                                                .border_1()
                                                .border_color(palette.border)
                                                .cursor_pointer()
                                                .hover(|s| s.bg(palette.subtle_bg))
                                                .text_size(px(11.))
                                                .text_color(palette.text_secondary)
                                                .on_click(move |_, window, cx| {
                                                    let _ = this_reset_feed.update(cx, |w, cx| {
                                                        let def = crate::core::models::DEFAULT_UPDATE_FEED_URL.to_string();
                                                        w.settings.update_feed_url = def.clone();
                                                        w.settings_form.update_feed_url.update(cx, |st, cx| {
                                                            st.set_value(def, window, cx);
                                                        });
                                                        w.send_cmd(BackendCmd::SaveSettings(w.settings.clone()));
                                                        w.set_toast(ToastKind::Ok, "已恢复默认 GitHub 更新源");
                                                        cx.notify();
                                                    });
                                                })
                                                .child("恢复默认 GitHub"),
                                        )
                                        .child(
                                            div()
                                                .id("btn-save-update-feed")
                                                .px(px(10.))
                                                .py(px(5.))
                                                .rounded_lg()
                                                .bg(palette.primary_bg)
                                                .cursor_pointer()
                                                .hover(|s| s.opacity(0.9))
                                                .text_size(px(11.))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(palette.primary_fg)
                                                .on_click(move |_, _, cx| {
                                                    let _ = this_save_feed.update(cx, |w, cx| {
                                                        w.submit_settings(cx);
                                                    });
                                                })
                                                .child("保存更新源"),
                                        ),
                                ),
                        )
                        .child({
                            let cur_mirror = crate::core::updater::normalize_github_mirror_setting(
                                &ws.settings.github_download_mirror,
                            );
                            let presets: Vec<(&str, &str, &str)> = vec![
                                ("mirror-auto", "自动（直连优先 · 慢/败切镜像）", ""),
                                ("mirror-ghfast", "ghfast.top", "https://ghfast.top/"),
                                ("mirror-ghproxy", "gh-proxy.com", "https://gh-proxy.com/"),
                                ("mirror-hk", "hk.gh-proxy.com", "https://hk.gh-proxy.com/"),
                                ("mirror-direct", "仅官方原站", crate::core::models::GITHUB_MIRROR_MODE_DIRECT),
                            ];
                            let this_save_mirror = this.clone();
                            let mut preset_row = h_flex()
                                .w_full()
                                .min_w_0()
                                .flex_wrap()
                                .items_center()
                                .gap(px(6.));
                            for (id_s, label, val) in presets {
                                let active = cur_mirror.eq_ignore_ascii_case(val);
                                let this_pick = this.clone();
                                let val_owned = val.to_string();
                                preset_row = preset_row.child(
                                    div()
                                        .id(id_s)
                                        .px(px(9.))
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
                                        .text_size(px(11.))
                                        .font_weight(if active {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .text_color(if active {
                                            palette.primary_fg
                                        } else {
                                            palette.text_secondary
                                        })
                                        .on_click(move |_, window, cx| {
                                            let _ = this_pick.update(cx, |w, cx| {
                                                w.set_github_download_mirror(&val_owned, window, cx);
                                            });
                                        })
                                        .child(label),
                                );
                            }
                            v_flex()
                                .w_full()
                                .min_w_0()
                                .gap(px(6.))
                                .pt(px(6.))
                                .border_t_1()
                                .border_color(palette.border)
                                .child(
                                    v_flex()
                                        .gap(px(2.))
                                        .child(
                                            div()
                                                .text_size(px(12.))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(palette.text_primary)
                                                .child("GitHub 下载镜像加速（软件更新 / 隔离浏览器 / 内核 / 桥接通用）"),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.))
                                                .text_color(palette.text_muted)
                                                .child("默认先直连官方原站，若失败、超时或持续低于 150 KB/s 自动切换镜像；也可手动固定镜像或填自建反代前缀"),
                                        ),
                                )
                                .child(preset_row)
                                .child(
                                    h_flex()
                                        .w_full()
                                        .min_w_0()
                                        .items_center()
                                        .gap(px(7.))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .child(Input::new(&ws.settings_form.github_download_mirror)),
                                        )
                                        .child(
                                            div()
                                                .id("btn-save-github-mirror")
                                                .flex_shrink_0()
                                                .px(px(10.))
                                                .py(px(6.))
                                                .rounded_lg()
                                                .bg(palette.card_solid_bg)
                                                .border_1()
                                                .border_color(palette.border)
                                                .cursor_pointer()
                                                .hover(|s| s.bg(palette.subtle_bg))
                                                .text_size(px(11.))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(palette.text_primary)
                                                .on_click(move |_, _, cx| {
                                                    let _ = this_save_mirror.update(cx, |w, cx| {
                                                        w.submit_settings(cx);
                                                        w.set_toast(
                                                            ToastKind::Ok,
                                                            format!(
                                                                "已保存下载镜像：{}",
                                                                crate::core::updater::github_mirror_display_label(
                                                                    &w.settings.github_download_mirror
                                                                )
                                                            ),
                                                        );
                                                    });
                                                })
                                                .child("保存镜像"),
                                        ),
                                )
                        })
                })
                .into_any_element()
        }
        SettingsSection::Proxy => {
            let this_toggle_egress = this.clone();
            let this_clear_hop = this.clone();
            let this_detect_env_hop = this.clone();
            let this_force_h1 = this.clone();
            let egress_enabled = ws.settings.proxy_egress_enabled;
            let fallback_label = ws.egress_fallback_label();

            let mut hop_bar = h_flex().w_full().flex_wrap().items_center().gap(px(6.));
            hop_bar = hop_bar.child(
                div()
                    .text_size(px(11.))
                    .text_color(palette.text_muted)
                    .child("快速选择："),
            );
            hop_bar = hop_bar.child(
                div()
                    .id("hop-quick-direct")
                    .px(px(8.))
                    .py(px(3.))
                    .rounded_md()
                    .bg(if ws.settings.default_local_hop.trim().is_empty() {
                        palette.ok_tint
                    } else {
                        palette.subtle_bg
                    })
                    .border_1()
                    .border_color(palette.border)
                    .cursor_pointer()
                    .text_size(px(11.))
                    .text_color(if ws.settings.default_local_hop.trim().is_empty() {
                        palette.status_ok
                    } else {
                        palette.text_secondary
                    })
                    .on_click(move |_, _, cx| {
                        let _ = this_clear_hop.update(cx, |w, cx| {
                            w.settings.default_local_hop.clear();
                            w.send_cmd(BackendCmd::SaveSettings(w.settings.clone()));
                            cx.notify();
                        });
                    })
                    .child("直连"),
            );
            for (idx, cand) in ws.detected_local_hops.iter().enumerate() {
                let addr = cand.addr.clone();
                let active = ws.settings.default_local_hop.trim() == addr;
                let this_pick = this.clone();
                hop_bar = hop_bar.child(
                    div()
                        .id(("hop-quick-cand", idx))
                        .px(px(8.))
                        .py(px(3.))
                        .rounded_md()
                        .bg(if active {
                            palette.indigo_tint
                        } else {
                            palette.subtle_bg
                        })
                        .border_1()
                        .border_color(palette.border)
                        .cursor_pointer()
                        .text_size(px(11.))
                        .text_color(if active {
                            palette.accent_indigo
                        } else {
                            palette.text_secondary
                        })
                        .on_click(move |_, _, cx| {
                            let chosen = addr.clone();
                            let _ = this_pick.update(cx, |w, cx| {
                                w.settings.default_local_hop = chosen;
                                w.send_cmd(BackendCmd::SaveSettings(w.settings.clone()));
                                cx.notify();
                            });
                        })
                        .child(format!("{} · {}", cand.addr, cand.label)),
                );
            }
            hop_bar = hop_bar.child(
                div()
                    .id("hop-redetect")
                    .px(px(8.))
                    .py(px(3.))
                    .rounded_md()
                    .bg(palette.subtle_bg)
                    .border_1()
                    .border_color(palette.border)
                    .cursor_pointer()
                    .text_size(px(11.))
                    .text_color(palette.text_muted)
                    .hover(|s| s.text_color(palette.text_primary))
                    .on_click(move |_, _, cx| {
                        let _ = this_detect_env_hop.update(cx, |w, _| {
                            w.send_cmd(BackendCmd::DetectEnvironment);
                        });
                    })
                    .child("探测端口"),
            );

            v_flex()
                .w_full()
                .gap(px(14.))
                .child(
                    card_shell()
                        .child(section_header(CatalogIcon::Waypoints, "代理出口与前置跳板"))
                        .child(
                            setting_row_base("toggle-proxy-egress")
                                .on_click(move |_, _, cx| {
                                    let _ = this_toggle_egress.update(cx, |w, cx| {
                                        let next = !w.settings.proxy_egress_enabled;
                                        w.toggle_proxy_egress(next, cx);
                                    });
                                })
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap(px(2.))
                                        .child(
                                            div()
                                                .text_size(px(12.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(palette.text_primary)
                                                .child("启用账号代理出口（:109XX 独立节点桥接）"),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.))
                                                .text_color(palette.text_muted)
                                                .child(if egress_enabled {
                                                    "已开启：账号流量经各自绑定的独立代理出口转发；若本机已有 Clash 链式代理，可关闭以去掉多余代理层".to_string()
                                                } else {
                                                    format!(
                                                        "已关闭：已清理所有节点桥接，当前统一走 {fallback_label} 并保留现存出站分流设置（节点配置已保留）"
                                                    )
                                                }),
                                        ),
                                )
                                .child(toggle_switch(egress_enabled, palette)),
                        )
                        .child(field(
                            "默认前置跳板（留空直连）",
                            Input::new(&ws.settings_form.default_local_hop),
                        ))
                        .child(hop_bar)
                        .child(
                            h_flex()
                                .w_full()
                                .gap(px(12.))
                                .items_end()
                                .child(div().w(px(220.)).child(field(
                                    "动态路由端口",
                                    Input::new(&ws.settings_form.ide_router_port),
                                )))
                                .child(
                                    div().flex_1().child(
                                        setting_row_base("toggle-ide-force-http1")
                                            .on_click(move |_, _, cx| {
                                                let _ = this_force_h1.update(cx, |w, cx| {
                                                    w.settings.ide_force_http1 =
                                                        !w.settings.ide_force_http1;
                                                    w.send_cmd(BackendCmd::SaveSettings(
                                                        w.settings.clone(),
                                                    ));
                                                    cx.notify();
                                                });
                                            })
                                            .child(
                                                v_flex()
                                                    .gap(px(2.))
                                                    .child(
                                                        div()
                                                            .text_size(px(12.5))
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(palette.text_primary)
                                                            .child("强制 HTTP/1.1"),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(px(11.))
                                                            .text_color(palette.text_muted)
                                                            .child("减少代理下流式 EOF 断流"),
                                                    ),
                                            )
                                            .child(toggle_switch(
                                                ws.settings.ide_force_http1,
                                                palette,
                                            )),
                                    ),
                                ),
                        ),
                )
                .child(
                    card_shell()
                        .child(section_header(
                            CatalogIcon::SlidersHorizontal,
                            "台账与控制面协议",
                        ))
                        .child(field(
                            "外部代理台账路径（可选）",
                            Input::new(&ws.settings_form.browser_registry_path),
                        ))
                        .child(
                            h_flex()
                                .w_full()
                                .gap(px(12.))
                                .child(div().flex_1().child(field(
                                    "Hub User-Agent 版本",
                                    Input::new(&ws.settings_form.hub_version),
                                )))
                                .child(div().flex_1().child(field(
                                    "Hub CL 编号",
                                    Input::new(&ws.settings_form.hub_cl),
                                ))),
                        ),
                )
                .into_any_element()
        }
        SettingsSection::Browser => {
            let this_sync_profiles = this.clone();
            let this_install_camoufox = this.clone();
            let this_pick_camoufox = this.clone();
            let bound_profiles_cnt = ws
                .accounts
                .iter()
                .filter(|a| {
                    a.browser_profile_dir
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|p| std::path::Path::new(p).is_dir())
                        .unwrap_or(false)
                })
                .count();
            let total_accounts_cnt = ws.accounts.len();

            card_shell()
                .child(section_header(CatalogIcon::Globe, "隔离浏览器（Camoufox）"))
                .child(
                    h_flex()
                        .w_full()
                        .px(px(12.))
                        .py(px(10.))
                        .rounded_xl()
                        .bg(palette.muted_surface_bg)
                        .border_1()
                        .border_color(palette.border)
                        .items_center()
                        .justify_between()
                        .gap(px(10.))
                        .child(
                            v_flex()
                                .min_w_0()
                                .flex_1()
                                .gap(px(2.))
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap(px(7.))
                                        .child(status_dot(
                                            if ws.camoufox.available {
                                                palette.status_ok
                                            } else {
                                                palette.status_warn
                                            },
                                            ws.camoufox.available,
                                            7.,
                                        ))
                                        .child(
                                            div()
                                                .text_size(px(12.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(palette.text_primary)
                                                .child(if ws.camoufox.available {
                                                    format!(
                                                        "Camoufox 已就绪{}",
                                                        ws.camoufox
                                                            .version
                                                            .as_deref()
                                                            .map(|v| format!(" · {v}"))
                                                            .unwrap_or_default()
                                                    )
                                                } else {
                                                    "未安装 Camoufox".into()
                                                }),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(palette.text_muted)
                                        .truncate()
                                        .child(format!(
                                            "已绑定 {bound_profiles_cnt}/{total_accounts_cnt}{}",
                                            ws.camoufox
                                                .executable
                                                .as_deref()
                                                .map(|p| format!(" · {p}"))
                                                .unwrap_or_default()
                                        )),
                                ),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .gap(px(6.))
                                .when(!ws.settings.browser_registry_path.trim().is_empty(), |el| {
                                    el.child(
                                        h_flex()
                                            .id("btn-sync-browser-profiles")
                                            .items_center()
                                            .gap(px(5.))
                                            .px(px(10.))
                                            .py(px(6.))
                                            .rounded_lg()
                                            .bg(palette.subtle_bg)
                                            .border_1()
                                            .border_color(palette.border)
                                            .cursor_pointer()
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(palette.text_secondary)
                                            .on_click(move |_, _, cx| {
                                                let _ = this_sync_profiles.update(cx, |w, _| {
                                                    w.send_cmd(BackendCmd::SyncBrowserProfiles);
                                                });
                                            })
                                            .child(lucide_icon(
                                                CatalogIcon::FolderInput,
                                                12.,
                                                palette.text_secondary,
                                            ))
                                            .child("认领 Profile"),
                                    )
                                })
                                .child({
                                    let installing = ws.camoufox_install.is_some();
                                    h_flex()
                                        .id("btn-install-camoufox")
                                        .items_center()
                                        .gap(px(5.))
                                        .px(px(11.))
                                        .py(px(6.))
                                        .rounded_lg()
                                        .bg(if ws.camoufox.available && !installing {
                                            gpui_kit::Background::from(palette.subtle_bg)
                                        } else {
                                            palette.brand_gradient()
                                        })
                                        .border_1()
                                        .border_color(if ws.camoufox.available && !installing {
                                            palette.border
                                        } else {
                                            palette.accent_indigo
                                        })
                                        .cursor(if installing {
                                            CursorStyle::Arrow
                                        } else {
                                            CursorStyle::PointingHand
                                        })
                                        .opacity(if installing { 0.7 } else { 1.0 })
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(if ws.camoufox.available && !installing {
                                            palette.text_secondary
                                        } else {
                                            palette.primary_fg
                                        })
                                        .on_click(move |_, _, cx| {
                                            if installing {
                                                return;
                                            }
                                            let _ = this_install_camoufox.update(cx, |w, _| {
                                                w.send_cmd(BackendCmd::InstallCamoufox { proxy_addr: None });
                                            });
                                        })
                                        .child(lucide_icon(
                                            CatalogIcon::Globe,
                                            12.,
                                            if ws.camoufox.available && !installing {
                                                palette.text_secondary
                                            } else {
                                                palette.primary_fg
                                            },
                                        ))
                                        .child(if installing {
                                            "安装中…"
                                        } else if ws.camoufox.available {
                                            "更新内核"
                                        } else {
                                            "在线安装"
                                        })
                                }),
                        ),
                )
                .when_some(ws.camoufox_install.clone(), |el, prog| {
                    let pct = prog
                        .total_bytes
                        .filter(|&t| t > 0)
                        .map(|t| {
                            ((prog.downloaded_bytes as f64 / t as f64) * 100.0).clamp(0.0, 100.0)
                        })
                        .unwrap_or(0.0);
                    let detail = if let Some(total) = prog.total_bytes.filter(|&t| t > 0) {
                        format!(
                            "{} · {:.0}% ({:.1} / {:.1} MB)",
                            prog.stage,
                            pct,
                            prog.downloaded_bytes as f64 / 1_048_576.0,
                            total as f64 / 1_048_576.0
                        )
                    } else {
                        prog.stage.clone()
                    };
                    el.child(
                        v_flex()
                            .w_full()
                            .gap(px(5.))
                            .px(px(12.))
                            .py(px(8.))
                            .rounded_lg()
                            .bg(palette.indigo_tint)
                            .border_1()
                            .border_color(palette.border)
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_primary)
                                    .child(detail),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .h(px(5.))
                                    .rounded_full()
                                    .bg(palette.subtle_bg)
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .h_full()
                                            .w(relative((pct as f32 / 100.0).max(0.04)))
                                            .rounded_full()
                                            .bg(palette.status_ok),
                                    ),
                            ),
                    )
                })
                .child(
                    h_flex()
                        .w_full()
                        .gap(px(12.))
                        .items_end()
                        .child(
                            h_flex()
                                .flex_1()
                                .gap(px(6.))
                                .items_end()
                                .child(div().flex_1().child(field(
                                    "Camoufox 路径",
                                    Input::new(&ws.settings_form.camoufox_executable),
                                )))
                                .child(
                                    div()
                                        .id("btn-browse-camoufox")
                                        .px(px(10.))
                                        .py(px(7.))
                                        .rounded_lg()
                                        .bg(palette.subtle_bg)
                                        .border_1()
                                        .border_color(palette.border)
                                        .cursor_pointer()
                                        .hover(|s| s.bg(palette.card_bg))
                                        .text_size(px(11.5))
                                        .text_color(palette.text_secondary)
                                        .on_click(move |_, _, cx| {
                                            let _ = this_pick_camoufox.update(cx, |w, _| {
                                                w.send_cmd(BackendCmd::PickExecutablePath {
                                                    target: "camoufox".into(),
                                                });
                                            });
                                        })
                                        .child("浏览…"),
                                ),
                        )
                        .child(div().flex_1().child(field(
                            "Profile 存储目录",
                            Input::new(&ws.settings_form.browser_profiles_dir),
                        ))),
                )
                .into_any_element()
        }
        SettingsSection::Sync => {
            let busy = ws.bundle_busy;
            let with_profiles = ws.bundle_export_with_profiles;
            let replace_mode = ws.bundle_import_replace;
            let sync_hop = ws.bundle_import_sync_hop;
            let this_prof = this.clone();
            let this_exp = this.clone();
            let this_mode_merge = this.clone();
            let this_mode_rep = this.clone();
            let this_hop = this.clone();
            let this_imp = this.clone();

            v_flex()
                .w_full()
                .gap(px(14.))
                .child(
                    card_shell()
                        .child(section_header(
                            CatalogIcon::Download,
                            "导出跨端加密同步包 (.agybundle)",
                        ))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(palette.text_muted)
                                .child(format!(
                                    "使用 PBKDF2-HMAC-SHA256 + AES-256-GCM 端到端加密，可将当前 {} 个代理、{} 个账号凭据、设备指纹与接力顺位无缝迁移至 macOS / Linux 无头端或其他 Windows 主机。",
                                    ws.proxies.len(),
                                    ws.accounts.len()
                                )),
                        )
                        .child(field(
                            "加密口令",
                            Input::new(&ws.bundle_export_pass_input).mask_toggle(),
                        ))
                        .child(
                            setting_row_base("toggle-bundle-with-profiles")
                                .on_click(move |_, _, cx| {
                                    let _ = this_prof.update(cx, |w, cx| {
                                        w.bundle_export_with_profiles =
                                            !w.bundle_export_with_profiles;
                                        cx.notify();
                                    });
                                })
                                .child(
                                    v_flex()
                                        .gap(px(2.))
                                        .child(
                                            div()
                                                .text_size(px(12.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(palette.text_primary)
                                                .child("附带 Camoufox 浏览器登录态"),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.))
                                                .text_color(palette.text_muted)
                                                .child("迁移到 Linux 无头 VPS / 平板时建议保持关闭，体积更小（约几十 KB）"),
                                        ),
                                )
                                .child(toggle_switch(with_profiles, palette)),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .justify_end()
                                .child(
                                    h_flex()
                                        .id("btn-export-sync-bundle")
                                        .test_support()
                                        .items_center()
                                        .gap(px(6.))
                                        .px(px(14.))
                                        .py(px(7.5))
                                        .rounded_lg()
                                        .bg(palette.brand_gradient())
                                        .shadow(palette.button_shadow())
                                        .cursor(if busy {
                                            CursorStyle::Arrow
                                        } else {
                                            CursorStyle::PointingHand
                                        })
                                        .opacity(if busy { 0.55 } else { 1.0 })
                                        .text_size(px(12.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette.primary_fg)
                                        .on_click(move |_, _, cx| {
                                            if busy {
                                                return;
                                            }
                                            let _ = this_exp.update(cx, |w, cx| {
                                                let pass = w
                                                    .bundle_export_pass_input
                                                    .read(cx)
                                                    .value()
                                                    .trim()
                                                    .to_string();
                                                if pass.chars().count() < 4 {
                                                    w.set_toast(
                                                        ToastKind::Err,
                                                        "请先输入至少 4 位加密口令",
                                                    );
                                                    cx.notify();
                                                    return;
                                                }
                                                w.bundle_busy = true;
                                                let with_bp = w.bundle_export_with_profiles;
                                                w.send_cmd(BackendCmd::ExportSyncBundle {
                                                    passphrase: pass,
                                                    with_browser_profiles: with_bp,
                                                });
                                                cx.notify();
                                            });
                                        })
                                        .child(lucide_icon(
                                            CatalogIcon::Download,
                                            13.,
                                            palette.primary_fg,
                                        ))
                                        .child(if busy {
                                            "处理中…"
                                        } else {
                                            "加密导出 .agybundle"
                                        }),
                                ),
                        ),
                )
                .child(
                    card_shell()
                        .child(section_header(
                            CatalogIcon::FolderInput,
                            "导入跨端加密同步包 (.agybundle)",
                        ))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(palette.text_muted)
                                .child("解密后自动以本机原生密钥重新加密落盘；跨系统导入默认保留本机前置跳板，不会误串其他设备的本地代理端口。"),
                        )
                        .child(field(
                            "解密口令",
                            Input::new(&ws.bundle_import_pass_input).mask_toggle(),
                        ))
                        .child(
                            h_flex()
                                .w_full()
                                .px(px(12.))
                                .py(px(9.))
                                .rounded_xl()
                                .bg(palette.muted_surface_bg)
                                .border_1()
                                .border_color(palette.border)
                                .items_center()
                                .justify_between()
                                .gap(px(10.))
                                .child(
                                    v_flex()
                                        .gap(px(2.))
                                        .child(
                                            div()
                                                .text_size(px(12.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(palette.text_primary)
                                                .child("导入模式"),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.))
                                                .text_color(palette.text_muted)
                                                .child("智能合并按邮箱与出口地址去重更新；覆盖替换将清空本机现有号池"),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .flex_shrink_0()
                                        .p(px(3.))
                                        .gap(px(2.))
                                        .rounded_lg()
                                        .bg(palette.subtle_bg)
                                        .border_1()
                                        .border_color(palette.border)
                                        .child(
                                            div()
                                                .id("bundle-mode-merge")
                                                .px(px(10.))
                                                .py(px(4.))
                                                .rounded_md()
                                                .bg(if !replace_mode {
                                                    palette.card_solid_bg
                                                } else {
                                                    Hsla::transparent_black()
                                                })
                                                .cursor_pointer()
                                                .text_size(px(11.5))
                                                .font_weight(if !replace_mode {
                                                    FontWeight::SEMIBOLD
                                                } else {
                                                    FontWeight::NORMAL
                                                })
                                                .text_color(if !replace_mode {
                                                    palette.text_primary
                                                } else {
                                                    palette.text_secondary
                                                })
                                                .on_click(move |_, _, cx| {
                                                    let _ = this_mode_merge.update(cx, |w, cx| {
                                                        w.bundle_import_replace = false;
                                                        cx.notify();
                                                    });
                                                })
                                                .child("智能合并"),
                                        )
                                        .child(
                                            div()
                                                .id("bundle-mode-replace")
                                                .px(px(10.))
                                                .py(px(4.))
                                                .rounded_md()
                                                .bg(if replace_mode {
                                                    palette.err_tint
                                                } else {
                                                    Hsla::transparent_black()
                                                })
                                                .cursor_pointer()
                                                .text_size(px(11.5))
                                                .font_weight(if replace_mode {
                                                    FontWeight::SEMIBOLD
                                                } else {
                                                    FontWeight::NORMAL
                                                })
                                                .text_color(if replace_mode {
                                                    palette.status_err
                                                } else {
                                                    palette.text_secondary
                                                })
                                                .on_click(move |_, _, cx| {
                                                    let _ = this_mode_rep.update(cx, |w, cx| {
                                                        w.bundle_import_replace = true;
                                                        cx.notify();
                                                    });
                                                })
                                                .child("覆盖替换"),
                                        ),
                                ),
                        )
                        .child(
                            setting_row_base("toggle-bundle-sync-hop")
                                .on_click(move |_, _, cx| {
                                    let _ = this_hop.update(cx, |w, cx| {
                                        w.bundle_import_sync_hop = !w.bundle_import_sync_hop;
                                        cx.notify();
                                    });
                                })
                                .child(
                                    v_flex()
                                        .gap(px(2.))
                                        .child(
                                            div()
                                                .text_size(px(12.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(palette.text_primary)
                                                .child("同步来源端前置代理跳板"),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.))
                                                .text_color(palette.text_muted)
                                                .child("仅同系统完全镜像迁移时建议开启，默认关闭以保留本机前置代理设置"),
                                        ),
                                )
                                .child(toggle_switch(sync_hop, palette)),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .justify_end()
                                .child(
                                    h_flex()
                                        .id("btn-import-sync-bundle")
                                        .test_support()
                                        .items_center()
                                        .gap(px(6.))
                                        .px(px(14.))
                                        .py(px(7.5))
                                        .rounded_lg()
                                        .border_1()
                                        .border_color(if replace_mode {
                                            palette.status_err.opacity(0.55)
                                        } else {
                                            palette.border_strong
                                        })
                                        .bg(if replace_mode {
                                            palette.err_tint
                                        } else {
                                            palette.card_solid_bg
                                        })
                                        .hover(|s| {
                                            s.bg(if replace_mode {
                                                palette.err_tint
                                            } else {
                                                palette.subtle_bg
                                            })
                                        })
                                        .cursor(if busy {
                                            CursorStyle::Arrow
                                        } else {
                                            CursorStyle::PointingHand
                                        })
                                        .opacity(if busy { 0.55 } else { 1.0 })
                                        .text_size(px(12.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(if replace_mode {
                                            palette.status_err
                                        } else {
                                            palette.text_primary
                                        })
                                        .on_click(move |_, _, cx| {
                                            if busy {
                                                return;
                                            }
                                            let _ = this_imp.update(cx, |w, cx| {
                                                let pass = w
                                                    .bundle_import_pass_input
                                                    .read(cx)
                                                    .value()
                                                    .trim()
                                                    .to_string();
                                                if pass.chars().count() < 4 {
                                                    w.set_toast(
                                                        ToastKind::Err,
                                                        "请先输入同步包解密口令（至少 4 位）",
                                                    );
                                                    cx.notify();
                                                    return;
                                                }
                                                w.bundle_busy = true;
                                                let rep = w.bundle_import_replace;
                                                let sh = w.bundle_import_sync_hop;
                                                w.send_cmd(BackendCmd::ImportSyncBundle {
                                                    passphrase: pass,
                                                    replace: rep,
                                                    sync_local_hop: sh,
                                                });
                                                cx.notify();
                                            });
                                        })
                                        .child(lucide_icon(
                                            CatalogIcon::FolderInput,
                                            13.,
                                            if replace_mode {
                                                palette.status_err
                                            } else {
                                                palette.text_primary
                                            },
                                        ))
                                        .child(if busy {
                                            "处理中…"
                                        } else {
                                            "选择 .agybundle 导入"
                                        }),
                                ),
                        ),
                )
                .into_any_element()
        }
        SettingsSection::Security => {
            let this_restore = this.clone();
            let restore_armed = ws.is_confirm_armed("restore-baseline");
            card_shell()
                .child(section_header(CatalogIcon::ShieldCheck, "安全与基线恢复"))
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap(px(12.))
                        .child(
                            v_flex()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(palette.text_primary)
                                        .child("原机基线回滚"),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(palette.text_muted)
                                        .child("恢复首次接管前的原始凭据与设备指纹"),
                                ),
                        )
                        .child(
                            h_flex()
                                .id("btn-restore-baseline")
                                .items_center()
                                .gap(px(5.))
                                .px(px(12.))
                                .py(px(6.5))
                                .rounded_lg()
                                .border_1()
                                .border_color(if restore_armed {
                                    palette.status_err
                                } else {
                                    palette.status_warn
                                })
                                .bg(if restore_armed {
                                    palette.err_tint
                                } else {
                                    palette.warn_tint
                                })
                                .cursor_pointer()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if restore_armed {
                                    palette.status_err
                                } else {
                                    palette.status_warn
                                })
                                .on_click(move |_, _, cx| {
                                    let _ = this_restore.update(cx, |w, cx| {
                                        if w.arm_or_confirm(
                                            "restore-baseline",
                                            "高危操作：5 秒内再次点击确认回滚原机凭据与设备指纹",
                                            cx,
                                        ) {
                                            w.send_cmd(BackendCmd::RestoreBaseline);
                                        }
                                    });
                                })
                                .child(lucide_icon(
                                    CatalogIcon::RotateCcw,
                                    12.5,
                                    if restore_armed {
                                        palette.status_err
                                    } else {
                                        palette.status_warn
                                    },
                                ))
                                .child(if restore_armed {
                                    "确认回滚基线?"
                                } else {
                                    "回滚原机基线"
                                }),
                        ),
                )
                .into_any_element()
        }
    };

    v_flex()
        .size_full()
        .min_h_0()
        .gap(px(14.))
        .child(
            h_flex()
                .w_full()
                .justify_between()
                .items_center()
                .child(
                    div()
                        .text_size(px(16.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(palette.text_primary)
                        .child("设置"),
                )
                .child(
                    h_flex()
                        .id("btn-save-settings")
                        .test_support()
                        .items_center()
                        .gap(px(6.))
                        .px(px(15.))
                        .py(px(7.5))
                        .rounded_lg()
                        .bg(palette.brand_gradient())
                        .shadow(palette.button_shadow())
                        .cursor_pointer()
                        .text_size(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.primary_fg)
                        .on_click(move |_, _, cx| {
                            let _ = this_save.update(cx, |w, cx| w.submit_settings(cx));
                        })
                        .child(lucide_icon(CatalogIcon::Check, 13., palette.primary_fg))
                        .child("保存设置"),
                ),
        )
        .child(
            h_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .gap(px(16.))
                .items_start()
                .child(nav_rail)
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "settings-detail-scroll-{:?}",
                            ws.settings_section
                        )))
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .overflow_y_scroll()
                        .pr(px(4.))
                        .pb(px(16.))
                        .child(detail_panel),
                ),
        )
}
