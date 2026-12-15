//! 独立一级页面「ACP」（多账号独立代理 ACP 聚合路由）：
//! 精简 3 卡片布局：
//! 1. ACP 服务：统一总开关、跟随「账号」页的接力顺位预览（可直达调整）、按需展开的自检与在线会话；
//! 2. 路由与护栏：调度策略、耗尽自动切换、额度止损线、跳过工具审批；
//! 3. 客户端接入：主流客户端一键写入与紧凑配置片段。

use gpui_kit::StatefulInteractiveElement as _;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::core::mcp_runner::account_min_effective_quota_pct;
use crate::core::models::AccountRecord;
use crate::daemon::BackendCmd;
use crate::ui::assets::{CatalogIcon, lucide_icon};
use crate::ui::palette::Palette;
use crate::ui::widgets::{status_dot, toggle_switch};
use crate::ui::workspace::{NavTab, SettingsSection, ToastKind, Workspace};

pub fn render(
    ws: &Workspace,
    this: &Entity<Workspace>,
    palette: &Palette,
) -> impl IntoElement {
    let now = chrono::Utc::now().timestamp();
    let acp_enabled = ws.settings.acp_enabled;
    let floor_pct = ws.settings.acp_quota_floor_pct.clamp(0, 80);
    let is_sequential = !ws.settings.acp_strategy.eq_ignore_ascii_case("spread");
    let auto_failover = ws.settings.acp_auto_failover;
    let skip_perms = ws.settings.acp_dangerously_skip_permissions;
    let self_testing = ws.acp_self_testing;

    let card_shell = || {
        v_flex()
            .w_full()
            .p(px(16.))
            .gap(px(12.))
            .rounded_2xl()
            .bg(palette.card_bg)
            .border_1()
            .border_color(palette.border)
            .shadow(palette.card_shadow(false))
    };

    let section_header = |icon: CatalogIcon, title: &'static str| {
        h_flex()
            .items_center()
            .gap(px(7.))
            .child(lucide_icon(icon, 14., palette.accent_indigo))
            .child(
                div()
                    .text_size(px(13.5))
                    .font_weight(FontWeight::BOLD)
                    .text_color(palette.text_primary)
                    .child(title),
            )
    };

    // 1. 严格复用「账号」页全局健康状态与 auto_switch_order 顺位
    let mut healthy_accounts: Vec<&AccountRecord> = ws
        .accounts
        .iter()
        .filter(|a| ws.is_account_healthy(a))
        .collect();
    healthy_accounts.sort_by(|a, b| {
        let key = |acc: &AccountRecord| {
            let qpos = ws
                .settings
                .auto_switch_order
                .iter()
                .position(|id| id == &acc.id)
                .unwrap_or(usize::MAX);
            let tier_r: u8 = match acc.tier_label() {
                "ULTRA" => 0,
                "PRO" => 1,
                "FREE" => 2,
                _ => 3,
            };
            (qpos, tier_r, acc.email.to_ascii_lowercase())
        };
        key(a).cmp(&key(b))
    });

    let total_healthy = healthy_accounts.len();
    let live_procs = ws.acp_live_sessions.len();
    let live_total_sessions: usize = ws.acp_live_sessions.iter().map(|s| s.total_sessions).sum();
    let order_expanded = ws.acp_order_expanded;

    // 2. 当前首选账号（队列中首个未触达止损线的健康号；若全部触达则取队首）
    let current_pick: Option<(usize, &AccountRecord, Option<i32>, bool)> = healthy_accounts
        .iter()
        .enumerate()
        .map(|(idx, acc)| {
            let min_pct = account_min_effective_quota_pct(acc, now);
            let below_floor = floor_pct > 0 && min_pct.is_some_and(|p| p <= floor_pct);
            (idx, *acc, min_pct, below_floor)
        })
        .find(|(_, _, _, below)| !*below)
        .or_else(|| {
            healthy_accounts.first().map(|acc| {
                let min_pct = account_min_effective_quota_pct(acc, now);
                let below_floor = floor_pct > 0 && min_pct.is_some_and(|p| p <= floor_pct);
                (0, *acc, min_pct, below_floor)
            })
        });

    let current_pick_idx = current_pick.map(|(i, _, _, _)| i);
    let current_account_view = if let Some((idx, acc, min_pct, below_floor)) = current_pick {
        let display_name = if acc.cli_alias.trim().is_empty() {
            ws.display_email(&acc.email)
        } else {
            format!(
                "{} · {}",
                acc.cli_alias.trim(),
                ws.display_email(&acc.email)
            )
        };
        let pct_label = min_pct.map(|p| format!("{p}%")).unwrap_or_else(|| "--".into());
        h_flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(8.))
            .child(
                h_flex()
                    .min_w_0()
                    .items_center()
                    .gap(px(6.))
                    .px(px(9.))
                    .py(px(3.5))
                    .rounded_lg()
                    .bg(if below_floor {
                        palette.warn_tint
                    } else {
                        palette.subtle_bg
                    })
                    .border_1()
                    .border_color(if below_floor {
                        palette.status_warn.opacity(0.45)
                    } else {
                        palette.border
                    })
                    .child(status_dot(
                        if below_floor {
                            palette.status_warn
                        } else {
                            palette.status_ok
                        },
                        !below_floor,
                        6.,
                    ))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text_muted)
                            .child(format!("#{}", idx + 1)),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text_primary)
                            .child(display_name),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(11.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if below_floor {
                                palette.status_warn
                            } else {
                                palette.text_secondary
                            })
                            .child(pct_label),
                    ),
            )
            .when(total_healthy > 1, |el| {
                el.child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(11.))
                        .text_color(palette.text_muted)
                        .child(format!("共 {total_healthy} 号")),
                )
            })
    } else {
        h_flex().flex_1().min_w_0().items_center().child(
            div()
                .text_size(px(11.5))
                .text_color(palette.text_muted)
                .child("暂无可用健康账号"),
        )
    };

    // 展开态：完整顺位可滚动列表
    let mut full_order_list = v_flex()
        .id("acp-full-order-scroll")
        .w_full()
        .max_h(px(220.))
        .overflow_y_scroll()
        .gap(px(4.))
        .pt(px(8.))
        .border_t_1()
        .border_color(palette.divider);
    if order_expanded {
        for (idx, acc) in healthy_accounts.iter().enumerate() {
            let min_pct = account_min_effective_quota_pct(acc, now);
            let below_floor = floor_pct > 0 && min_pct.is_some_and(|p| p <= floor_pct);
            let is_current = current_pick_idx == Some(idx);
            let pct_label = min_pct.map(|p| format!("{p}%")).unwrap_or_else(|| "--".into());
            let label = if acc.cli_alias.trim().is_empty() {
                ws.display_email(&acc.email)
            } else {
                format!(
                    "{} · {}",
                    acc.cli_alias.trim(),
                    ws.display_email(&acc.email)
                )
            };
            full_order_list = full_order_list.child(
                h_flex()
                    .w_full()
                    .px(px(10.))
                    .py(px(5.5))
                    .rounded_lg()
                    .bg(if is_current {
                        palette.card_solid_bg
                    } else {
                        palette.subtle_bg
                    })
                    .border_1()
                    .border_color(if is_current {
                        palette.border_strong
                    } else {
                        palette.border
                    })
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(7.))
                            .child(status_dot(
                                if below_floor {
                                    palette.status_warn
                                } else if is_current {
                                    palette.status_ok
                                } else {
                                    palette.text_faint
                                },
                                is_current && !below_floor,
                                5.5,
                            ))
                            .child(
                                div()
                                    .w(px(28.))
                                    .flex_shrink_0()
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.text_muted)
                                    .child(format!("#{}", idx + 1)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(11.5))
                                    .font_weight(if is_current {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(palette.text_primary)
                                    .child(label),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(6.))
                            .when(is_current, |el| {
                                el.child(
                                    div()
                                        .px(px(6.))
                                        .py(px(1.5))
                                        .rounded_md()
                                        .bg(palette.ok_tint)
                                        .text_size(px(10.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(palette.status_ok)
                                        .child("当前"),
                                )
                            })
                            .when(below_floor, |el| {
                                el.child(
                                    div()
                                        .px(px(6.))
                                        .py(px(1.5))
                                        .rounded_md()
                                        .bg(palette.warn_tint)
                                        .text_size(px(10.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette.status_warn)
                                        .child("触达止损"),
                                )
                            })
                            .child(
                                div()
                                    .px(px(5.5))
                                    .py(px(1.5))
                                    .rounded_md()
                                    .bg(palette.subtle_bg)
                                    .text_size(px(10.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_muted)
                                    .child(acc.tier_label().to_string()),
                            )
                            .child(
                                div()
                                    .w(px(34.))
                                    .text_right()
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if below_floor {
                                        palette.status_warn
                                    } else {
                                        palette.text_secondary
                                    })
                                    .child(pct_label),
                            ),
                    ),
            );
        }
    }

    // 3. 策略分段胶囊
    let this_strat_seq = this.clone();
    let this_strat_spread = this.clone();
    let strategy_pills = h_flex()
        .p(px(3.))
        .rounded_lg()
        .bg(palette.subtle_bg)
        .border_1()
        .border_color(palette.border)
        .gap(px(2.))
        .child(
            div()
                .id("acp-strategy-sequential")
                .px(px(10.))
                .py(px(4.))
                .rounded_md()
                .bg(if is_sequential {
                    palette.card_solid_bg
                } else {
                    gpui_kit::transparent_black()
                })
                .text_size(px(11.5))
                .font_weight(if is_sequential {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if is_sequential {
                    palette.accent_indigo
                } else {
                    palette.text_secondary
                })
                .cursor_pointer()
                .on_click(move |_, _, cx| {
                    let _ = this_strat_seq.update(cx, |w, cx| {
                        let mut next = w.settings.clone();
                        next.acp_strategy = "sequential".to_string();
                        w.settings = next.clone();
                        w.send_cmd(BackendCmd::SaveSettings(next));
                        cx.notify();
                    });
                })
                .child("顺位接力"),
        )
        .child(
            div()
                .id("acp-strategy-spread")
                .px(px(10.))
                .py(px(4.))
                .rounded_md()
                .bg(if !is_sequential {
                    palette.card_solid_bg
                } else {
                    gpui_kit::transparent_black()
                })
                .text_size(px(11.5))
                .font_weight(if !is_sequential {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if !is_sequential {
                    palette.accent_indigo
                } else {
                    palette.text_secondary
                })
                .cursor_pointer()
                .on_click(move |_, _, cx| {
                    let _ = this_strat_spread.update(cx, |w, cx| {
                        let mut next = w.settings.clone();
                        next.acp_strategy = "spread".to_string();
                        w.settings = next.clone();
                        w.send_cmd(BackendCmd::SaveSettings(next));
                        cx.notify();
                    });
                })
                .child("并发分散"),
        );

    // 4. 额度止损线分段胶囊
    let floor_opts: &[(i32, &str)] = &[
        (0, "关闭"),
        (10, "10%"),
        (15, "15%"),
        (20, "20%"),
        (30, "30%"),
    ];
    let mut floor_pills = h_flex()
        .p(px(3.))
        .rounded_lg()
        .bg(palette.subtle_bg)
        .border_1()
        .border_color(palette.border)
        .gap(px(2.));
    for (idx, (val, label)) in floor_opts.iter().enumerate() {
        let active = floor_pct == *val;
        let this_f = this.clone();
        let next_v = *val;
        floor_pills = floor_pills.child(
            div()
                .id(("acp-floor-pill", idx))
                .px(px(9.))
                .py(px(4.))
                .rounded_md()
                .bg(if active {
                    palette.card_solid_bg
                } else {
                    gpui_kit::transparent_black()
                })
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
                .cursor_pointer()
                .on_click(move |_, _, cx| {
                    let _ = this_f.update(cx, |w, cx| {
                        let mut next = w.settings.clone();
                        next.acp_quota_floor_pct = next_v;
                        w.settings = next.clone();
                        w.send_cmd(BackendCmd::SaveSettings(next));
                        cx.notify();
                    });
                })
                .child(*label),
        );
    }

    // 5. 客户端一键接入行（简洁：状态点 + 名称 + 路径 + 操作按钮）
    let client_row = |id_prefix: &'static str,
                      title: &'static str,
                      path: String,
                      installed: bool,
                      can_remove: bool,
                      target: &'static str| {
        let this_install = this.clone();
        let this_uninstall = this.clone();
        h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap(px(12.))
            .px(px(12.))
            .py(px(9.))
            .rounded_xl()
            .bg(palette.subtle_bg)
            .border_1()
            .border_color(if installed {
                palette.status_ok.opacity(0.35)
            } else {
                palette.border
            })
            .child(
                h_flex()
                    .min_w_0()
                    .flex_1()
                    .items_center()
                    .gap(px(9.))
                    .child(status_dot(
                        if installed {
                            palette.status_ok
                        } else {
                            palette.text_faint
                        },
                        installed,
                        7.,
                    ))
                    .child(
                        v_flex()
                            .min_w_0()
                            .flex_1()
                            .gap(px(1.5))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.text_primary)
                                    .child(if installed {
                                        format!("{title} · 已接入")
                                    } else {
                                        title.to_string()
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(palette.text_muted)
                                    .truncate()
                                    .child(path),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div()
                            .id((id_prefix, 1usize))
                            .px(px(10.))
                            .py(px(5.))
                            .rounded_lg()
                            .bg(palette.indigo_tint)
                            .border_1()
                            .border_color(palette.accent_indigo.opacity(0.38))
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.accent_indigo)
                            .cursor_pointer()
                            .hover(|s| s.opacity(0.88))
                            .on_click(move |_, _, cx| {
                                let _ = this_install.update(cx, |w, _| {
                                    w.send_cmd(BackendCmd::InstallAcpClient(target.to_string()));
                                });
                            })
                            .child(if target == "orca" {
                                if can_remove { "刷新托管" } else { "启用托管" }
                            } else if installed {
                                "更新"
                            } else {
                                "写入"
                            }),
                    )
                    .when(can_remove, |el| {
                        el.child(
                            div()
                                .id((id_prefix, 2usize))
                                .px(px(9.))
                                .py(px(5.))
                                .rounded_lg()
                                .bg(palette.card_solid_bg)
                                .border_1()
                                .border_color(palette.border)
                                .text_size(px(11.5))
                                .text_color(palette.text_muted)
                                .cursor_pointer()
                                .hover(|s| s.border_color(palette.status_err))
                                .on_click(move |_, _, cx| {
                                    let _ = this_uninstall.update(cx, |w, _| {
                                        w.send_cmd(BackendCmd::UninstallAcpClient(
                                            target.to_string(),
                                        ));
                                    });
                                })
                                .child(if target == "orca" { "关闭" } else { "移除" }),
                        )
                    }),
            )
    };

    // 6. 代码片段 Tab（社区热门客户端 + Remote SSH + 启动命令 + AI 配置词）
    let remote_ssh_snippet = "# 1. 本机加密导出同步包并传至 Linux VPS / ARM64 平板\n\
agy-route-cli bundle export ./sync.agybundle\n\
scp ./sync.agybundle user@your-linux-host:~/\n\
\n\
# 2. 远端导入并按需启动无头代理守护（也可省略 daemon，acp 会按需内嵌桥接）\n\
ssh user@your-linux-host \"agy-route-cli bundle import ~/sync.agybundle && agy-route-cli acp-test\"\n\
\n\
# 3. 本地 T3 Code / Zed / OpenClaw 经 SSH 透传 stdio 操控远端 2ACP\n\
ssh -T -o BatchMode=yes user@your-linux-host \"agy-route-cli acp\""
        .to_string();
    let snippet_tabs = [
        ("T3 Code", ws.acp_config.t3code_snippet.clone()),
        ("OpenClaw / acpx", ws.acp_config.acpx_snippet.clone()),
        ("Zed", ws.acp_config.zed_snippet.clone()),
        ("Remote SSH", remote_ssh_snippet),
        ("启动命令", ws.acp_config.command_line_preview.clone()),
        ("AI 配置词", ws.acp_config.ai_setup_prompt.clone()),
    ];
    let active_snip_idx = ws.acp_snippet_tab.min(snippet_tabs.len() - 1);
    let active_snip_text = snippet_tabs[active_snip_idx].1.clone();
    let this_copy_snip = this.clone();
    let this_open_sync = this.clone();

    let mut snip_tab_bar = h_flex().flex_wrap().items_center().gap(px(4.));
    for (idx, (label, _)) in snippet_tabs.iter().enumerate() {
        let active = idx == active_snip_idx;
        let this_t = this.clone();
        snip_tab_bar = snip_tab_bar.child(
            div()
                .id(("acp-snip-tab", idx))
                .px(px(9.))
                .py(px(4.))
                .rounded_lg()
                .bg(if active {
                    palette.indigo_tint
                } else {
                    palette.subtle_bg
                })
                .text_size(px(11.))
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
                .cursor_pointer()
                .on_click(move |_, _, cx| {
                    let _ = this_t.update(cx, |w, cx| {
                        w.acp_snippet_tab = idx;
                        cx.notify();
                    });
                })
                .child(*label),
        );
    }

    // 7. 在线活跃会话（仅在有外部客户端连入时显示）
    let mut live_list = v_flex().w_full().gap(px(6.));
    for (idx, snap) in ws.acp_live_sessions.iter().enumerate() {
        let client_label = if snap.client_name.trim().is_empty() {
            "ACP 客户端".to_string()
        } else if snap.client_version.trim().is_empty() {
            snap.client_name.clone()
        } else {
            format!("{} v{}", snap.client_name, snap.client_version)
        };
        let uptime_s = (now - snap.started_at).max(0);
        let mut backend_chips = h_flex().flex_wrap().gap(px(6.));
        for b in &snap.active_backends {
            let name = ws.display_short_label(&b.account_alias, &b.account_email);
            backend_chips = backend_chips.child(
                div()
                    .px(px(7.))
                    .py(px(2.))
                    .rounded_md()
                    .bg(if b.rate_limited {
                        palette.warn_tint
                    } else {
                        palette.indigo_tint
                    })
                    .text_size(px(11.))
                    .text_color(if b.rate_limited {
                        palette.status_warn
                    } else {
                        palette.accent_indigo
                    })
                    .child(format!(
                        "{name} · :{} · {} 会话{}",
                        b.proxy_port,
                        b.session_count,
                        if b.rate_limited { " · 冷却" } else { "" }
                    )),
            );
        }
        live_list = live_list.child(
            v_flex()
                .id(("acp-live-proc", idx))
                .w_full()
                .px(px(11.))
                .py(px(9.))
                .gap(px(6.))
                .rounded_xl()
                .bg(palette.subtle_bg)
                .border_1()
                .border_color(palette.border)
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(7.))
                                .child(status_dot(palette.status_ok, true, 7.))
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(palette.text_primary)
                                        .child(format!("{client_label} (PID {})", snap.pid)),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(palette.text_muted)
                                .child(format!("{} 会话 · {}s", snap.total_sessions, uptime_s)),
                        ),
                )
                .child(backend_chips),
        );
    }

    let this_enabled_toggle = this.clone();
    let this_self_test = this.clone();
    let this_toggle_order = this.clone();
    let this_go_accounts = this.clone();
    let this_failover_toggle = this.clone();
    let this_skip_toggle = this.clone();

    v_flex()
        .id("acp-page-scroll")
        .size_full()
        .min_h_0()
        .overflow_y_scroll()
        .gap(px(14.))
        .pr(px(4.))
        .pb(px(16.))
        // 页头：标题 + 状态 + 唯一「自检」按钮
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap(px(12.))
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(10.))
                        .child(
                            div()
                                .text_size(px(16.))
                                .font_weight(FontWeight::BOLD)
                                .text_color(palette.text_primary)
                                .child("ACP"),
                        )
                        .child(
                            div()
                                .px(px(8.))
                                .py(px(2.))
                                .rounded_full()
                                .bg(if acp_enabled {
                                    palette.ok_tint
                                } else {
                                    palette.subtle_bg
                                })
                                .text_size(px(11.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if acp_enabled {
                                    palette.status_ok
                                } else {
                                    palette.text_muted
                                })
                                .child(if acp_enabled { "已启用" } else { "已停用" }),
                        )
                        .when(live_procs > 0, |el| {
                            el.child(
                                div()
                                    .px(px(8.))
                                    .py(px(2.))
                                    .rounded_full()
                                    .bg(palette.indigo_tint)
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.accent_indigo)
                                    .child(format!(
                                        "{live_procs} 客户端 · {live_total_sessions} 会话"
                                    )),
                            )
                        }),
                )
                .child(
                    h_flex()
                        .id("acp-hdr-selftest")
                        .items_center()
                        .gap(px(5.))
                        .px(px(12.))
                        .py(px(6.))
                        .rounded_xl()
                        .bg(if acp_enabled {
                            palette.primary_bg
                        } else {
                            palette.subtle_bg
                        })
                        .when(acp_enabled, |el| el.shadow(palette.button_shadow()))
                        .cursor_pointer()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if acp_enabled {
                            palette.primary_fg
                        } else {
                            palette.text_muted
                        })
                        .on_click(move |_, _, cx| {
                            if self_testing {
                                return;
                            }
                            let _ = this_self_test.update(cx, |w, cx| {
                                if !w.settings.acp_enabled {
                                    w.set_toast(ToastKind::Err, "请先开启 ACP 服务总开关");
                                    cx.notify();
                                    return;
                                }
                                w.acp_self_testing = true;
                                w.send_cmd(BackendCmd::RunAcpSelfTest(None));
                                cx.notify();
                            });
                        })
                        .child(lucide_icon(
                            CatalogIcon::Zap,
                            12.,
                            if acp_enabled {
                                palette.primary_fg
                            } else {
                                palette.text_muted
                            },
                        ))
                        .child(if self_testing { "自检中..." } else { "握手自检" }),
                ),
        )
        // 卡片 1：ACP 服务总开关 + 接力顺位预览 + 按需展开的自检/活跃会话
        .child(
            card_shell()
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap(px(12.))
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(9.))
                                .child(status_dot(
                                    if acp_enabled {
                                        palette.status_ok
                                    } else {
                                        palette.text_faint
                                    },
                                    acp_enabled,
                                    8.,
                                ))
                                .child(
                                    div()
                                        .text_size(px(13.5))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(palette.text_primary)
                                        .child("ACP 聚合服务"),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(palette.text_muted)
                                        .child(if acp_enabled {
                                            format!(
                                                "{total_healthy} 个健康号可用 · {live_total_sessions} 会话"
                                            )
                                        } else {
                                            "关闭后外部客户端将无法新建 ACP 会话".to_string()
                                        }),
                                ),
                        )
                        .child(
                            div()
                                .id("acp-master-toggle")
                                .cursor_pointer()
                                .on_click(move |_, _, cx| {
                                    let _ = this_enabled_toggle.update(cx, |w, cx| {
                                        let mut next = w.settings.clone();
                                        next.acp_enabled = !next.acp_enabled;
                                        w.settings = next.clone();
                                        w.send_cmd(BackendCmd::SaveSettings(next));
                                        cx.notify();
                                    });
                                })
                                .child(toggle_switch(acp_enabled, palette)),
                        ),
                )
                // 当前账号 + 「完整顺序」展开 + 「跳转编排」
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
                                        .child("当前账号"),
                                )
                                .child(current_account_view),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap(px(6.))
                                .when(!healthy_accounts.is_empty(), |el| {
                                    el.child(
                                        div()
                                            .id("acp-toggle-full-order")
                                            .px(px(9.))
                                            .py(px(4.))
                                            .rounded_lg()
                                            .bg(if order_expanded {
                                                palette.card_solid_bg
                                            } else {
                                                palette.subtle_bg
                                            })
                                            .border_1()
                                            .border_color(if order_expanded {
                                                palette.border_strong
                                            } else {
                                                palette.border
                                            })
                                            .cursor_pointer()
                                            .hover(|s| s.border_color(palette.border_strong))
                                            .text_size(px(11.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(if order_expanded {
                                                palette.text_primary
                                            } else {
                                                palette.text_secondary
                                            })
                                            .on_click(move |_, _, cx| {
                                                let _ = this_toggle_order.update(cx, |w, cx| {
                                                    w.acp_order_expanded = !w.acp_order_expanded;
                                                    cx.notify();
                                                });
                                            })
                                            .child(if order_expanded {
                                                "收起顺序 ▴"
                                            } else {
                                                "完整顺序 ▾"
                                            }),
                                    )
                                })
                                .child(
                                    div()
                                        .id("acp-go-accounts")
                                        .px(px(9.))
                                        .py(px(4.))
                                        .rounded_lg()
                                        .bg(palette.subtle_bg)
                                        .border_1()
                                        .border_color(palette.border)
                                        .cursor_pointer()
                                        .hover(|s| s.border_color(palette.border_strong))
                                        .text_size(px(11.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette.text_secondary)
                                        .on_click(move |_, window, cx| {
                                            let _ = this_go_accounts.update(cx, |w, cx| {
                                                w.switch_tab(NavTab::Accounts, window, cx);
                                                w.open_relay_order_modal(window, cx);
                                            });
                                        })
                                        .child("跳转编排 →"),
                                ),
                        ),
                )
                .when(order_expanded && !healthy_accounts.is_empty(), |el| {
                    el.child(full_order_list)
                })
                // 按需：自检结果
                .when_some(ws.acp_self_test.clone(), |el, rep| {
                    let ok = rep.ok;
                    let summary = if ok {
                        let who = ws.display_short_label(&rep.account_alias, &rep.account_email);
                        format!(
                            "通过 ({}ms) · agy v{} · {} · :{} · {} 模型",
                            rep.latency_ms, rep.agy_version, who, rep.proxy_port, rep.models_count
                        )
                    } else {
                        format!(
                            "自检失败 ({}ms)：{}",
                            rep.latency_ms,
                            rep.error.as_deref().unwrap_or("未知错误")
                        )
                    };
                    el.child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .gap(px(8.))
                            .px(px(11.))
                            .py(px(8.))
                            .rounded_xl()
                            .bg(if ok { palette.ok_tint } else { palette.err_tint })
                            .child(lucide_icon(
                                if ok {
                                    CatalogIcon::CircleCheck
                                } else {
                                    CatalogIcon::CircleAlert
                                },
                                13.5,
                                if ok {
                                    palette.status_ok
                                } else {
                                    palette.status_err
                                },
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if ok {
                                        palette.status_ok
                                    } else {
                                        palette.status_err
                                    })
                                    .child(summary),
                            ),
                    )
                })
                // 按需：活跃客户端（无连接时不占空间）
                .when(live_procs > 0, |el| {
                    el.child(
                        v_flex()
                            .w_full()
                            .pt(px(10.))
                            .gap(px(8.))
                            .border_t_1()
                            .border_color(palette.divider)
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.text_secondary)
                                    .child("在线会话"),
                            )
                            .child(live_list),
                    )
                }),
        )
        // 卡片 2：路由与护栏（极简 4 行）
        .child(
            card_shell()
                .child(section_header(CatalogIcon::ShieldCheck, "路由与护栏"))
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap(px(12.))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .child("调度策略"),
                        )
                        .child(strategy_pills),
                )
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap(px(12.))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .child("额度耗尽无缝切换"),
                        )
                        .child(
                            div()
                                .id("acp-failover-toggle")
                                .cursor_pointer()
                                .on_click(move |_, _, cx| {
                                    let _ = this_failover_toggle.update(cx, |w, cx| {
                                        let mut next = w.settings.clone();
                                        next.acp_auto_failover = !next.acp_auto_failover;
                                        w.settings = next.clone();
                                        w.send_cmd(BackendCmd::SaveSettings(next));
                                        cx.notify();
                                    });
                                })
                                .child(toggle_switch(auto_failover, palette)),
                        ),
                )
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap(px(12.))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .child("额度止损线"),
                        )
                        .child(floor_pills),
                )
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap(px(12.))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .child("跳过工具审批"),
                        )
                        .child(
                            div()
                                .id("acp-skip-perms-toggle")
                                .cursor_pointer()
                                .on_click(move |_, _, cx| {
                                    let _ = this_skip_toggle.update(cx, |w, cx| {
                                        let mut next = w.settings.clone();
                                        next.acp_dangerously_skip_permissions =
                                            !next.acp_dangerously_skip_permissions;
                                        w.settings = next.clone();
                                        w.send_cmd(BackendCmd::SaveSettings(next));
                                        cx.notify();
                                    });
                                })
                                .child(toggle_switch(skip_perms, palette)),
                        ),
                ),
        )
        // 卡片 3：客户端接入
        .child(
            card_shell()
                .child(section_header(CatalogIcon::Terminal, "客户端接入"))
                .child(
                    v_flex()
                        .w_full()
                        .gap(px(8.))
                        .child(client_row(
                            "acp-cli-t3code",
                            "T3 Code",
                            ws.acp_config.t3code_config_path.clone(),
                            ws.acp_config.t3code_installed,
                            ws.acp_config.t3code_installed,
                            "t3code",
                        ))
                        .child(client_row(
                            "acp-cli-orca",
                            "Orca",
                            ws.acp_config.orca_hint_path.clone(),
                            ws.acp_config.orca_installed,
                            ws.acp_config.orca_shim_ready,
                            "orca",
                        ))
                        .child(client_row(
                            "acp-cli-acpx",
                            "OpenClaw / acpx",
                            ws.acp_config.acpx_config_path.clone(),
                            ws.acp_config.acpx_installed,
                            ws.acp_config.acpx_installed,
                            "acpx",
                        ))
                        .child(client_row(
                            "acp-cli-zed",
                            "Zed",
                            ws.acp_config.zed_config_path.clone(),
                            ws.acp_config.zed_installed,
                            ws.acp_config.zed_installed,
                            "zed",
                        )),
                )
                .child(
                    h_flex()
                        .w_full()
                        .pt(px(8.))
                        .border_t_1()
                        .border_color(palette.divider)
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(snip_tab_bar)
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap(px(6.))
                                .child(
                                    h_flex()
                                        .id("acp-jump-sync-bundle")
                                        .items_center()
                                        .gap(px(5.))
                                        .px(px(10.))
                                        .py(px(4.5))
                                        .rounded_lg()
                                        .bg(palette.indigo_tint)
                                        .border_1()
                                        .border_color(palette.accent_indigo.opacity(0.35))
                                        .cursor_pointer()
                                        .hover(|s| s.bg(palette.subtle_bg))
                                        .text_size(px(11.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette.accent_indigo)
                                        .on_click(move |_, window, cx| {
                                            let _ = this_open_sync.update(cx, |w, cx| {
                                                w.settings_section = SettingsSection::Sync;
                                                w.switch_tab(NavTab::Settings, window, cx);
                                            });
                                        })
                                        .child(lucide_icon(
                                            CatalogIcon::RefreshCw,
                                            11.,
                                            palette.accent_indigo,
                                        ))
                                        .child("跨端同步"),
                                )
                                .child(
                                    h_flex()
                                        .id("acp-copy-active-snip")
                                        .flex_shrink_0()
                                        .items_center()
                                        .gap(px(5.))
                                        .px(px(10.))
                                        .py(px(4.5))
                                        .rounded_lg()
                                        .bg(palette.card_solid_bg)
                                        .border_1()
                                        .border_color(palette.border)
                                        .cursor_pointer()
                                        .hover(|s| s.bg(palette.subtle_bg))
                                        .text_size(px(11.))
                                        .text_color(palette.text_secondary)
                                        .on_click(move |_, _, cx| {
                                            let s = active_snip_text.clone();
                                            let _ = this_copy_snip.update(cx, |w, cx| {
                                                cx.write_to_clipboard(ClipboardItem::new_string(s));
                                                w.set_toast(ToastKind::Ok, "已复制");
                                                cx.notify();
                                            });
                                        })
                                        .child(lucide_icon(CatalogIcon::Copy, 11.5, palette.text_muted))
                                        .child("复制"),
                                ),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .p(px(11.))
                        .rounded_xl()
                        .bg(palette.subtle_bg)
                        .border_1()
                        .border_color(palette.border)
                        .text_size(px(11.))
                        .text_color(palette.text_primary)
                        .child(snippet_tabs[active_snip_idx].1.clone()),
                ),
        )
}
