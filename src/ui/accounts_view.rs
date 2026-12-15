use gpui_kit::StatefulInteractiveElement as _;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::core::models::{AccountRecord, BridgeMode, SwitchTarget};
use crate::daemon::BackendCmd;
use crate::ui::assets::{CatalogIcon, lucide_icon};
use crate::ui::palette::Palette;
use crate::ui::widgets::{
    account_avatar_masked, account_avatar_styled_masked, extract_cpa_quota_groups,
    extract_w_5h_summary, format_last_used, pill_track, quota_summary_badge,
    render_cpa_quota_panel, section_card, section_title, status_dot, tier_badge, toggle_switch,
};
use crate::ui::workspace::{
    AccountFilterMenu, AccountModelFilter, AccountStatusFilter, AccountTierFilter,
    AccountViewMode, AccountsSubTab, Workspace,
};

pub fn render(
    ws: &Workspace,
    this: &Entity<Workspace>,
    palette: &Palette,
) -> impl IntoElement {
    let this_sub_list = this.clone();
    let this_sub_relay = this.clone();
    let in_auto_relay = ws.accounts_sub_tab == AccountsSubTab::AutoRelay;
    let sub_track = pill_track(palette)
        .child(
            div()
                .id("sub-acc-list")
                .px(px(12.))
                .py(px(4.5))
                .rounded_md()
                .bg(if !in_auto_relay {
                    palette.card_solid_bg
                } else {
                    Hsla::transparent_black()
                })
                .when(!in_auto_relay, |el| el.shadow(palette.nav_active_shadow()))
                .cursor_pointer()
                .text_size(px(12.))
                .font_weight(if !in_auto_relay {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(if !in_auto_relay {
                    palette.text_primary
                } else {
                    palette.text_muted
                })
                .on_click(move |_, _, cx| {
                    let _ = this_sub_list.update(cx, |w, cx| {
                        w.accounts_sub_tab = AccountsSubTab::List;
                        cx.notify();
                    });
                })
                .child("账号列表"),
        )
        .child(
            div()
                .id("sub-acc-autorelay")
                .px(px(12.))
                .py(px(4.5))
                .rounded_md()
                .bg(if in_auto_relay {
                    palette.card_solid_bg
                } else {
                    Hsla::transparent_black()
                })
                .when(in_auto_relay, |el| el.shadow(palette.nav_active_shadow()))
                .cursor_pointer()
                .text_size(px(12.))
                .font_weight(if in_auto_relay {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(if in_auto_relay {
                    palette.text_primary
                } else {
                    palette.text_muted
                })
                .on_click(move |_, _, cx| {
                    let _ = this_sub_relay.update(cx, |w, cx| {
                        w.accounts_sub_tab = AccountsSubTab::AutoRelay;
                        cx.notify();
                    });
                })
                .child("自动接力与巡检"),
        );

    if in_auto_relay {
        return v_flex()
            .size_full()
            .min_h_0()
            .gap(px(10.))
            .child(h_flex().w_full().flex_shrink_0().items_center().child(sub_track))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(render_auto_relay_view(ws, this, palette)),
            );
    }

    let filtered = ws.filtered_accounts();
    let this_grid = this.clone();
    let this_table = this.clone();
    let this_import = this.clone();
    let this_batch_import = this.clone();
    let this_batch_export = this.clone();
    let this_relay_order = this.clone();
    let this_refresh_all = this.clone();
    let ordered_count = ws
        .settings
        .auto_switch_order
        .iter()
        .filter(|id| ws.accounts.iter().any(|a| &a.id == *id))
        .count();

    let count_all = ws.accounts.len();

    let header = h_flex()
        .w_full()
        .mb(px(12.))
        .items_center()
        .justify_between()
        .gap(px(12.))
        .child(
            h_flex()
                .items_center()
                .gap(px(10.))
                .child(sub_track)
                .child(
                    div()
                        .px(px(8.))
                        .py(px(2.5))
                        .rounded_full()
                        .bg(palette.subtle_bg)
                        .text_size(px(11.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.text_muted)
                        .child(format!("{} / {}", filtered.len(), count_all)),
                )
                .child(
                    // 网格 / 表格 视图切换分段胶囊（紧贴左侧标题旁）
                    h_flex()
                        .p(px(3.))
                        .rounded_lg()
                        .bg(palette.subtle_bg)
                        .border_1()
                        .border_color(palette.border)
                        .gap(px(2.))
                        .child(
                            h_flex()
                                .id("btn-view-grid")
                                .items_center()
                                .gap(px(4.))
                                .px(px(8.))
                                .py(px(4.))
                                .rounded_md()
                                .cursor_pointer()
                                .bg(if ws.account_view_mode == AccountViewMode::Grid {
                                    palette.card_solid_bg
                                } else {
                                    Hsla::transparent_black()
                                })
                                .text_size(px(11.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if ws.account_view_mode == AccountViewMode::Grid {
                                    palette.text_primary
                                } else {
                                    palette.text_muted
                                })
                                .on_click(move |_, _, cx| {
                                    let _ = this_grid.update(cx, |w, cx| {
                                        w.account_view_mode = AccountViewMode::Grid;
                                        cx.notify();
                                    });
                                })
                                .child(lucide_icon(
                                    CatalogIcon::LayoutGrid,
                                    12.,
                                    if ws.account_view_mode == AccountViewMode::Grid {
                                        palette.accent_indigo
                                    } else {
                                        palette.text_muted
                                    },
                                ))
                                .child("卡片"),
                        )
                        .child(
                            h_flex()
                                .id("btn-view-table")
                                .items_center()
                                .gap(px(4.))
                                .px(px(8.))
                                .py(px(4.))
                                .rounded_md()
                                .cursor_pointer()
                                .bg(if ws.account_view_mode == AccountViewMode::Table {
                                    palette.card_solid_bg
                                } else {
                                    Hsla::transparent_black()
                                })
                                .text_size(px(11.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if ws.account_view_mode == AccountViewMode::Table {
                                    palette.text_primary
                                } else {
                                    palette.text_muted
                                })
                                .on_click(move |_, _, cx| {
                                    let _ = this_table.update(cx, |w, cx| {
                                        w.account_view_mode = AccountViewMode::Table;
                                        cx.notify();
                                    });
                                })
                                .child(lucide_icon(
                                    CatalogIcon::List,
                                    12.,
                                    if ws.account_view_mode == AccountViewMode::Table {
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
                .flex_wrap()
                .justify_end()
                .items_center()
                .gap(px(8.))
                .child(
                    h_flex()
                        .id("btn-relay-order-modal")
                        .items_center()
                        .gap(px(5.))
                        .px(px(10.))
                        .py(px(6.))
                        .rounded_lg()
                        .border_1()
                        .border_color(if ordered_count > 0 {
                            palette.accent_indigo.opacity(0.45)
                        } else {
                            palette.border
                        })
                        .bg(if ordered_count > 0 {
                            palette.indigo_tint
                        } else {
                            palette.card_solid_bg
                        })
                        .cursor_pointer()
                        .hover(|s| s.border_color(palette.accent_indigo).bg(palette.indigo_tint))
                        .text_size(px(12.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if ordered_count > 0 {
                            palette.accent_indigo
                        } else {
                            palette.text_primary
                        })
                        .on_click(move |_, window, cx| {
                            let _ = this_relay_order.update(cx, |w, cx| {
                                w.open_relay_order_modal(window, cx);
                            });
                        })
                        .child(lucide_icon(
                            CatalogIcon::ListOrdered,
                            13.,
                            palette.accent_indigo,
                        ))
                        .child(if ordered_count > 0 {
                            format!("编排顺位 ({ordered_count})")
                        } else {
                            "编排顺位".to_string()
                        }),
                )
                .child(
                    h_flex()
                        .id("btn-refresh-all-quotas")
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
                            let _ = this_refresh_all.update(cx, |w, cx| {
                                w.set_toast(
                                    crate::ui::workspace::ToastKind::Ok,
                                    if w.settings.proxy_egress_enabled {
                                        "正在一键刷新所有已绑出口账号的配额…"
                                    } else {
                                        "正在一键刷新所有可用账号的配额…"
                                    },
                                );
                                w.send_cmd(BackendCmd::RefreshAllDueQuotas { force_all: true });
                                cx.notify();
                            });
                        })
                        .child(lucide_icon(
                            CatalogIcon::RefreshCw,
                            12.5,
                            palette.text_secondary,
                        ))
                        .child("一键刷新"),
                )
                .child(
                    h_flex()
                        .id("btn-acc-batch-import")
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
                        .on_click(move |_, window, cx| {
                            let _ = this_batch_import.update(cx, |w, cx| {
                                w.open_import_modal(window, cx);
                            });
                        })
                        .child(lucide_icon(
                            CatalogIcon::FolderInput,
                            13.,
                            palette.accent_indigo,
                        ))
                        .child("批量导入"),
                )
                .child(
                    h_flex()
                        .id("btn-acc-batch-export")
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
                            let _ = this_batch_export.update(cx, |w, cx| {
                                w.open_export_filtered_modal(cx);
                            });
                        })
                        .child(lucide_icon(
                            CatalogIcon::Download,
                            12.5,
                            palette.text_secondary,
                        ))
                        .child("导出"),
                )
                .child(
                    h_flex()
                        .id("btn-acc-import")
                        .items_center()
                        .gap(px(5.))
                        .px(px(11.))
                        .py(px(6.))
                        .rounded_lg()
                        .bg(palette.primary_bg)
                        .cursor_pointer()
                        .shadow(palette.button_shadow())
                        .text_size(px(12.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.primary_fg)
                        .on_click(move |_, window, cx| {
                            let _ = this_import.update(cx, |w, cx| w.open_oauth_modal(window, cx));
                        })
                        .child(lucide_icon(CatalogIcon::Plus, 13., palette.primary_fg))
                        .child("添加账号"),
                ),
        );

    let filter_bar = render_account_filter_bar(ws, this, palette);

    let body: AnyElement = if filtered.is_empty() {
        let has_filter = ws.has_active_account_filters();
        let this_reset_flt = this.clone();
        v_flex()
            .id("accounts-empty-state")
            .test_support()
            .w_full()
            .p(px(42.))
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
                    .bg(palette.subtle_bg)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(lucide_icon(CatalogIcon::Users, 22., palette.text_muted)),
            )
            .child(
                div()
                    .text_size(px(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette.text_primary)
                    .child(if has_filter {
                        "当前筛选无匹配账号"
                    } else {
                        "暂无账号"
                    }),
            )
            .child(if has_filter {
                div()
                    .id("btn-acc-reset-filter")
                    .px(px(12.))
                    .py(px(5.5))
                    .rounded_lg()
                    .bg(palette.subtle_bg)
                    .border_1()
                    .border_color(palette.border_strong)
                    .cursor_pointer()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette.text_primary)
                    .on_click(move |_, window, cx| {
                        let _ = this_reset_flt.update(cx, |w, cx| {
                            w.account_starred_only = false;
                            w.account_status_filter = AccountStatusFilter::All;
                            w.account_model_filter = AccountModelFilter::All;
                            w.account_tier_filter = AccountTierFilter::All;
                            w.account_filter_menu = None;
                            w.search_query.clear();
                            w.search_input
                                .update(cx, |s, cx| s.set_value("", window, cx));
                            cx.notify();
                        });
                    })
                    .child("清空筛选")
                    .into_any_element()
            } else {
                div()
                    .text_size(px(12.))
                    .text_color(palette.text_muted)
                    .child("点击右上角「添加账号」通过 OAuth 或 Refresh Token 添加")
                    .into_any_element()
            })
            .into_any_element()
    } else if ws.account_view_mode == AccountViewMode::Table {
        render_table_view(ws, &filtered, this, palette).into_any_element()
    } else {
        // 稳定双列白玻璃网格（详情改居中弹窗，不再挤压重排）
        let mut grid = v_flex().w_full().gap(px(12.)).pb(px(10.));
        for chunk in filtered.chunks(2) {
            let mut row = h_flex().w_full().gap(px(12.)).items_stretch();
            row = row.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(render_account_card(ws, chunk[0], this, palette)),
            );
            if chunk.len() == 2 {
                row = row.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(render_account_card(ws, chunk[1], this, palette)),
                );
            } else {
                row = row.child(div().flex_1().min_w_0());
            }
            grid = grid.child(row);
        }
        grid.into_any_element()
    };

    v_flex()
        .size_full()
        .min_h_0()
        .child(header)
        .child(filter_bar)
            .child(
                div()
                    .id("accounts-scroll")
                    .test_support()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .pr(px(4.))
                    .child(body),
            )
}

/// 紧凑多维组合筛选栏：「高配可用」「收藏」一键开关 + 模型 / 状态 / 等级三个下拉菜单 + 搜索框。
fn render_account_filter_bar(
    ws: &Workspace,
    this: &Entity<Workspace>,
    palette: &Palette,
) -> impl IntoElement {
    let flagship_active = ws.is_flagship_preset_active();
    let flagship_count = ws.count_accounts_for(
        false,
        AccountStatusFilter::Healthy,
        AccountModelFilter::Advanced,
        AccountTierFilter::All,
    );
    let starred_active = ws.account_starred_only;
    let starred_count = ws.starred_account_count();
    let this_preset = this.clone();
    let this_starred = this.clone();

    let preset_btn = h_flex()
        .id("acc-flt-preset-flagship")
        .test_support()
        .h(px(30.))
        .px(px(10.))
        .gap(px(5.))
        .items_center()
        .rounded_lg()
        .border_1()
        .border_color(if flagship_active {
            palette.status_ok.opacity(0.45)
        } else {
            palette.border
        })
        .bg(if flagship_active {
            palette.ok_tint
        } else {
            palette.card_solid_bg
        })
        .cursor_pointer()
        .hover(|s| {
            s.bg(if flagship_active {
                palette.ok_tint
            } else {
                palette.subtle_bg
            })
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_click(move |_, _, cx| {
            let _ = this_preset.update(cx, |w, cx| {
                w.account_filter_menu = None;
                if w.is_flagship_preset_active() {
                    w.account_starred_only = false;
                    w.account_status_filter = AccountStatusFilter::All;
                    w.account_model_filter = AccountModelFilter::All;
                    w.account_tier_filter = AccountTierFilter::All;
                } else {
                    w.account_starred_only = false;
                    w.account_status_filter = AccountStatusFilter::Healthy;
                    w.account_model_filter = AccountModelFilter::Advanced;
                    w.account_tier_filter = AccountTierFilter::All;
                }
                cx.notify();
            });
        })
        .child(lucide_icon(
            CatalogIcon::Sparkles,
            12.,
            if flagship_active {
                palette.status_ok
            } else {
                palette.text_secondary
            },
        ))
        .child(
            div()
                .text_size(px(12.))
                .font_weight(if flagship_active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(if flagship_active {
                    palette.status_ok
                } else {
                    palette.text_primary
                })
                .child("高配可用"),
        )
        .child(
            div()
                .px(px(5.5))
                .py(px(0.5))
                .rounded_full()
                .bg(if flagship_active {
                    palette.status_ok.opacity(0.14)
                } else {
                    palette.subtle_bg
                })
                .text_size(px(10.))
                .font_weight(FontWeight::BOLD)
                .text_color(if flagship_active {
                    palette.status_ok
                } else {
                    palette.text_muted
                })
                .child(flagship_count.to_string()),
        );

    let starred_btn = h_flex()
        .id("acc-flt-preset-starred")
        .test_support()
        .h(px(30.))
        .px(px(10.))
        .gap(px(5.))
        .items_center()
        .rounded_lg()
        .border_1()
        .border_color(if starred_active {
            palette.status_warn.opacity(0.55)
        } else {
            palette.border
        })
        .bg(if starred_active {
            palette.warn_tint
        } else {
            palette.card_solid_bg
        })
        .cursor_pointer()
        .hover(|s| {
            s.bg(if starred_active {
                palette.warn_tint
            } else {
                palette.subtle_bg
            })
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_click(move |_, _, cx| {
            let _ = this_starred.update(cx, |w, cx| {
                w.account_filter_menu = None;
                if w.account_starred_only {
                    w.account_starred_only = false;
                } else {
                    // 切到收藏视图时自动清除「高配可用」健康限制，确保刚掉进验证/异常的收藏号立即可见
                    if w.is_flagship_preset_active() {
                        w.account_status_filter = AccountStatusFilter::All;
                        w.account_model_filter = AccountModelFilter::All;
                        w.account_tier_filter = AccountTierFilter::All;
                    }
                    w.account_starred_only = true;
                }
                cx.notify();
            });
        })
        .child(lucide_icon(
            CatalogIcon::Star,
            12.,
            if starred_active {
                palette.status_warn
            } else {
                palette.text_secondary
            },
        ))
        .child(
            div()
                .text_size(px(12.))
                .font_weight(if starred_active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(if starred_active {
                    palette.status_warn
                } else {
                    palette.text_primary
                })
                .child("收藏"),
        )
        .child(
            div()
                .px(px(5.5))
                .py(px(0.5))
                .rounded_full()
                .bg(if starred_active {
                    palette.status_warn.opacity(0.16)
                } else {
                    palette.subtle_bg
                })
                .text_size(px(10.))
                .font_weight(FontWeight::BOLD)
                .text_color(if starred_active {
                    palette.status_warn
                } else {
                    palette.text_muted
                })
                .child(starred_count.to_string()),
        );

    let render_menu_row = |id: &'static str,
                           label: &'static str,
                           cnt: usize,
                           selected: bool,
                           on_pick: Box<dyn Fn(&mut Workspace, &mut Context<Workspace>)>|
     -> AnyElement {
        let this_pick = this.clone();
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
                let _ = this_pick.update(cx, |w, cx| {
                    on_pick(w, cx);
                    w.account_filter_menu = None;
                    cx.notify();
                });
            })
            .child(
                h_flex()
                    .items_center()
                    .gap(px(6.))
                    .min_w_0()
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
                            .truncate()
                            .child(label),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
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
            .into_any_element()
    };

    let render_dropdown = |trigger_id: &'static str,
                           menu_kind: AccountFilterMenu,
                           prefix: &'static str,
                           current_label: &'static str,
                           is_filtered: bool,
                           menu_width: f32,
                           rows: Vec<AnyElement>|
     -> AnyElement {
        let is_open = ws.account_filter_menu == Some(menu_kind);
        let this_toggle = this.clone();
        let active_style = is_filtered || is_open;

        div()
            .relative()
            .child(
                h_flex()
                    .id(trigger_id)
                    .test_support()
                    .h(px(30.))
                    .px(px(10.))
                    .gap(px(5.))
                    .items_center()
                    .rounded_lg()
                    .border_1()
                    .border_color(if active_style {
                        palette.border_strong
                    } else {
                        palette.border
                    })
                    .bg(if active_style {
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
                        let _ = this_toggle.update(cx, |w, cx| {
                            w.account_filter_menu = if w.account_filter_menu == Some(menu_kind) {
                                None
                            } else {
                                Some(menu_kind)
                            };
                            cx.notify();
                        });
                    })
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(palette.text_muted)
                            .child(prefix),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(if is_filtered {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(if is_filtered {
                                palette.text_primary
                            } else {
                                palette.text_secondary
                            })
                            .child(current_label),
                    )
                    .child(lucide_icon(
                        if is_open {
                            CatalogIcon::ChevronUp
                        } else {
                            CatalogIcon::ChevronDown
                        },
                        12.,
                        palette.text_muted,
                    )),
            )
            .when(is_open, |el| {
                let mut panel = v_flex()
                    .w(px(menu_width))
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
                    });
                for r in rows {
                    panel = panel.child(r);
                }
                el.child(
                    div()
                        .absolute()
                        .top_full()
                        .left_0()
                        .mt(px(5.))
                        .child(deferred(panel).with_priority(10)),
                )
            })
            .into_any_element()
    };

    let divider = || {
        div()
            .w_full()
            .h(px(1.))
            .my(px(3.))
            .bg(palette.border)
            .into_any_element()
    };

    let cur_starred = ws.account_starred_only;
    let cur_status = ws.account_status_filter;
    let cur_model = ws.account_model_filter;
    let cur_tier = ws.account_tier_filter;

    // 模型下拉菜单（按模型价值分层：综合高配 / 具体模型 / 无高级模型）
    let model_row = |id: &'static str, m: AccountModelFilter| {
        let cnt = ws.count_accounts_for(cur_starred, cur_status, m, cur_tier);
        render_menu_row(
            id,
            m.label(),
            cnt,
            cur_model == m,
            Box::new(move |w, _| w.account_model_filter = m),
        )
    };
    let model_dropdown = render_dropdown(
        "acc-flt-menu-model",
        AccountFilterMenu::Model,
        "模型",
        cur_model.short_label(),
        cur_model != AccountModelFilter::All,
        244.,
        vec![
            model_row("acc-m-all", AccountModelFilter::All),
            model_row("acc-m-adv", AccountModelFilter::Advanced),
            model_row("acc-m-g4", AccountModelFilter::G4Flagship),
            divider(),
            model_row("acc-m-carbon", AccountModelFilter::G4Carbon),
            model_row("acc-m-neon", AccountModelFilter::G4Neon),
            model_row("acc-m-argon", AccountModelFilter::G4Argon),
            model_row("acc-m-claude", AccountModelFilter::Claude),
            divider(),
            model_row("acc-m-none", AccountModelFilter::NoAdvanced),
        ],
    );

    // 状态下拉菜单（细化异常分类：全部异常 / 需验证 / 地区受限 / TOS 封禁）
    let status_row = |id: &'static str, s: AccountStatusFilter| {
        let cnt = ws.count_accounts_for(cur_starred, s, cur_model, cur_tier);
        render_menu_row(
            id,
            s.label(),
            cnt,
            cur_status == s,
            Box::new(move |w, _| w.account_status_filter = s),
        )
    };
    let status_dropdown = render_dropdown(
        "acc-flt-menu-status",
        AccountFilterMenu::Status,
        "状态",
        cur_status.short_label(),
        cur_status != AccountStatusFilter::All,
        196.,
        vec![
            status_row("acc-s-all", AccountStatusFilter::All),
            status_row("acc-s-healthy", AccountStatusFilter::Healthy),
            status_row("acc-s-unbound", AccountStatusFilter::Unbound),
            divider(),
            status_row("acc-s-issue", AccountStatusFilter::Issue),
            status_row("acc-s-validation", AccountStatusFilter::Validation),
            status_row("acc-s-location", AccountStatusFilter::Location),
            status_row("acc-s-banned", AccountStatusFilter::Banned),
            divider(),
            status_row("acc-s-disabled", AccountStatusFilter::Disabled),
        ],
    );

    // 等级下拉菜单
    let tier_row = |id: &'static str, t: AccountTierFilter| {
        let cnt = ws.count_accounts_for(cur_starred, cur_status, cur_model, t);
        render_menu_row(
            id,
            t.label(),
            cnt,
            cur_tier == t,
            Box::new(move |w, _| w.account_tier_filter = t),
        )
    };
    let tier_dropdown = render_dropdown(
        "acc-flt-menu-tier",
        AccountFilterMenu::Tier,
        "等级",
        cur_tier.short_label(),
        cur_tier != AccountTierFilter::All,
        148.,
        vec![
            tier_row("acc-t-all", AccountTierFilter::All),
            tier_row("acc-t-ultra", AccountTierFilter::Ultra),
            tier_row("acc-t-pro", AccountTierFilter::Pro),
            tier_row("acc-t-free", AccountTierFilter::Free),
        ],
    );

    let has_filters = ws.has_active_account_filters();
    let this_reset = this.clone();

    h_flex()
        .w_full()
        .mb(px(12.))
        .items_center()
        .justify_between()
        .gap(px(10.))
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap(px(7.))
                .child(preset_btn)
                .child(starred_btn)
                .child(div().w(px(1.)).h(px(16.)).mx(px(2.)).bg(palette.border))
                .child(model_dropdown)
                .child(status_dropdown)
                .child(tier_dropdown)
                .when(has_filters, |el| {
                    el.child(
                        h_flex()
                            .id("acc-flt-reset-inline")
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
                                let _ = this_reset.update(cx, |w, cx| {
                                    w.account_starred_only = false;
                                    w.account_status_filter = AccountStatusFilter::All;
                                    w.account_model_filter = AccountModelFilter::All;
                                    w.account_tier_filter = AccountTierFilter::All;
                                    w.account_filter_menu = None;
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
        .child(ws.render_search_box(this, palette))
}

fn render_account_card(
    ws: &Workspace,
    acc: &AccountRecord,
    this: &Entity<Workspace>,
    palette: &Palette,
) -> impl IntoElement {
    let is_active = ws
        .active_keyring_email
        .as_deref()
        .map(|e| e.eq_ignore_ascii_case(&acc.email))
        .unwrap_or(false);
    let is_selected = ws
        .account_manage_modal
        .as_ref()
        .is_some_and(|m| m.account_id == acc.id);
    let proxy = ws.proxy_for(acc.bound_proxy_id.as_deref());
    let has_issue = acc.quota.as_ref().is_some_and(|q| q.has_ide_issue());
    let is_banned = acc.quota.as_ref().is_some_and(|q| q.is_banned());
    let is_auth_expired = acc.quota.as_ref().is_some_and(|q| q.is_auth_expired());
    let is_validation = acc.quota.as_ref().is_some_and(|q| q.is_validation_required());
    let is_location = acc.quota.as_ref().is_some_and(|q| q.is_location_restricted());
    let is_starred = acc.starred;
    let has_bound_browser = ws.has_bound_browser_dir(acc);
    let is_muted = acc.disabled || is_banned;
    let egress_enabled = ws.settings.proxy_egress_enabled;
    let can_open_browser =
        !egress_enabled || proxy.is_some_and(|p| p.enabled && p.hk_redirected != Some(true));
    let can_refresh = can_open_browser && !acc.disabled;
    let can_switch = can_refresh && !has_issue;
    let can_switch_ide = can_switch && !is_active;
    let ide_armed = ws.is_ide_switch_armed(&acc.id);
    let ban_probe_armed = ws.ban_probe_confirm_account_id.as_deref() == Some(&acc.id);
    let is_refreshing = ws.refreshing_accounts.contains(&acc.id);
    let is_switching = ws.switching_account.as_deref() == Some(&acc.id);

    let (w_pct, h_pct) = extract_w_5h_summary(acc);
    let cpa_groups = extract_cpa_quota_groups(acc);
    let cooldown = format_last_used(acc.last_used_at, ws.settings.switch_cooldown_minutes);

    let aid_detail = acc.id.clone();
    let aid_detail2 = acc.id.clone();
    let aid_refresh = acc.id.clone();
    let aid_probe_ban = acc.id.clone();
    let aid_agy = acc.id.clone();
    let aid_classic = acc.id.clone();
    let aid_browser = acc.id.clone();
    let aid_verify = acc.id.clone();
    let aid_region = acc.id.clone();
    let aid_appeal = acc.id.clone();
    let aid_reauth = acc.id.clone();
    let aid_star = acc.id.clone();
    let aid_export = acc.id.clone();
    let aid_toggle_disable = acc.id.clone();
    let currently_disabled = acc.disabled;
    let this_detail = this.clone();
    let this_detail2 = this.clone();
    let this_refresh = this.clone();
    let this_probe_ban = this.clone();
    let this_agy = this.clone();
    let this_classic = this.clone();
    let this_browser = this.clone();
    let this_verify = this.clone();
    let this_region = this.clone();
    let this_appeal = this.clone();
    let this_reauth = this.clone();
    let this_star = this.clone();
    let this_export = this.clone();
    let this_toggle_disable = this.clone();

    let mut card = v_flex()
        .id(SharedString::from(format!("acc-card-{}", acc.id)))
        .size_full()
        .p(px(15.))
        .gap(px(10.))
        .rounded_2xl()
        .bg(if is_active {
            palette.card_active_bg
        } else if is_muted {
            palette.muted_surface_bg
        } else {
            palette.card_bg
        })
        .border_1()
        .border_color(if is_selected || is_active {
            palette.border_strong
        } else {
            palette.border
        })
        .when(is_muted && !is_selected, |el| el.opacity(0.76))
        .shadow(palette.card_shadow(is_active || is_selected));

    // 1. 顶部身份行：头像 + 邮箱 + 等级/状态徽章 + W/5H 汇总胶囊
    let mut badges = h_flex().items_center().gap(px(5.)).flex_wrap();
    badges = badges.child(tier_badge(acc.tier_label(), palette));
    if is_active {
        badges = badges.child(
            h_flex()
                .items_center()
                .gap(px(4.))
                .px(px(7.))
                .py(px(1.5))
                .rounded_full()
                .bg(palette.ok_tint)
                .child(status_dot(palette.status_ok, true, 5.5))
                .child(
                    div()
                        .text_size(px(10.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.status_ok)
                        .child("生效中"),
                ),
        );
    }
    if acc.disabled {
        badges = badges.child(
            div()
                .px(px(6.))
                .py(px(1.5))
                .rounded_full()
                .bg(palette.err_tint)
                .text_size(px(10.))
                .text_color(palette.status_err)
                .child("已禁用"),
        );
    } else if let Some(ref q) = acc.quota {
        if let Some(badge_label) = q.short_issue_badge() {
            let is_warn = badge_label == "需验证" || badge_label == "地区受限";
            badges = badges.child(
                div()
                    .px(px(6.))
                    .py(px(1.5))
                    .rounded_full()
                    .bg(if is_warn {
                        palette.warn_tint
                    } else {
                        palette.err_tint
                    })
                    .text_size(px(10.))
                    .text_color(if is_warn {
                        palette.status_warn
                    } else {
                        palette.status_err
                    })
                    .child(badge_label),
            );
            // 若同时命中地区受限与验证挑战，补标「需验证」避免遗漏
            if badge_label == "地区受限" && q.is_validation_required() {
                badges = badges.child(
                    div()
                        .px(px(6.))
                        .py(px(1.5))
                        .rounded_full()
                        .bg(palette.warn_tint)
                        .text_size(px(10.))
                        .text_color(palette.status_warn)
                        .child("需验证"),
                );
            }
        }
    }
    if let Some(qpos) = ws
        .settings
        .auto_switch_order
        .iter()
        .position(|id| id == &acc.id)
        .map(|i| i + 1)
    {
        badges = badges.child(
            div()
                .px(px(6.))
                .py(px(1.5))
                .rounded_md()
                .bg(palette.indigo_tint)
                .border_1()
                .border_color(palette.accent_indigo.opacity(0.32))
                .text_size(px(10.))
                .font_weight(FontWeight::BOLD)
                .text_color(palette.accent_indigo)
                .child(format!("编排 #{qpos}")),
        );
    }
    let meta_sub_line: Option<String> = {
        let mut parts: Vec<String> = Vec::new();
        if !acc.cli_alias.trim().is_empty() {
            let cmd_tag = if ws.settings.cli_override_agy {
                format!("agy-{}", acc.cli_alias.trim())
            } else {
                format!("agyr-{}", acc.cli_alias.trim())
            };
            parts.push(cmd_tag);
        }
        if !acc.notes.trim().is_empty() {
            parts.push(ws.display_account_notes(&acc.notes));
        }
        if parts.is_empty() {
            None
        } else {
            Some(parts.join(" · "))
        }
    };

    card = card.child(
        h_flex()
            .w_full()
            .items_start()
            .justify_between()
            .gap(px(8.))
            .child(
                h_flex()
                    .items_center()
                    .gap(px(10.))
                    .min_w_0()
                    .flex_1()
                    .child(account_avatar_styled_masked(
                        &acc.email,
                        acc.tier_label(),
                        is_muted,
                        ws.is_privacy_masked(),
                        36.,
                        palette,
                    ))
                    .child(
                        v_flex()
                            .min_w_0()
                            .flex_1()
                            .gap(px(3.5))
                            .child(
                                div()
                                    .text_size(px(13.5))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(if is_muted {
                                        palette.text_muted
                                    } else {
                                        palette.text_primary
                                    })
                                    .truncate()
                                    .child(ws.display_email(&acc.email)),
                            )
                            .child(badges)
                            .when_some(meta_sub_line, |el, sub| {
                                el.child(
                                    div()
                                        .text_size(px(10.5))
                                        .text_color(palette.text_muted)
                                        .truncate()
                                        .child(sub),
                                )
                            }),
                    ),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(6.))
                    .when(!is_muted && cpa_groups.is_empty(), |el| {
                        el.child(quota_summary_badge(w_pct, h_pct, palette))
                    })
                    .child(
                        h_flex()
                            .id(SharedString::from(format!("acc-export-{}", acc.id)))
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
                                let a = aid_export.clone();
                                let _ = this_export.update(cx, |w, cx| {
                                    w.open_export_single_modal(a, cx);
                                });
                            })
                            .child(lucide_icon(
                                CatalogIcon::Download,
                                11.5,
                                palette.text_muted,
                            )),
                    )
                    .child(
                        h_flex()
                            .id(SharedString::from(format!("acc-toggle-star-{}", acc.id)))
                            .items_center()
                            .justify_center()
                            .size(px(24.))
                            .rounded_lg()
                            .border_1()
                            .border_color(if is_starred {
                                palette.status_warn.opacity(0.55)
                            } else {
                                palette.border
                            })
                            .bg(if is_starred {
                                palette.warn_tint
                            } else {
                                palette.card_solid_bg
                            })
                            .cursor_pointer()
                            .hover(|s| {
                                s.bg(if is_starred {
                                    palette.warn_tint
                                } else {
                                    palette.subtle_bg
                                })
                            })
                            .on_click(move |_, _, cx| {
                                let a = aid_star.clone();
                                let _ = this_star.update(cx, |w, cx| {
                                    w.toggle_account_starred(a, cx);
                                });
                            })
                            .child(lucide_icon(
                                CatalogIcon::Star,
                                12.,
                                if is_starred {
                                    palette.status_warn
                                } else {
                                    palette.text_muted
                                },
                            )),
                    )
                    .child(
                        h_flex()
                            .id(SharedString::from(format!("acc-toggle-dis-{}", acc.id)))
                            .items_center()
                            .gap(px(3.))
                            .px(px(7.))
                            .py(px(4.))
                            .rounded_lg()
                            .border_1()
                            .border_color(if currently_disabled {
                                palette.status_ok.opacity(0.45)
                            } else {
                                palette.border
                            })
                            .bg(if currently_disabled {
                                palette.ok_tint
                            } else {
                                palette.card_solid_bg
                            })
                            .cursor_pointer()
                            .hover(|s| {
                                s.bg(if currently_disabled {
                                    palette.ok_tint
                                } else {
                                    palette.subtle_bg
                                })
                            })
                            .text_size(px(10.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if currently_disabled {
                                palette.status_ok
                            } else {
                                palette.text_muted
                            })
                            .on_click(move |_, _, cx| {
                                let a = aid_toggle_disable.clone();
                                let _ = this_toggle_disable.update(cx, |w, _| {
                                    w.send_cmd(BackendCmd::ToggleAccountDisabled {
                                        account_id: a,
                                        disabled: !currently_disabled,
                                    });
                                });
                            })
                            .child(lucide_icon(
                                CatalogIcon::Power,
                                11.,
                                if currently_disabled {
                                    palette.status_ok
                                } else {
                                    palette.text_muted
                                },
                            ))
                            .child(if currently_disabled { "启用" } else { "停用" }),
                    ),
            ),
    );

    // 2. 专属 1:1 桥接状态条（关闭账号代理出口时统一展示前置代理 / 直连）
    let proxy_strip: AnyElement = if !egress_enabled {
        let fallback_label = ws.egress_fallback_label();
        let hop_direct = ws.settings.default_local_hop.trim().is_empty();
        let hop_ok = hop_direct || ws.hop_status.online;
        h_flex()
            .id(SharedString::from(format!("acc-egress-off-{}", acc.id)))
            .w_full()
            .px(px(10.))
            .py(px(7.))
            .rounded_xl()
            .bg(palette.muted_surface_bg)
            .border_1()
            .border_color(palette.border)
            .items_center()
            .justify_between()
            .gap(px(8.))
            .cursor_pointer()
            .hover(|s| s.bg(palette.subtle_bg))
            .on_click(move |_, window, cx| {
                let _ = this_detail2.update(cx, |w, cx| {
                    w.switch_tab(crate::ui::workspace::NavTab::Routing, window, cx);
                });
            })
            .child(
                h_flex()
                    .items_center()
                    .gap(px(7.))
                    .min_w_0()
                    .flex_1()
                    .child(status_dot(
                        if hop_ok {
                            palette.status_ok
                        } else {
                            palette.status_warn
                        },
                        hop_ok,
                        7.,
                    ))
                    .child(
                        div()
                            .flex_shrink_0()
                            .px(px(6.))
                            .py(px(1.5))
                            .rounded_md()
                            .bg(palette.ok_tint)
                            .text_size(px(10.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.status_ok)
                            .child("代理出口已关"),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(palette.text_secondary)
                            .truncate()
                            .child(format!("走 {fallback_label}")),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(px(11.))
                    .text_color(palette.text_muted)
                    .child("分流 →"),
            )
            .into_any_element()
    } else {
        match proxy {
        Some(p) => {
            let up = ws.is_bridge_listening(&p.id);
            let hk_bad = p.hk_redirected == Some(true);
            let dot_color = if hk_bad || !p.enabled {
                palette.status_err
            } else if up {
                palette.status_ok
            } else {
                palette.status_warn
            };
            let mode_tag = if p.bridge_mode == BridgeMode::External {
                format!("复用 :{}", p.effective_port())
            } else {
                format!("托管 :{}", p.effective_port())
            };
            let cc = p
                .country_code
                .as_deref()
                .map(|c| format!(" [{c}]"))
                .unwrap_or_default();
            let ip_txt = p.last_egress_ip.as_deref().unwrap_or("待探测出口");
            let hk_txt = match p.hk_redirected {
                Some(true) => " · 送中拦截",
                _ => "",
            };
            h_flex()
                .w_full()
                .px(px(10.))
                .py(px(7.))
                .rounded_xl()
                .bg(if hk_bad {
                    palette.err_tint
                } else {
                    palette.muted_surface_bg
                })
                .border_1()
                .border_color(if hk_bad {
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
                        .child(status_dot(dot_color, up && !hk_bad, 7.))
                        .child(
                            div()
                                .flex_shrink_0()
                                .px(px(6.))
                                .py(px(1.5))
                                .rounded_md()
                                .bg(if p.bridge_mode == BridgeMode::External {
                                    palette.cyan_tint
                                } else {
                                    palette.indigo_tint
                                })
                                .text_size(px(10.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if p.bridge_mode == BridgeMode::External {
                                    palette.accent_cyan
                                } else {
                                    palette.accent_indigo
                                })
                                .child(mode_tag),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(if hk_bad {
                                    palette.status_err
                                } else {
                                    palette.text_secondary
                                })
                                .truncate()
                                .child(format!("{}{cc} · {ip_txt}{hk_txt}", p.name)),
                        ),
                )
                .into_any_element()
        }
        None => h_flex()
            .id(SharedString::from(format!("acc-quick-bind-{}", acc.id)))
            .w_full()
            .px(px(10.))
            .py(px(7.))
            .rounded_xl()
            .bg(palette.err_tint)
            .border_1()
            .border_color(palette.status_err.opacity(0.25))
            .items_center()
            .justify_between()
            .cursor_pointer()
            .on_click(move |_, window, cx| {
                let id_c = aid_detail2.clone();
                let _ = this_detail2.update(cx, |w, cx| {
                    w.open_account_manage_modal(id_c, window, cx);
                });
            })
            .child(
                h_flex()
                    .items_center()
                    .gap(px(6.))
                    .child(lucide_icon(CatalogIcon::ShieldAlert, 13., palette.status_err))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(palette.status_err)
                            .child("未绑出口"),
                    ),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette.status_err)
                    .child("去绑定 →"),
            )
            .into_any_element(),
        }
    };
    card = card.child(proxy_strip);

    // 3. 配额区（已禁用/TOS封禁降噪展示真实状态，不再误导性展示绿色 100%）
    if is_muted {
        let note = if acc.disabled {
            acc.disabled_reason
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("已禁用")
                .to_string()
        } else {
            "TOS 封禁 · 已拦截切换".to_string()
        };
        card = card.child(
            h_flex()
                .w_full()
                .px(px(10.))
                .py(px(7.))
                .rounded_xl()
                .bg(palette.subtle_bg)
                .items_center()
                .gap(px(6.))
                .child(lucide_icon(
                    CatalogIcon::Ban,
                    12.,
                    if is_banned {
                        palette.status_err
                    } else {
                        palette.text_faint
                    },
                ))
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(palette.text_muted)
                        .truncate()
                        .child(note),
                ),
        );
    } else if !cpa_groups.is_empty() {
        card = card.child(render_cpa_quota_panel(&cpa_groups, palette));
    } else {
        card = card.child(
            h_flex()
                .w_full()
                .px(px(10.))
                .py(px(7.))
                .rounded_xl()
                .bg(palette.subtle_bg)
                .items_center()
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(palette.text_faint)
                        .child("未刷新配额"),
                ),
        );
    }

    // 4. 底部操作栏（带图标 + 冷却状态）
    let footer = h_flex()
        .mt_auto()
        .w_full()
        .pt(px(4.))
        .border_t_1()
        .border_color(palette.divider)
        .items_center()
        .justify_between()
        .gap(px(6.))
        .child(
            h_flex()
                .items_center()
                .gap(px(4.))
                .child(lucide_icon(CatalogIcon::Clock, 11., palette.text_faint))
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(palette.text_muted)
                        .child(cooldown.0),
                ),
        )
        .child(
            h_flex()
                .items_center()
                .gap(px(5.))
                .child({
                    let is_browser_running = ws.is_account_browser_running(acc);
                    let _ = has_bound_browser;
                    h_flex()
                        .id(SharedString::from(format!("acc-browser-{}", acc.id)))
                        .items_center()
                        .justify_center()
                        .gap(px(4.))
                        .h(px(26.))
                        .px(if is_browser_running { px(7.) } else { px(6.5) })
                        .rounded_lg()
                        .border_1()
                        .border_color(if is_browser_running {
                            palette.status_ok
                        } else {
                            palette.border
                        })
                        .bg(if is_browser_running {
                            palette.ok_tint
                        } else {
                            palette.card_solid_bg
                        })
                        .cursor(if can_open_browser {
                            CursorStyle::PointingHand
                        } else {
                            CursorStyle::Arrow
                        })
                        .opacity(if can_open_browser { 1.0 } else { 0.4 })
                        .hover(|s| s.bg(palette.subtle_bg))
                        .on_click(move |_, _, cx| {
                            if !can_open_browser {
                                return;
                            }
                            let id_c = aid_browser.clone();
                            let _ = this_browser.update(cx, |w, cx| {
                                w.trigger_open_account_browser(id_c, None, cx);
                            });
                        })
                        .when(is_browser_running, |el| {
                            el.child(status_dot(palette.status_ok, true, 5.5))
                        })
                        .child(lucide_icon(
                            CatalogIcon::Globe,
                            12.5,
                            if is_browser_running {
                                palette.status_ok
                            } else {
                                palette.text_secondary
                            },
                        ))
                        .when(is_browser_running, |el| {
                            el.child(
                                div()
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.status_ok)
                                    .child("运行中"),
                            )
                        })
                })
                .child(
                    h_flex()
                        .id(SharedString::from(format!("acc-refresh-{}", acc.id)))
                        .items_center()
                        .gap(px(4.))
                        .px(px(8.))
                        .py(px(5.))
                        .rounded_lg()
                        .border_1()
                        .border_color(palette.border)
                        .bg(palette.card_solid_bg)
                        .cursor(if can_refresh && !is_refreshing {
                            CursorStyle::PointingHand
                        } else {
                            CursorStyle::Arrow
                        })
                        .opacity(if can_refresh { 1.0 } else { 0.42 })
                        .hover(|s| s.bg(palette.subtle_bg))
                        .text_size(px(11.5))
                        .text_color(palette.text_secondary)
                        .on_click(move |_, _, cx| {
                            if !can_refresh || is_refreshing {
                                return;
                            }
                            let id_c = aid_refresh.clone();
                            let _ = this_refresh.update(cx, |w, cx| w.trigger_refresh_quota(id_c, cx));
                        })
                        .child(lucide_icon(CatalogIcon::RefreshCw, 12., palette.text_secondary))
                        .child(if is_refreshing { "刷新中" } else { "刷额度" }),
                )
                .child(
                    h_flex()
                        .id(SharedString::from(format!("acc-probe-ban-{}", acc.id)))
                        .items_center()
                        .gap(px(4.))
                        .px(px(8.))
                        .py(px(5.))
                        .rounded_lg()
                        .border_1()
                        .border_color(if ban_probe_armed {
                            palette.status_warn
                        } else {
                            palette.border
                        })
                        .bg(if ban_probe_armed {
                            palette.warn_tint
                        } else {
                            palette.card_solid_bg
                        })
                        .cursor(if can_refresh && !is_refreshing {
                            CursorStyle::PointingHand
                        } else {
                            CursorStyle::Arrow
                        })
                        .opacity(if can_refresh { 1.0 } else { 0.42 })
                        .hover(|s| {
                            s.bg(if ban_probe_armed {
                                palette.warn_tint
                            } else {
                                palette.subtle_bg
                            })
                        })
                        .text_size(px(11.5))
                        .font_weight(if ban_probe_armed {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if ban_probe_armed {
                            palette.status_warn
                        } else {
                            palette.text_secondary
                        })
                        .on_click(move |_, _, cx| {
                            if !can_refresh || is_refreshing {
                                return;
                            }
                            let id_c = aid_probe_ban.clone();
                            let _ = this_probe_ban.update(cx, |w, cx| {
                                if w.ban_probe_confirm_account_id.as_deref() == Some(&id_c) {
                                    w.ban_probe_confirm_account_id = None;
                                    w.send_cmd(BackendCmd::ProbeSingleBan(id_c));
                                } else {
                                    w.ban_probe_confirm_account_id = Some(id_c);
                                }
                                cx.notify();
                            });
                        })
                        .child(lucide_icon(
                            CatalogIcon::ShieldAlert,
                            12.,
                            if ban_probe_armed {
                                palette.status_warn
                            } else {
                                palette.text_secondary
                            },
                        ))
                        .child(if ban_probe_armed {
                            "确认验封?"
                        } else {
                            "验封"
                        }),
                )
                .child(if is_auth_expired {
                    h_flex()
                        .id(SharedString::from(format!("acc-reauth-{}", acc.id)))
                        .items_center()
                        .gap(px(4.))
                        .px(px(10.))
                        .py(px(5.))
                        .rounded_lg()
                        .bg(palette.status_err)
                        .cursor_pointer()
                        .hover(|s| s.opacity(0.9))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.primary_fg)
                        .on_click(move |_, window, cx| {
                            let id_c = aid_reauth.clone();
                            let _ = this_reauth.update(cx, |w, cx| {
                                w.open_reauth_modal_for_account(&id_c, window, cx);
                            });
                        })
                        .child(lucide_icon(CatalogIcon::KeyRound, 12., palette.primary_fg))
                        .child("重新授权")
                        .into_any_element()
                } else if is_validation && can_open_browser {
                    h_flex()
                        .id(SharedString::from(format!("acc-verify-{}", acc.id)))
                        .items_center()
                        .gap(px(4.))
                        .px(px(10.))
                        .py(px(5.))
                        .rounded_lg()
                        .bg(palette.brand_gradient())
                        .cursor_pointer()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.primary_fg)
                        .on_click(move |_, _, cx| {
                            let id_c = aid_verify.clone();
                            let _ = this_verify.update(cx, |w, cx| {
                                w.trigger_verify_account_in_browser(id_c, cx);
                            });
                        })
                        .child(lucide_icon(CatalogIcon::Globe, 12., palette.primary_fg))
                        .child("过验证")
                        .into_any_element()
                } else if is_location && can_open_browser {
                    h_flex()
                        .id(SharedString::from(format!("acc-region-{}", acc.id)))
                        .items_center()
                        .gap(px(4.))
                        .px(px(10.))
                        .py(px(5.))
                        .rounded_lg()
                        .border_1()
                        .border_color(palette.status_warn.opacity(0.5))
                        .bg(palette.warn_tint)
                        .cursor_pointer()
                        .hover(|s| s.bg(palette.warn_tint))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.status_warn)
                        .on_click(move |_, _, cx| {
                            let id_c = aid_region.clone();
                            let _ = this_region.update(cx, |w, cx| {
                                w.trigger_change_region_in_browser(id_c, cx);
                            });
                        })
                        .child(lucide_icon(
                            CatalogIcon::ExternalLink,
                            12.,
                            palette.status_warn,
                        ))
                        .child("去改区")
                        .into_any_element()
                } else if is_banned && can_open_browser {
                    h_flex()
                        .id(SharedString::from(format!("acc-appeal-{}", acc.id)))
                        .items_center()
                        .gap(px(4.))
                        .px(px(10.))
                        .py(px(5.))
                        .rounded_lg()
                        .border_1()
                        .border_color(palette.status_err.opacity(0.45))
                        .bg(palette.err_tint)
                        .cursor_pointer()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.status_err)
                        .on_click(move |_, _, cx| {
                            let id_c = aid_appeal.clone();
                            let _ = this_appeal.update(cx, |w, cx| {
                                w.trigger_open_account_browser(
                                    id_c,
                                    Some(crate::core::browser::APPEAL_URL.into()),
                                    cx,
                                );
                            });
                        })
                        .child(lucide_icon(
                            CatalogIcon::ExternalLink,
                            12.,
                            palette.status_err,
                        ))
                        .child("去申诉")
                        .into_any_element()
                } else {
                    h_flex()
                        .id(SharedString::from(format!("acc-switch-agy-{}", acc.id)))
                        .items_center()
                        .gap(px(4.))
                        .px(px(9.))
                        .py(px(5.))
                        .rounded_lg()
                        .border_1()
                        .border_color(if can_switch {
                            palette.border_strong
                        } else {
                            palette.border
                        })
                        .bg(palette.subtle_bg)
                        .cursor(if can_switch && !is_switching {
                            CursorStyle::PointingHand
                        } else {
                            CursorStyle::Arrow
                        })
                        .opacity(if can_switch { 1.0 } else { 0.42 })
                        .hover(|s| s.bg(palette.card_hover_bg))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if can_switch {
                            palette.text_primary
                        } else {
                            palette.text_muted
                        })
                        .on_click(move |_, _, cx| {
                            if !can_switch || is_switching {
                                return;
                            }
                            let id_c = aid_agy.clone();
                            let _ = this_agy.update(cx, |w, cx| {
                                w.trigger_switch(id_c, SwitchTarget::Agy, false, false, cx);
                            });
                        })
                        .child(lucide_icon(
                            CatalogIcon::Zap,
                            12.,
                            if can_switch {
                                palette.text_primary
                            } else {
                                palette.text_muted
                            },
                        ))
                        .child(if is_switching { "切换中" } else { "切 CLI" })
                        .into_any_element()
                })
                .child(
                    h_flex()
                        .id(SharedString::from(format!("acc-switch-desktop-{}", acc.id)))
                        .items_center()
                        .gap(px(4.))
                        .px(px(8.))
                        .py(px(5.))
                        .rounded_lg()
                        .border_1()
                        .border_color(if ide_armed {
                            palette.status_warn
                        } else {
                            palette.border
                        })
                        .bg(if ide_armed {
                            palette.warn_tint
                        } else {
                            palette.card_solid_bg
                        })
                        .cursor(if can_switch_ide && !is_switching {
                            CursorStyle::PointingHand
                        } else {
                            CursorStyle::Arrow
                        })
                        .opacity(if can_switch_ide { 1.0 } else { 0.42 })
                        .hover(|s| s.bg(if ide_armed { palette.warn_tint } else { palette.subtle_bg }))
                        .text_size(px(11.5))
                        .font_weight(if ide_armed {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if ide_armed {
                            palette.status_warn
                        } else {
                            palette.text_primary
                        })
                        .on_click(move |_, _, cx| {
                            if !can_switch_ide || is_switching {
                                return;
                            }
                            let id_c = aid_classic.clone();
                            let _ = this_classic.update(cx, |w, cx| {
                                w.request_ide_switch_with_confirm(id_c, cx);
                            });
                        })
                        .child(lucide_icon(
                            CatalogIcon::Monitor,
                            12.,
                            if ide_armed {
                                palette.status_warn
                            } else {
                                palette.text_secondary
                            },
                        ))
                        .child(if is_active {
                            "当前 IDE"
                        } else if ide_armed {
                            "确认切 IDE?"
                        } else {
                            "切 IDE"
                        }),
                )
                .child(
                    h_flex()
                        .id(SharedString::from(format!("acc-detail-{}", acc.id)))
                        .items_center()
                        .justify_center()
                        .px(px(7.))
                        .py(px(5.))
                        .rounded_lg()
                        .border_1()
                        .border_color(if is_selected {
                            palette.border_strong
                        } else {
                            palette.border
                        })
                        .bg(if is_selected {
                            palette.indigo_tint
                        } else {
                            palette.card_solid_bg
                        })
                        .cursor_pointer()
                        .hover(|s| s.bg(palette.subtle_bg))
                        .on_click(move |_, window, cx| {
                            let id_c = aid_detail.clone();
                            let _ = this_detail.update(cx, |w, cx| {
                                w.open_account_manage_modal(id_c, window, cx);
                            });
                        })
                        .child(lucide_icon(
                            CatalogIcon::SlidersHorizontal,
                            12.5,
                            if is_selected {
                                palette.accent_indigo
                            } else {
                                palette.text_secondary
                            },
                        )),
                ),
        );

    card.child(footer)
}

/// 紧凑表格视图（适合管理数十个账号时一屏横向对比）。
fn render_table_view(
    ws: &Workspace,
    accounts: &[&AccountRecord],
    this: &Entity<Workspace>,
    palette: &Palette,
) -> impl IntoElement {
    let mut table = v_flex()
        .w_full()
        .rounded_2xl()
        .bg(palette.card_bg)
        .border_1()
        .border_color(palette.border)
        .shadow(palette.card_shadow(false))
        .overflow_hidden();

    // 表头
    table = table.child(
        h_flex()
            .w_full()
            .px(px(14.))
            .py(px(9.))
            .bg(palette.muted_surface_bg)
            .border_b_1()
            .border_color(palette.border)
            .text_size(px(11.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(palette.text_muted)
            .child(div().w(px(260.)).child("账号 / 等级"))
            .child(div().w(px(150.)).child("配额 (W / 5H)"))
            .child(div().flex_1().child("绑定出口"))
            .child(div().w(px(358.)).text_right().child("操作")),
    );

    for acc in accounts {
        let is_active = ws
            .active_keyring_email
            .as_deref()
            .map(|e| e.eq_ignore_ascii_case(&acc.email))
            .unwrap_or(false);
        let proxy = ws.proxy_for(acc.bound_proxy_id.as_deref());
        let has_issue = acc.quota.as_ref().is_some_and(|q| q.has_ide_issue());
        let is_banned = acc.quota.as_ref().is_some_and(|q| q.is_banned());
        let is_auth_expired = acc.quota.as_ref().is_some_and(|q| q.is_auth_expired());
        let is_validation = acc.quota.as_ref().is_some_and(|q| q.is_validation_required());
        let is_location = acc.quota.as_ref().is_some_and(|q| q.is_location_restricted());
        let tbl_starred = acc.starred;
        let has_bound_browser = ws.has_bound_browser_dir(acc);
        let egress_enabled = ws.settings.proxy_egress_enabled;
        let can_open_browser =
            !egress_enabled || proxy.is_some_and(|p| p.enabled && p.hk_redirected != Some(true));
        let can_refresh = can_open_browser && !acc.disabled;
        let can_switch = can_refresh && !has_issue;
        let (w_pct, h_pct) = extract_w_5h_summary(acc);

        let aid_ref = acc.id.clone();
        let aid_probe_ban = acc.id.clone();
        let aid_agy = acc.id.clone();
        let aid_ide = acc.id.clone();
        let aid_det = acc.id.clone();
        let aid_br = acc.id.clone();
        let aid_ver = acc.id.clone();
        let aid_reg = acc.id.clone();
        let aid_app = acc.id.clone();
        let aid_reauth_tbl = acc.id.clone();
        let aid_star = acc.id.clone();
        let aid_exp = acc.id.clone();
        let aid_dis = acc.id.clone();
        let tbl_disabled = acc.disabled;
        let tbl_ide_armed = ws.is_ide_switch_armed(&acc.id);
        let tbl_ban_armed = ws.ban_probe_confirm_account_id.as_deref() == Some(&acc.id);
        let can_switch_ide = can_switch && !is_active;
        let this_ref = this.clone();
        let this_probe_ban = this.clone();
        let this_agy = this.clone();
        let this_ide = this.clone();
        let this_det = this.clone();
        let this_br = this.clone();
        let this_ver = this.clone();
        let this_reg = this.clone();
        let this_app = this.clone();
        let this_reauth_tbl = this.clone();
        let this_star = this.clone();
        let this_exp = this.clone();
        let this_dis = this.clone();

        let proxy_desc = if !egress_enabled {
            format!("出口已关 · {}", ws.egress_fallback_label())
        } else {
            match proxy {
                Some(p) => format!(
                    ":{} {} · {}",
                    p.effective_port(),
                    p.name,
                    p.last_egress_ip.as_deref().unwrap_or("待实测")
                ),
                None => "未绑定出口（已锁定）".into(),
            }
        };

        table = table.child(
            h_flex()
                .id(SharedString::from(format!("acc-tbl-{}", acc.id)))
                .w_full()
                .px(px(14.))
                .py(px(10.))
                .border_b_1()
                .border_color(palette.divider)
                .bg(if is_active {
                    palette.card_active_bg
                } else {
                    Hsla::transparent_black()
                })
                .hover(|s| s.bg(palette.subtle_bg))
                .items_center()
                .gap(px(8.))
                .child(
                    h_flex()
                        .w(px(260.))
                        .items_center()
                        .gap(px(8.))
                        .min_w_0()
                        .child(
                            h_flex()
                                .id(SharedString::from(format!("tbl-star-{}", acc.id)))
                                .items_center()
                                .justify_center()
                                .size(px(22.))
                                .rounded_md()
                                .cursor_pointer()
                                .hover(|s| s.bg(palette.subtle_bg))
                                .on_click(move |_, _, cx| {
                                    let id = aid_star.clone();
                                    let _ = this_star.update(cx, |w, cx| {
                                        w.toggle_account_starred(id, cx);
                                    });
                                })
                                .child(lucide_icon(
                                    CatalogIcon::Star,
                                    12.,
                                    if tbl_starred {
                                        palette.status_warn
                                    } else {
                                        palette.text_faint
                                    },
                                )),
                        )
                        .child(account_avatar_masked(
                            &acc.email,
                            acc.tier_label(),
                            ws.is_privacy_masked(),
                            28.,
                            palette,
                        ))
                        .child(
                            v_flex()
                                .min_w_0()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(palette.text_primary)
                                        .truncate()
                                        .child(ws.display_email(&acc.email)),
                                )
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap(px(4.))
                                        .child(tier_badge(acc.tier_label(), palette))
                                        .when_some(
                                            acc.quota.as_ref().and_then(|q| q.short_issue_badge()),
                                            |el, badge_label| {
                                                let is_warn =
                                                    badge_label == "需验证" || badge_label == "地区受限";
                                                el.child(
                                                    div()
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
                                                        .child(badge_label),
                                                )
                                            },
                                        ),
                                ),
                        ),
                )
                .child(
                    div()
                        .w(px(150.))
                        .child(quota_summary_badge(w_pct, h_pct, palette)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(11.5))
                        .text_color(if proxy.is_some() {
                            palette.text_secondary
                        } else {
                            palette.status_err
                        })
                        .truncate()
                        .child(proxy_desc),
                )
                .child(
                    h_flex()
                        .w(px(358.))
                        .justify_end()
                        .items_center()
                        .gap(px(5.))
                        .child(
                            h_flex()
                                .id(SharedString::from(format!("tbl-exp-{}", acc.id)))
                                .items_center()
                                .justify_center()
                                .size(px(24.))
                                .rounded_md()
                                .border_1()
                                .border_color(palette.border)
                                .bg(palette.card_solid_bg)
                                .cursor_pointer()
                                .hover(|s| s.bg(palette.subtle_bg))
                                .on_click(move |_, _, cx| {
                                    let id = aid_exp.clone();
                                    let _ = this_exp.update(cx, |w, cx| {
                                        w.open_export_single_modal(id, cx);
                                    });
                                })
                                .child(lucide_icon(
                                    CatalogIcon::Download,
                                    11.5,
                                    palette.text_secondary,
                                )),
                        )
                        .child(
                            h_flex()
                                .id(SharedString::from(format!("tbl-br-{}", acc.id)))
                                .items_center()
                                .justify_center()
                                .size(px(24.))
                                .rounded_md()
                                .border_1()
                                .border_color(if has_bound_browser && can_open_browser {
                                    palette.status_ok.opacity(0.45)
                                } else {
                                    palette.border
                                })
                                .bg(if has_bound_browser && can_open_browser {
                                    palette.ok_tint
                                } else {
                                    palette.card_solid_bg
                                })
                                .cursor(if can_open_browser {
                                    CursorStyle::PointingHand
                                } else {
                                    CursorStyle::Arrow
                                })
                                .opacity(if can_open_browser { 1.0 } else { 0.38 })
                                .on_click(move |_, _, cx| {
                                    if !can_open_browser {
                                        return;
                                    }
                                    let id = aid_br.clone();
                                    let _ = this_br.update(cx, |w, cx| {
                                        w.trigger_open_account_browser(id, None, cx);
                                    });
                                })
                                .child(lucide_icon(
                                    CatalogIcon::Globe,
                                    11.5,
                                    if has_bound_browser && can_open_browser {
                                        palette.status_ok
                                    } else {
                                        palette.text_secondary
                                    },
                                )),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("tbl-ref-{}", acc.id)))
                                .px(px(7.))
                                .py(px(4.))
                                .rounded_md()
                                .border_1()
                                .border_color(palette.border)
                                .cursor(if can_refresh {
                                    CursorStyle::PointingHand
                                } else {
                                    CursorStyle::Arrow
                                })
                                .opacity(if can_refresh { 1.0 } else { 0.4 })
                                .text_size(px(11.))
                                .text_color(palette.text_secondary)
                                .on_click(move |_, _, cx| {
                                    if !can_refresh {
                                        return;
                                    }
                                    let id = aid_ref.clone();
                                    let _ = this_ref
                                        .update(cx, |w, cx| w.trigger_refresh_quota(id, cx));
                                })
                                .child("刷新"),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("tbl-probe-ban-{}", acc.id)))
                                .px(px(7.))
                                .py(px(4.))
                                .rounded_md()
                                .border_1()
                                .border_color(if tbl_ban_armed {
                                    palette.status_warn
                                } else {
                                    palette.border
                                })
                                .bg(if tbl_ban_armed {
                                    palette.warn_tint
                                } else {
                                    palette.card_solid_bg
                                })
                                .cursor(if can_refresh {
                                    CursorStyle::PointingHand
                                } else {
                                    CursorStyle::Arrow
                                })
                                .opacity(if can_refresh { 1.0 } else { 0.4 })
                                .text_size(px(11.))
                                .text_color(if tbl_ban_armed {
                                    palette.status_warn
                                } else {
                                    palette.text_secondary
                                })
                                .on_click(move |_, _, cx| {
                                    if !can_refresh {
                                        return;
                                    }
                                    let id = aid_probe_ban.clone();
                                    let _ = this_probe_ban.update(cx, |w, cx| {
                                        if w.ban_probe_confirm_account_id.as_deref() == Some(&id) {
                                            w.ban_probe_confirm_account_id = None;
                                            w.send_cmd(BackendCmd::ProbeSingleBan(id));
                                        } else {
                                            w.ban_probe_confirm_account_id = Some(id);
                                        }
                                        cx.notify();
                                    });
                                })
                                .child(if tbl_ban_armed { "确认?" } else { "验封" }),
                        )
                        .child(if is_auth_expired {
                            div()
                                .id(SharedString::from(format!("tbl-reauth-{}", acc.id)))
                                .px(px(8.))
                                .py(px(4.))
                                .rounded_md()
                                .bg(palette.status_err)
                                .cursor_pointer()
                                .hover(|s| s.opacity(0.9))
                                .text_size(px(11.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.primary_fg)
                                .on_click(move |_, window, cx| {
                                    let id = aid_reauth_tbl.clone();
                                    let _ = this_reauth_tbl.update(cx, |w, cx| {
                                        w.open_reauth_modal_for_account(&id, window, cx);
                                    });
                                })
                                .child("重新授权")
                                .into_any_element()
                        } else if is_validation && can_open_browser {
                            div()
                                .id(SharedString::from(format!("tbl-ver-{}", acc.id)))
                                .px(px(8.))
                                .py(px(4.))
                                .rounded_md()
                                .bg(palette.brand_gradient())
                                .cursor_pointer()
                                .text_size(px(11.))
                                .text_color(palette.primary_fg)
                                .on_click(move |_, _, cx| {
                                    let id = aid_ver.clone();
                                    let _ = this_ver.update(cx, |w, cx| {
                                        w.trigger_verify_account_in_browser(id, cx);
                                    });
                                })
                                .child("过验证")
                                .into_any_element()
                        } else if is_location && can_open_browser {
                            div()
                                .id(SharedString::from(format!("tbl-reg-{}", acc.id)))
                                .px(px(8.))
                                .py(px(4.))
                                .rounded_md()
                                .border_1()
                                .border_color(palette.status_warn.opacity(0.5))
                                .bg(palette.warn_tint)
                                .cursor_pointer()
                                .text_size(px(11.))
                                .text_color(palette.status_warn)
                                .on_click(move |_, _, cx| {
                                    let id = aid_reg.clone();
                                    let _ = this_reg.update(cx, |w, cx| {
                                        w.trigger_change_region_in_browser(id, cx);
                                    });
                                })
                                .child("去改区")
                                .into_any_element()
                        } else if is_banned && can_open_browser {
                            div()
                                .id(SharedString::from(format!("tbl-app-{}", acc.id)))
                                .px(px(8.))
                                .py(px(4.))
                                .rounded_md()
                                .border_1()
                                .border_color(palette.status_err.opacity(0.45))
                                .bg(palette.err_tint)
                                .cursor_pointer()
                                .text_size(px(11.))
                                .text_color(palette.status_err)
                                .on_click(move |_, _, cx| {
                                    let id = aid_app.clone();
                                    let _ = this_app.update(cx, |w, cx| {
                                        w.trigger_open_account_browser(
                                            id,
                                            Some(crate::core::browser::APPEAL_URL.into()),
                                            cx,
                                        );
                                    });
                                })
                                .child("去申诉")
                                .into_any_element()
                        } else {
                            div()
                                .id(SharedString::from(format!("tbl-agy-{}", acc.id)))
                                .px(px(8.))
                                .py(px(4.))
                                .rounded_md()
                                .bg(if can_switch {
                                    palette.brand_gradient()
                                } else {
                                    palette.subtle_bg.into()
                                })
                                .cursor(if can_switch {
                                    CursorStyle::PointingHand
                                } else {
                                    CursorStyle::Arrow
                                })
                                .opacity(if can_switch { 1.0 } else { 0.45 })
                                .text_size(px(11.))
                                .text_color(if can_switch {
                                    palette.primary_fg
                                } else {
                                    palette.text_muted
                                })
                                .on_click(move |_, _, cx| {
                                    if !can_switch {
                                        return;
                                    }
                                    let id = aid_agy.clone();
                                    let _ = this_agy.update(cx, |w, cx| {
                                        w.trigger_switch(id, SwitchTarget::Agy, false, false, cx);
                                    });
                                })
                                .child("切 CLI")
                                .into_any_element()
                        })
                        .child(
                            div()
                                .id(SharedString::from(format!("tbl-ide-{}", acc.id)))
                                .px(px(7.))
                                .py(px(4.))
                                .rounded_md()
                                .border_1()
                                .border_color(if tbl_ide_armed {
                                    palette.status_warn
                                } else {
                                    palette.border
                                })
                                .bg(if tbl_ide_armed {
                                    palette.warn_tint
                                } else {
                                    palette.card_solid_bg
                                })
                                .cursor(if can_switch_ide {
                                    CursorStyle::PointingHand
                                } else {
                                    CursorStyle::Arrow
                                })
                                .opacity(if can_switch_ide { 1.0 } else { 0.45 })
                                .text_size(px(11.))
                                .text_color(if tbl_ide_armed {
                                    palette.status_warn
                                } else {
                                    palette.text_primary
                                })
                                .on_click(move |_, _, cx| {
                                    if !can_switch_ide {
                                        return;
                                    }
                                    let id = aid_ide.clone();
                                    let _ = this_ide.update(cx, |w, cx| {
                                        w.request_ide_switch_with_confirm(id, cx);
                                    });
                                })
                                .child(if is_active {
                                    "当前"
                                } else if tbl_ide_armed {
                                    "确认?"
                                } else {
                                    "切 IDE"
                                }),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("tbl-dis-{}", acc.id)))
                                .px(px(7.))
                                .py(px(4.))
                                .rounded_md()
                                .border_1()
                                .border_color(if tbl_disabled {
                                    palette.status_ok.opacity(0.45)
                                } else {
                                    palette.border
                                })
                                .bg(if tbl_disabled {
                                    palette.ok_tint
                                } else {
                                    palette.card_solid_bg
                                })
                                .cursor_pointer()
                                .text_size(px(11.))
                                .text_color(if tbl_disabled {
                                    palette.status_ok
                                } else {
                                    palette.text_secondary
                                })
                                .on_click(move |_, _, cx| {
                                    let id = aid_dis.clone();
                                    let _ = this_dis.update(cx, |w, _| {
                                        w.send_cmd(BackendCmd::ToggleAccountDisabled {
                                            account_id: id,
                                            disabled: !tbl_disabled,
                                        });
                                    });
                                })
                                .child(if tbl_disabled { "启用" } else { "停用" }),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("tbl-det-{}", acc.id)))
                                .px(px(7.))
                                .py(px(4.))
                                .rounded_md()
                                .border_1()
                                .border_color(palette.border)
                                .cursor_pointer()
                                .text_size(px(11.))
                                .text_color(palette.text_secondary)
                                .on_click(move |_, window, cx| {
                                    let id = aid_det.clone();
                                    let _ = this_det.update(cx, |w, cx| {
                                        w.open_account_manage_modal(id, window, cx);
                                    });
                                })
                                .child("管理"),
                        ),
                ),
        );
    }

    table
}

/// 「账号 → 自动接力与巡检」子页：收拢原「前端注入」的自动接力策略与原「设置」的定时巡检，全部即时生效、零废话。
fn render_auto_relay_view(
    ws: &Workspace,
    this: &Entity<Workspace>,
    palette: &Palette,
) -> impl IntoElement {
    let as_enabled = ws.settings.auto_switch_enabled;
    let is_auto = ws.settings.auto_switch_mode.eq_ignore_ascii_case("auto");
    let trigger_pct = ws.settings.auto_switch_trigger_pct;
    let group_val = ws.settings.auto_switch_quota_group.clone();
    let idle_grace = ws.settings.auto_switch_idle_grace_secs;
    let fallback_pool = ws.settings.auto_switch_fallback_pool;
    let cd_secs = ws.settings.auto_switch_cooldown_secs;

    let auto_ref_enabled = ws.settings.quota_auto_refresh_enabled;
    let ref_mins = ws.settings.quota_auto_refresh_interval_mins;
    let ref_scope = ws.settings.quota_auto_refresh_scope.clone();

    let ordered_accounts: Vec<&AccountRecord> = ws
        .settings
        .auto_switch_order
        .iter()
        .filter_map(|id| ws.accounts.iter().find(|a| &a.id == id))
        .collect();
    let mut order_chain = h_flex()
        .flex_1()
        .min_w_0()
        .flex_wrap()
        .items_center()
        .gap(px(6.));
    if ordered_accounts.is_empty() {
        order_chain = order_chain.child(
            div()
                .text_size(px(11.5))
                .text_color(palette.text_muted)
                .child("未编排固定顺位（按健康余量自动排序）"),
        );
    } else {
        for (idx, acc) in ordered_accounts.iter().take(5).enumerate() {
            let name = if acc.cli_alias.trim().is_empty() {
                acc.short_label()
            } else {
                acc.cli_alias.trim().to_string()
            };
            if idx > 0 {
                order_chain = order_chain.child(
                    div()
                        .text_size(px(11.))
                        .text_color(palette.text_faint)
                        .child("→"),
                );
            }
            order_chain = order_chain.child(
                div()
                    .px(px(8.))
                    .py(px(2.5))
                    .rounded_md()
                    .bg(if idx == 0 {
                        palette.indigo_tint
                    } else {
                        palette.subtle_bg
                    })
                    .text_size(px(11.))
                    .font_weight(if idx == 0 {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(if idx == 0 {
                        palette.accent_indigo
                    } else {
                        palette.text_secondary
                    })
                    .child(format!("#{} {name}", idx + 1)),
            );
        }
        if ordered_accounts.len() > 5 {
            order_chain = order_chain.child(
                div()
                    .text_size(px(11.))
                    .text_color(palette.text_muted)
                    .child(format!("+{}", ordered_accounts.len() - 5)),
            );
        }
    }

    let make_pills = |id_prefix: &'static str,
                      opts: &[(&'static str, &'static str)],
                      current: &str,
                      on_pick: fn(&mut Workspace, String)| {
        let mut track = pill_track(palette);
        for (idx, (val, label)) in opts.iter().enumerate() {
            let active = current.eq_ignore_ascii_case(val);
            let this_p = this.clone();
            let v = (*val).to_string();
            track = track.child(
                div()
                    .id((id_prefix, idx))
                    .px(px(9.))
                    .py(px(4.))
                    .rounded_md()
                    .bg(if active {
                        palette.card_solid_bg
                    } else {
                        Hsla::transparent_black()
                    })
                    .cursor_pointer()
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
                        let val_c = v.clone();
                        let _ = this_p.update(cx, |w, cx| {
                            on_pick(w, val_c);
                            w.send_cmd(BackendCmd::SaveSettings(w.settings.clone()));
                            cx.notify();
                        });
                    })
                    .child(*label),
            );
        }
        track
    };

    let make_num_pills = |id_prefix: &'static str,
                          opts: &[(u64, &'static str)],
                          current: u64,
                          on_pick: fn(&mut Workspace, u64)| {
        let mut track = pill_track(palette);
        for (idx, (val, label)) in opts.iter().enumerate() {
            let active = current == *val;
            let this_p = this.clone();
            let v = *val;
            track = track.child(
                div()
                    .id((id_prefix, idx))
                    .px(px(9.))
                    .py(px(4.))
                    .rounded_md()
                    .bg(if active {
                        palette.card_solid_bg
                    } else {
                        Hsla::transparent_black()
                    })
                    .cursor_pointer()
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
                        let _ = this_p.update(cx, |w, cx| {
                            on_pick(w, v);
                            w.send_cmd(BackendCmd::SaveSettings(w.settings.clone()));
                            cx.notify();
                        });
                    })
                    .child(*label),
            );
        }
        track
    };

    let this_as_tog = this.clone();
    let this_fb_tog = this.clone();
    let this_open_order = this.clone();
    let this_ref_tog = this.clone();

    v_flex()
        .id("accounts-autorelay-scroll")
        .size_full()
        .min_h_0()
        .overflow_y_scroll()
        .gap(px(14.))
        .pr(px(4.))
        .pb(px(16.))
        // 卡片 1：低余量自动接力
        .child(
            section_card(palette)
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .child(section_title(CatalogIcon::Zap, "低余量自动接力", palette))
                        .child(
                            div()
                                .id("ar-enable-toggle")
                                .cursor_pointer()
                                .on_click(move |_, _, cx| {
                                    let _ = this_as_tog.update(cx, |w, cx| {
                                        w.settings.auto_switch_enabled =
                                            !w.settings.auto_switch_enabled;
                                        w.send_cmd(BackendCmd::SaveSettings(w.settings.clone()));
                                        cx.notify();
                                    });
                                })
                                .child(toggle_switch(as_enabled, palette)),
                        ),
                )
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .child("执行模式"),
                        )
                        .child(make_pills(
                            "ar-mode",
                            &[("prompt", "半自动提醒"), ("auto", "全自动切换")],
                            if is_auto { "auto" } else { "prompt" },
                            |w, v| w.settings.auto_switch_mode = v,
                        )),
                )
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .child("触发阈值"),
                        )
                        .child(make_num_pills(
                            "ar-trig",
                            &[
                                (5, "5%"),
                                (10, "10%"),
                                (15, "15%"),
                                (20, "20%"),
                                (30, "30%"),
                            ],
                            trigger_pct.max(0) as u64,
                            |w, v| w.settings.auto_switch_trigger_pct = v as i32,
                        )),
                )
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .child("监控分组"),
                        )
                        .child(make_pills(
                            "ar-grp",
                            &[
                                ("any", "任意组"),
                                ("gemini", "Gemini"),
                                ("claude", "Claude"),
                                ("both", "双组耗尽"),
                            ],
                            &group_val,
                            |w, v| w.settings.auto_switch_quota_group = v,
                        )),
                )
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .child("空闲缓冲"),
                        )
                        .child(make_num_pills(
                            "ar-grace",
                            &[(3, "3s"), (5, "5s"), (10, "10s"), (15, "15s")],
                            idle_grace,
                            |w, v| w.settings.auto_switch_idle_grace_secs = v,
                        )),
                )
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .child("换号冷却"),
                        )
                        .child(make_num_pills(
                            "ar-cd",
                            &[(60, "1 分"), (180, "3 分"), (300, "5 分"), (600, "10 分")],
                            cd_secs,
                            |w, v| w.settings.auto_switch_cooldown_secs = v,
                        )),
                )
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .child("队列耗尽自动候补"),
                        )
                        .child(
                            div()
                                .id("ar-fallback-toggle")
                                .cursor_pointer()
                                .on_click(move |_, _, cx| {
                                    let _ = this_fb_tog.update(cx, |w, cx| {
                                        w.settings.auto_switch_fallback_pool =
                                            !w.settings.auto_switch_fallback_pool;
                                        w.send_cmd(BackendCmd::SaveSettings(w.settings.clone()));
                                        cx.notify();
                                    });
                                })
                                .child(toggle_switch(fallback_pool, palette)),
                        ),
                )
                .child(
                    h_flex()
                        .w_full()
                        .pt(px(10.))
                        .border_t_1()
                        .border_color(palette.divider)
                        .items_center()
                        .justify_between()
                        .gap(px(10.))
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(px(12.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette.text_secondary)
                                        .child("接力顺位"),
                                )
                                .child(order_chain),
                        )
                        .child(
                            div()
                                .id("ar-edit-order-btn")
                                .flex_shrink_0()
                                .px(px(10.))
                                .py(px(4.5))
                                .rounded_lg()
                                .bg(palette.indigo_tint)
                                .border_1()
                                .border_color(palette.accent_indigo.opacity(0.38))
                                .cursor_pointer()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.accent_indigo)
                                .on_click(move |_, window, cx| {
                                    let _ = this_open_order.update(cx, |w, cx| {
                                        w.open_relay_order_modal(window, cx);
                                    });
                                })
                                .child("编排顺位"),
                        ),
                ),
        )
        // 卡片 2：定时状态巡检
        .child(
            section_card(palette)
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .child(section_title(CatalogIcon::RefreshCw, "定时状态巡检", palette))
                        .child(
                            div()
                                .id("ar-ref-toggle")
                                .cursor_pointer()
                                .on_click(move |_, _, cx| {
                                    let _ = this_ref_tog.update(cx, |w, cx| {
                                        w.settings.quota_auto_refresh_enabled =
                                            !w.settings.quota_auto_refresh_enabled;
                                        w.send_cmd(BackendCmd::SaveSettings(w.settings.clone()));
                                        cx.notify();
                                    });
                                })
                                .child(toggle_switch(auto_ref_enabled, palette)),
                        ),
                )
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .child("巡检周期"),
                        )
                        .child(make_num_pills(
                            "ar-ref-int",
                            &[
                                (60, "1 小时"),
                                (120, "2 小时"),
                                (180, "3 小时"),
                                (360, "6 小时"),
                            ],
                            ref_mins,
                            |w, v| w.settings.quota_auto_refresh_interval_mins = v,
                        )),
                )
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .child("巡检范围"),
                        )
                        .child(make_pills(
                            "ar-ref-scope",
                            &[
                                ("non_banned", "全部非封禁"),
                                ("healthy", "仅健康"),
                                ("paid", "仅付费"),
                            ],
                            &ref_scope,
                            |w, v| w.settings.quota_auto_refresh_scope = v,
                        )),
                ),
        )
}
