use gpui_kit::StatefulInteractiveElement as _;
use gpui_kit::component::input::Input;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::core::models::{BridgeMode, MIHOMO_DIALER_DIRECT_SENTINEL};
use crate::daemon::{AccountEgressRebindScope, BackendCmd};
use crate::ui::assets::{CatalogIcon, lucide_icon};
use crate::ui::palette::Palette;
use crate::ui::widgets::{account_avatar_masked, status_dot, tier_badge, toggle_switch};
use crate::ui::workspace::{AddAccountMode, ToastKind, Workspace};

fn proxy_matches_search(p: &crate::core::models::ProxyNode, query: &str) -> bool {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return true;
    }
    let port_str = p.effective_port().to_string();
    let haystack = format!(
        "{} {} {} {} {} {} {}",
        p.name,
        p.country_code.as_deref().unwrap_or(""),
        p.isp.as_deref().unwrap_or(""),
        p.last_egress_ip.as_deref().unwrap_or(""),
        p.upstream_url,
        p.nature,
        port_str
    )
    .to_ascii_lowercase();
    q.split_whitespace().all(|tok| haystack.contains(tok))
}

/// 居中账号管理弹窗：停用/启用、备注、代理出口绑定、隔离浏览器 Profile 路径、设备指纹与低频操作。
pub fn render_account_manage_modal(
    ws: &Workspace,
    this: &Entity<Workspace>,
    palette: &Palette,
) -> AnyElement {
    let Some(ref m) = ws.account_manage_modal else {
        return div().into_any_element();
    };
    let Some(acc) = ws.accounts.iter().find(|a| a.id == m.account_id) else {
        return div().into_any_element();
    };

    let free_proxies = ws.available_free_proxies(acc.bound_proxy_id.as_deref());
    let total_free_proxies = free_proxies.len();
    let filtered_manage_proxies: Vec<_> = free_proxies
        .into_iter()
        .filter(|p| proxy_matches_search(p, &m.proxy_search_query))
        .collect();
    let matched_manage_proxies = filtered_manage_proxies.len();
    let this_clear_manage_search = this.clone();
    let this_close = this.clone();
    let this_dismiss = this.clone();
    let this_unbind = this.clone();
    let this_regen = this.clone();
    let this_probe = this.clone();
    let this_disable = this.clone();
    let this_del = this.clone();
    let this_copy_agy = this.clone();
    let this_copy_val = this.clone();
    let this_save_notes = this.clone();
    let this_save_alias = this.clone();
    let this_save_profile = this.clone();

    let aid_unbind = acc.id.clone();
    let aid_regen = acc.id.clone();
    let aid_probe = acc.id.clone();
    let aid_disable = acc.id.clone();
    let aid_del = acc.id.clone();
    let aid_notes = acc.id.clone();
    let aid_alias = acc.id.clone();
    let aid_save_profile = acc.id.clone();
    let agy_id_copy = acc.device_profile.agy_installation_id.clone();
    let issue_badge = acc.quota.as_ref().and_then(|q| q.short_issue_badge());
    let issue_summary = acc.quota.as_ref().and_then(|q| q.issue_summary());
    let validation_url_copy = acc
        .quota
        .as_ref()
        .and_then(|q| q.validation_url.clone())
        .filter(|s| !s.trim().is_empty());
    let currently_disabled = acc.disabled;
    let confirm_ban = ws.ban_probe_confirm_account_id.as_deref() == Some(&acc.id);
    let delete_armed = ws.is_delete_account_armed(&acc.id);

    let mut proxy_choices = v_flex().w_full().gap(px(5.));
    if total_free_proxies == 0 {
        let this_local_px = this.clone();
        proxy_choices = proxy_choices.child(
            h_flex()
                .w_full()
                .p(px(10.))
                .rounded_xl()
                .bg(palette.warn_tint)
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(palette.status_warn)
                        .child("暂无可用代理节点，可直接复用本机代理或前往「代理桥」添加。"),
                )
                .child(
                    div()
                        .id("manage-create-local-proxy")
                        .flex_shrink_0()
                        .px(px(10.))
                        .py(px(5.))
                        .rounded_lg()
                        .bg(palette.primary_bg)
                        .text_color(palette.primary_fg)
                        .cursor_pointer()
                        .hover(|s| s.opacity(0.9))
                        .text_size(px(11.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .on_click(move |_, _, cx| {
                            let _ = this_local_px.update(cx, |w, _| {
                                w.send_cmd(BackendCmd::CreateLocalProxyNode {
                                    addr: None,
                                    bind_unbound_accounts: false,
                                });
                            });
                        })
                        .child("一键使用本机代理"),
                ),
        );
    } else if filtered_manage_proxies.is_empty() {
        proxy_choices = proxy_choices.child(
            div()
                .p(px(10.))
                .rounded_xl()
                .bg(palette.subtle_bg)
                .text_size(px(11.5))
                .text_color(palette.text_muted)
                .child(format!("未找到匹配「{}」的代理节点", m.proxy_search_query)),
        );
    } else {
        for p in filtered_manage_proxies {
            let is_bound = acc.bound_proxy_id.as_deref() == Some(p.id.as_str());
            let aid_c = acc.id.clone();
            let pid_c = p.id.clone();
            let this_b = this.clone();
            let cc = p
                .country_code
                .as_deref()
                .map(|c| format!("[{c}] "))
                .unwrap_or_default();
            let ip = p.last_egress_ip.as_deref().unwrap_or("待实测");
            let st = ws.proxy_bind_stats(&p.id);
            let bind_tag = if st.total == 0 {
                "空闲".to_string()
            } else if st.active == st.total {
                format!("在用 {} 号", st.active)
            } else {
                format!("在用 {} / 共 {} 号", st.active, st.total)
            };
            proxy_choices = proxy_choices.child(
                h_flex()
                    .id(SharedString::from(format!("bind-{}-{}", acc.id, p.id)))
                    .w_full()
                    .px(px(10.))
                    .py(px(7.))
                    .rounded_xl()
                    .border_1()
                    .border_color(if is_bound {
                        palette.border_strong
                    } else {
                        palette.border
                    })
                    .bg(if is_bound {
                        palette.indigo_tint
                    } else {
                        palette.muted_surface_bg
                    })
                    .justify_between()
                    .items_center()
                    .gap(px(8.))
                    .cursor_pointer()
                    .hover(|s| s.bg(palette.subtle_bg))
                    .on_click(move |_, _, cx| {
                        let a = aid_c.clone();
                        let pid = pid_c.clone();
                        let _ = this_b.update(cx, |w, _| {
                            w.send_cmd(BackendCmd::BindAccountProxy {
                                account_id: a,
                                proxy_id: Some(pid),
                            });
                        });
                    })
                    .child(
                        v_flex()
                            .min_w_0()
                            .flex_1()
                            .gap(px(1.))
                            .child(
                                h_flex()
                                    .min_w_0()
                                    .items_center()
                                    .gap(px(5.))
                                    .child(
                                        div()
                                            .min_w_0()
                                            .text_size(px(12.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(palette.text_primary)
                                            .truncate()
                                            .child(format!(
                                                "{cc}{} (:{})",
                                                p.name,
                                                p.effective_port()
                                            )),
                                    )
                                    .when(p.is_mihomo(), |el| {
                                        el.child(
                                            div()
                                                .flex_shrink_0()
                                                .px(px(5.))
                                                .py(px(1.))
                                                .rounded_md()
                                                .bg(palette.indigo_tint)
                                                .border_1()
                                                .border_color(palette.border)
                                                .text_size(px(9.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(palette.accent_indigo)
                                                .child(ws.settings.active_kernel_display_name()),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(palette.text_faint)
                                    .truncate()
                                    .child(format!(
                                        "{} · {ip} · {bind_tag}",
                                        if p.is_mihomo() {
                                            "订阅节点"
                                        } else {
                                            p.bridge_mode.label()
                                        }
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .px(px(7.))
                            .py(px(2.))
                            .rounded_full()
                            .bg(if is_bound {
                                palette.brand_gradient()
                            } else {
                                palette.subtle_bg.into()
                            })
                            .text_size(px(10.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if is_bound {
                                palette.primary_fg
                            } else {
                                palette.text_muted
                            })
                            .child(if is_bound { "已绑定" } else { "选择" }),
                    ),
            );
        }
    }

    let ban_status = acc
        .quota
        .as_ref()
        .and_then(|q| q.ban_probe_status.as_deref())
        .unwrap_or("未探测");
    let has_valid_proxy = !ws.settings.proxy_egress_enabled
        || ws
            .proxy_for(acc.bound_proxy_id.as_deref())
            .is_some_and(|p| p.enabled && p.hk_redirected != Some(true));
    let is_banned_acc = acc.quota.as_ref().is_some_and(|q| q.is_banned());
    let is_auth_expired_acc = acc.quota.as_ref().is_some_and(|q| q.is_auth_expired());
    let is_validation_acc = acc.quota.as_ref().is_some_and(|q| q.is_validation_required());
    let is_location_acc = acc.quota.as_ref().is_some_and(|q| q.is_location_restricted());
    let is_starred_acc = acc.starred;
    let profile_dir_opt = acc
        .browser_profile_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let privacy_masked = ws.is_privacy_masked();
    let this_unmask_notes = this.clone();
    let this_unmask_profile = this.clone();
    let profile_short_name = profile_dir_opt
        .as_deref()
        .and_then(|p| std::path::Path::new(p).file_name())
        .and_then(|n| n.to_str())
        .map(|name| {
            if privacy_masked {
                "隐私模式已隐藏".to_string()
            } else {
                name.to_string()
            }
        });
    let profile_exists = profile_dir_opt
        .as_deref()
        .map(|p| std::path::Path::new(p).is_dir())
        .unwrap_or(false);
    let aid_open_browser = acc.id.clone();
    let aid_verify_browser = acc.id.clone();
    let aid_region_browser = acc.id.clone();
    let aid_appeal_browser = acc.id.clone();
    let aid_reauth_top = acc.id.clone();
    let aid_reauth_box = acc.id.clone();
    let aid_star_modal = acc.id.clone();
    let aid_export_modal = acc.id.clone();
    let aid_unbind_profile = acc.id.clone();
    let this_open_browser = this.clone();
    let this_verify_browser = this.clone();
    let this_region_browser = this.clone();
    let this_appeal_browser = this.clone();
    let this_reauth_top = this.clone();
    let this_reauth_box = this.clone();
    let this_star_modal = this.clone();
    let this_export_modal = this.clone();
    let this_unbind_profile = this.clone();

    modal_backdrop(
        "account-manage-backdrop",
        v_flex()
            .id("account-manage-card")
            .w(px(560.))
            .max_h(px(640.))
            .overflow_y_scroll()
            .p(px(20.))
            .gap(px(14.))
            .rounded_2xl()
            .bg(palette.panel_bg)
            .border_1()
            .border_color(palette.border)
            .shadow(palette.card_shadow(true))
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
                            .child(lucide_icon(
                                CatalogIcon::SlidersHorizontal,
                                16.,
                                palette.accent_indigo,
                            ))
                            .child(
                                div()
                                    .text_size(px(15.))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(palette.text_primary)
                                    .child("账号管理"),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                h_flex()
                                    .id("drawer-reauth-top")
                                    .items_center()
                                    .gap(px(5.))
                                    .px(px(10.))
                                    .py(px(5.))
                                    .rounded_lg()
                                    .border_1()
                                    .border_color(if is_auth_expired_acc {
                                        palette.status_err.opacity(0.6)
                                    } else {
                                        palette.border
                                    })
                                    .bg(if is_auth_expired_acc {
                                        palette.status_err
                                    } else {
                                        palette.card_solid_bg
                                    })
                                    .cursor_pointer()
                                    .hover(|s| {
                                        if is_auth_expired_acc {
                                            s.opacity(0.9)
                                        } else {
                                            s.bg(palette.subtle_bg)
                                        }
                                    })
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if is_auth_expired_acc {
                                        palette.primary_fg
                                    } else {
                                        palette.text_secondary
                                    })
                                    .on_click(move |_, window, cx| {
                                        let a = aid_reauth_top.clone();
                                        let _ = this_reauth_top.update(cx, |w, cx| {
                                            w.open_reauth_modal_for_account(&a, window, cx);
                                        });
                                    })
                                    .child(lucide_icon(
                                        CatalogIcon::KeyRound,
                                        12.,
                                        if is_auth_expired_acc {
                                            palette.primary_fg
                                        } else {
                                            palette.text_secondary
                                        },
                                    ))
                                    .child("重新授权"),
                            )
                            .child(
                                h_flex()
                                    .id("drawer-export-cred")
                                    .items_center()
                                    .gap(px(5.))
                                    .px(px(10.))
                                    .py(px(5.))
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
                                        let a = aid_export_modal.clone();
                                        let _ = this_export_modal.update(cx, |w, cx| {
                                            w.open_export_single_modal(a, cx);
                                        });
                                    })
                                    .child(lucide_icon(
                                        CatalogIcon::Download,
                                        12.,
                                        palette.text_secondary,
                                    ))
                                    .child("导出"),
                            )
                            .child(
                                h_flex()
                                    .id("drawer-toggle-star")
                                    .items_center()
                                    .gap(px(5.))
                                    .px(px(10.))
                                    .py(px(5.))
                                    .rounded_lg()
                                    .border_1()
                                    .border_color(if is_starred_acc {
                                        palette.status_warn.opacity(0.55)
                                    } else {
                                        palette.border
                                    })
                                    .bg(if is_starred_acc {
                                        palette.warn_tint
                                    } else {
                                        palette.card_solid_bg
                                    })
                                    .cursor_pointer()
                                    .hover(|s| {
                                        s.bg(if is_starred_acc {
                                            palette.warn_tint
                                        } else {
                                            palette.subtle_bg
                                        })
                                    })
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if is_starred_acc {
                                        palette.status_warn
                                    } else {
                                        palette.text_secondary
                                    })
                                    .on_click(move |_, _, cx| {
                                        let a = aid_star_modal.clone();
                                        let _ = this_star_modal.update(cx, |w, cx| {
                                            w.toggle_account_starred(a, cx);
                                        });
                                    })
                                    .child(lucide_icon(
                                        CatalogIcon::Star,
                                        12.,
                                        if is_starred_acc {
                                            palette.status_warn
                                        } else {
                                            palette.text_secondary
                                        },
                                    ))
                                    .child(if is_starred_acc { "已收藏" } else { "收藏" }),
                            )
                            .child(
                                h_flex()
                                    .id("drawer-toggle-disable")
                                    .items_center()
                                    .gap(px(5.))
                                    .px(px(10.))
                                    .py(px(5.))
                                    .rounded_lg()
                                    .border_1()
                                    .border_color(if currently_disabled {
                                        palette.status_ok.opacity(0.5)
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
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if currently_disabled {
                                        palette.status_ok
                                    } else {
                                        palette.text_secondary
                                    })
                                    .on_click(move |_, _, cx| {
                                        let a = aid_disable.clone();
                                        let _ = this_disable.update(cx, |w, _| {
                                            w.send_cmd(BackendCmd::ToggleAccountDisabled {
                                                account_id: a,
                                                disabled: !currently_disabled,
                                            });
                                        });
                                    })
                                    .child(lucide_icon(
                                        CatalogIcon::Power,
                                        12.,
                                        if currently_disabled {
                                            palette.status_ok
                                        } else {
                                            palette.text_secondary
                                        },
                                    ))
                                    .child(if currently_disabled { "启用账号" } else { "停用账号" }),
                            )
                            .child(
                                div()
                                    .id("drawer-close")
                                    .size(px(28.))
                                    .rounded_lg()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .hover(|s| s.bg(palette.subtle_bg))
                                    .on_click(move |_, _, cx| {
                                        let _ = this_close.update(cx, |w, cx| {
                                            w.close_account_manage_modal(cx);
                                        });
                                    })
                                    .child(lucide_icon(CatalogIcon::X, 15., palette.text_muted)),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .p(px(12.))
                    .rounded_xl()
                    .bg(palette.muted_surface_bg)
                    .border_1()
                    .border_color(palette.border)
                    .items_center()
                    .gap(px(10.))
                    .child(account_avatar_masked(
                        &acc.email,
                        acc.tier_label(),
                        privacy_masked,
                        38.,
                        palette,
                    ))
                    .child(
                        v_flex()
                            .min_w_0()
                            .flex_1()
                            .gap(px(3.))
                            .child(
                                div()
                                    .text_size(px(13.5))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(palette.text_primary)
                                    .truncate()
                                    .child(ws.display_email(&acc.email)),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .flex_wrap()
                                    .child(tier_badge(acc.tier_label(), palette))
                                    .when(currently_disabled, |el| {
                                        el.child(
                                            div()
                                                .px(px(6.))
                                                .py(px(1.))
                                                .rounded_full()
                                                .bg(palette.err_tint)
                                                .text_size(px(10.))
                                                .text_color(palette.status_err)
                                                .child("已停用"),
                                        )
                                    })
                                    .child(
                                        div()
                                            .text_size(px(10.5))
                                            .text_color(palette.text_muted)
                                            .truncate()
                                            .child(format!(
                                                "Project: {}",
                                                acc.token
                                                    .project_id
                                                    .as_deref()
                                                    .map(|p| ws.display_sensitive_id(p))
                                                    .unwrap_or_else(|| "-".to_string())
                                            )),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(10.5))
                                            .text_color(palette.text_faint)
                                            .child(format!("· 探活: {ban_status}")),
                                    ),
                            ),
                    ),
            )
            // 备注编辑（记录到期日 / 主力标签等）
            .child(
                v_flex()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(palette.text_primary)
                            .child("账号备注"),
                    )
                    .child(if privacy_masked {
                        // 隐私遮蔽态隐藏原备注并禁用写入，杜绝将脱敏字符误保存覆盖真实数据
                        h_flex()
                            .w_full()
                            .px(px(10.))
                            .py(px(7.))
                            .rounded_lg()
                            .bg(palette.muted_surface_bg)
                            .border_1()
                            .border_color(palette.border)
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(palette.text_muted)
                                    .child("隐私遮蔽已开启 · 账号备注已隐藏"),
                            )
                            .child(
                                div()
                                    .id("drawer-unmask-notes")
                                    .flex_shrink_0()
                                    .px(px(9.))
                                    .py(px(3.5))
                                    .rounded_md()
                                    .bg(palette.card_solid_bg)
                                    .border_1()
                                    .border_color(palette.border)
                                    .cursor_pointer()
                                    .hover(|s| s.bg(palette.subtle_bg))
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.accent_indigo)
                                    .on_click(move |_, _, cx| {
                                        let _ = this_unmask_notes.update(cx, |w, cx| {
                                            w.toggle_privacy_mask(cx);
                                        });
                                    })
                                    .child("关闭遮蔽以编辑"),
                            )
                            .into_any_element()
                    } else {
                        h_flex()
                            .w_full()
                            .gap(px(8.))
                            .items_center()
                            .child(div().flex_1().child(Input::new(&m.notes_input)))
                            .child(
                                div()
                                    .id("drawer-save-notes")
                                    .flex_shrink_0()
                                    .px(px(12.))
                                    .py(px(6.5))
                                    .rounded_lg()
                                    .bg(palette.card_solid_bg)
                                    .border_1()
                                    .border_color(palette.border)
                                    .cursor_pointer()
                                    .hover(|s| s.bg(palette.subtle_bg))
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_primary)
                                    .on_click(move |_, _, cx| {
                                        let a = aid_notes.clone();
                                        let _ = this_save_notes.update(cx, |w, cx| {
                                            if let Some(ref mm) = w.account_manage_modal {
                                                let notes =
                                                    mm.notes_input.read(cx).value().trim().to_string();
                                                w.send_cmd(BackendCmd::UpdateAccountNotes {
                                                    account_id: a,
                                                    notes,
                                                });
                                            }
                                        });
                                    })
                                    .child("保存备注"),
                            )
                            .into_any_element()
                    }),
            )
            // 终端短别名（agyr-<别名> / 可选 agy-<别名>）
            .child(
                v_flex()
                    .gap(px(6.))
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(palette.text_primary)
                                    .child("终端短别名（agyr）"),
                            )
                            .when(!acc.cli_alias.is_empty(), |el| {
                                let preview = if ws.settings.cli_override_agy {
                                    format!("agyr-{} / agy-{}", acc.cli_alias, acc.cli_alias)
                                } else {
                                    format!("agyr-{}", acc.cli_alias)
                                };
                                el.child(
                                    div()
                                        .px(px(7.))
                                        .py(px(1.5))
                                        .rounded_full()
                                        .bg(palette.indigo_tint)
                                        .text_size(px(10.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(palette.accent_indigo)
                                        .child(preview),
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .gap(px(8.))
                            .items_center()
                            .child(div().flex_1().child(Input::new(&m.cli_alias_input)))
                            .child(
                                div()
                                    .id("drawer-save-cli-alias")
                                    .flex_shrink_0()
                                    .px(px(12.))
                                    .py(px(6.5))
                                    .rounded_lg()
                                    .bg(palette.card_solid_bg)
                                    .border_1()
                                    .border_color(palette.border)
                                    .cursor_pointer()
                                    .hover(|s| s.bg(palette.subtle_bg))
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_primary)
                                    .on_click(move |_, _, cx| {
                                        let a = aid_alias.clone();
                                        let _ = this_save_alias.update(cx, |w, cx| {
                                            if let Some(ref mm) = w.account_manage_modal {
                                                let alias = mm
                                                    .cli_alias_input
                                                    .read(cx)
                                                    .value()
                                                    .trim()
                                                    .to_string();
                                                w.send_cmd(BackendCmd::UpdateAccountCliAlias {
                                                    account_id: a,
                                                    alias,
                                                });
                                            }
                                        });
                                    })
                                    .child("保存别名"),
                            ),
                    ),
            )
        .when_some(issue_badge, |el, badge_label| {
            let is_warn = badge_label == "需验证" || badge_label == "地区受限";
            let summary_txt = issue_summary
                .clone()
                .unwrap_or_else(|| "Google 控制面判定该账号当前不可用于 Antigravity".into());
            let val_url = validation_url_copy.clone();
            let this_cv = this_copy_val.clone();
            let this_vb = this_verify_browser.clone();
            let aid_vb = aid_verify_browser.clone();
            let this_rb = this_region_browser.clone();
            let aid_rb = aid_region_browser.clone();
            let this_ab = this_appeal_browser.clone();
            let aid_ab = aid_appeal_browser.clone();
            el.child(
                v_flex()
                    .w_full()
                    .p(px(10.))
                    .gap(px(6.))
                    .rounded_xl()
                    .bg(if is_warn {
                        palette.warn_tint
                    } else {
                        palette.err_tint
                    })
                    .border_1()
                    .border_color(if is_warn {
                        palette.status_warn
                    } else {
                        palette.status_err
                    })
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(6.))
                            .child(lucide_icon(
                                CatalogIcon::ShieldAlert,
                                13.,
                                if is_warn {
                                    palette.status_warn
                                } else {
                                    palette.status_err
                                },
                            ))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(if is_warn {
                                        palette.status_warn
                                    } else {
                                        palette.status_err
                                    })
                                    .child(format!("Antigravity 资格异常 · {badge_label}")),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(palette.text_secondary)
                            .child(summary_txt),
                    )
                    .when(is_auth_expired_acc, |box_el| {
                        let a_reauth = aid_reauth_box.clone();
                        let t_reauth = this_reauth_box.clone();
                        box_el.child(
                            h_flex()
                                .id("drawer-reauth-from-issue")
                                .w_full()
                                .py(px(6.5))
                                .px(px(8.))
                                .gap(px(5.))
                                .rounded_lg()
                                .bg(palette.status_err)
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .hover(|s| s.opacity(0.9))
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.primary_fg)
                                .on_click(move |_, window, cx| {
                                    let a = a_reauth.clone();
                                    let _ = t_reauth.update(cx, |w, cx| {
                                        w.open_reauth_modal_for_account(&a, window, cx);
                                    });
                                })
                                .child(lucide_icon(CatalogIcon::KeyRound, 12., palette.primary_fg))
                                .child("一键重新授权（复用原出口与隔离浏览器）"),
                        )
                    })
                    .when(is_validation_acc && has_valid_proxy, |box_el| {
                        box_el.child(
                            h_flex()
                                .id("drawer-verify-in-browser")
                                .w_full()
                                .py(px(6.5))
                                .px(px(8.))
                                .gap(px(5.))
                                .rounded_lg()
                                .bg(palette.brand_gradient())
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.primary_fg)
                                .on_click(move |_, _, cx| {
                                    let a = aid_vb.clone();
                                    let _ = this_vb.update(cx, |w, cx| {
                                        w.trigger_verify_account_in_browser(a, cx);
                                    });
                                })
                                .child(lucide_icon(CatalogIcon::Globe, 12., palette.primary_fg))
                                .child("一键过验证（刷最新链接并打开）"),
                        )
                    })
                    .when(is_location_acc && has_valid_proxy, |box_el| {
                        box_el.child(
                            h_flex()
                                .id("drawer-region-in-browser")
                                .w_full()
                                .py(px(6.5))
                                .px(px(8.))
                                .gap(px(5.))
                                .rounded_lg()
                                .border_1()
                                .border_color(palette.status_warn.opacity(0.55))
                                .bg(palette.card_solid_bg)
                                .hover(|s| s.bg(palette.warn_tint))
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.status_warn)
                                .on_click(move |_, _, cx| {
                                    let a = aid_rb.clone();
                                    let _ = this_rb.update(cx, |w, cx| {
                                        w.trigger_change_region_in_browser(a, cx);
                                    });
                                })
                                .child(lucide_icon(
                                    CatalogIcon::ExternalLink,
                                    12.,
                                    palette.status_warn,
                                ))
                                .child("一键去改区（Google 地区关联表单）"),
                        )
                    })
                    .when(is_banned_acc && has_valid_proxy, |box_el| {
                        box_el.child(
                            h_flex()
                                .id("drawer-appeal-in-browser")
                                .w_full()
                                .py(px(6.5))
                                .px(px(8.))
                                .gap(px(5.))
                                .rounded_lg()
                                .bg(palette.brand_gradient())
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.primary_fg)
                                .on_click(move |_, _, cx| {
                                    let a = aid_ab.clone();
                                    let _ = this_ab.update(cx, |w, cx| {
                                        w.trigger_open_account_browser(
                                            a,
                                            Some(crate::core::browser::APPEAL_URL.into()),
                                            cx,
                                        );
                                    });
                                })
                                .child(lucide_icon(
                                    CatalogIcon::ExternalLink,
                                    12.,
                                    palette.primary_fg,
                                ))
                                .child("一键去申诉（同出口 Camoufox）"),
                        )
                    })
                    .when_some(val_url, |box_el, url| {
                        box_el.child(
                            h_flex()
                                .id("drawer-copy-validation-url")
                                .w_full()
                                .py(px(6.))
                                .px(px(8.))
                                .gap(px(5.))
                                .rounded_lg()
                                .bg(palette.card_solid_bg)
                                .border_1()
                                .border_color(palette.border)
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .hover(|s| s.bg(palette.subtle_bg))
                                .text_size(px(11.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(url.clone()));
                                    let _ = this_cv.update(cx, |w, cx| {
                                        w.set_toast(
                                            ToastKind::Ok,
                                            "已复制验证链接，可粘贴至同出口浏览器",
                                        );
                                        cx.notify();
                                    });
                                })
                                .child(lucide_icon(CatalogIcon::Copy, 11., palette.text_secondary))
                                .child("复制验证链接"),
                        )
                    }),
            )
        })
        .child(
            v_flex()
                .gap(px(6.))
                .child(
                    h_flex()
                        .w_full()
                        .justify_between()
                        .items_center()
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(palette.text_primary)
                                        .child("绑定代理出口"),
                                )
                                .when(total_free_proxies > 0, |el| {
                                    el.child(
                                        div()
                                            .text_size(px(10.5))
                                            .text_color(palette.text_muted)
                                            .child(if m.proxy_search_query.is_empty() {
                                                format!("共 {total_free_proxies} 个")
                                            } else {
                                                format!("匹配 {matched_manage_proxies} / {total_free_proxies}")
                                            }),
                                    )
                                }),
                        )
                        .when(acc.bound_proxy_id.is_some(), |el| {
                            el.child(
                                div()
                                    .id("drawer-unbind")
                                    .cursor_pointer()
                                    .text_size(px(11.))
                                    .text_color(palette.status_err)
                                    .on_click(move |_, _, cx| {
                                        let a = aid_unbind.clone();
                                        let _ = this_unbind.update(cx, |w, _| {
                                            w.send_cmd(BackendCmd::BindAccountProxy {
                                                account_id: a,
                                                proxy_id: None,
                                            });
                                        });
                                    })
                                    .child("解绑出口"),
                            )
                        }),
                )
                .when(total_free_proxies > 0, |el| {
                    el.child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .gap(px(6.))
                            .child(div().flex_1().min_w_0().child(Input::new(&m.proxy_search_input)))
                            .when(!m.proxy_search_query.is_empty(), |el| {
                                el.child(
                                    div()
                                        .id("manage-proxy-search-clear")
                                        .flex_shrink_0()
                                        .px(px(8.))
                                        .py(px(5.))
                                        .rounded_lg()
                                        .border_1()
                                        .border_color(palette.border)
                                        .bg(palette.card_solid_bg)
                                        .cursor_pointer()
                                        .hover(|s| s.bg(palette.subtle_bg))
                                        .text_size(px(11.))
                                        .text_color(palette.text_secondary)
                                        .on_click(move |_, window, cx| {
                                            let _ = this_clear_manage_search.update(cx, |w, cx| {
                                                if let Some(ref mut mm) = w.account_manage_modal {
                                                    mm.proxy_search_query.clear();
                                                    mm.proxy_search_input.update(cx, |s, cx| {
                                                        s.set_value("", window, cx);
                                                    });
                                                }
                                                cx.notify();
                                            });
                                        })
                                        .child("清空"),
                                )
                            }),
                    )
                })
                .child(
                    div()
                        .w_full()
                        .on_scroll_wheel(|_, _, cx| {
                            cx.stop_propagation();
                        })
                        .child(
                            div()
                                .id("drawer-proxy-list")
                                .max_h(px(230.))
                                .overflow_y_scroll()
                                .pr(px(2.))
                                .child(proxy_choices),
                        ),
                ),
        )
        .child(
            v_flex()
                .gap(px(7.))
                .p(px(12.))
                .rounded_xl()
                .bg(palette.muted_surface_bg)
                .border_1()
                .border_color(palette.border)
                .child(
                    h_flex()
                        .w_full()
                        .justify_between()
                        .items_center()
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(6.))
                                .child(status_dot(
                                    if profile_exists {
                                        palette.status_ok
                                    } else {
                                        palette.text_faint
                                    },
                                    profile_exists,
                                    6.,
                                ))
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(palette.text_primary)
                                        .child("隔离浏览器（Camoufox）"),
                                ),
                        )
                        .when(profile_dir_opt.is_some(), |el| {
                            el.child(
                                div()
                                    .id("drawer-unbind-profile")
                                    .cursor_pointer()
                                    .text_size(px(11.))
                                    .text_color(palette.status_err)
                                    .on_click(move |_, _, cx| {
                                        let a = aid_unbind_profile.clone();
                                        let _ = this_unbind_profile.update(cx, |w, _| {
                                            w.send_cmd(BackendCmd::BindAccountBrowserProfile {
                                                account_id: a,
                                                profile_dir: None,
                                            });
                                        });
                                    })
                                    .child("解绑"),
                            )
                        }),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(palette.text_muted)
                        .truncate()
                        .child(match (&profile_short_name, profile_exists) {
                            (Some(name), true) => format!("当前绑定：{name}"),
                            (Some(name), false) => format!("原目录已失效（{name}），打开时将自动重建"),
                            (None, _) => "未绑定（首次打开自动创建，或下方手动指定目录）".to_string(),
                        }),
                )
                .child(if privacy_masked {
                    // 浏览器目录名常含邮箱 slug，遮蔽态隐藏输入框避免泄露路径或误覆盖
                    h_flex()
                        .w_full()
                        .px(px(10.))
                        .py(px(6.5))
                        .rounded_lg()
                        .bg(palette.card_solid_bg)
                        .border_1()
                        .border_color(palette.border)
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(palette.text_muted)
                                .child("隐私遮蔽已开启 · Profile 路径已隐藏"),
                        )
                        .child(
                            div()
                                .id("drawer-unmask-profile")
                                .flex_shrink_0()
                                .px(px(8.))
                                .py(px(3.))
                                .rounded_md()
                                .bg(palette.subtle_bg)
                                .cursor_pointer()
                                .hover(|s| s.bg(palette.card_solid_bg))
                                .text_size(px(10.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.accent_indigo)
                                .on_click(move |_, _, cx| {
                                    let _ = this_unmask_profile.update(cx, |w, cx| {
                                        w.toggle_privacy_mask(cx);
                                    });
                                })
                                .child("还原路径"),
                        )
                        .into_any_element()
                } else {
                    h_flex()
                        .w_full()
                        .gap(px(6.))
                        .items_center()
                        .child(div().flex_1().child(Input::new(&m.profile_dir_input)))
                        .child(
                            div()
                                .id("drawer-save-profile-dir")
                                .flex_shrink_0()
                                .px(px(10.))
                                .py(px(6.5))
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
                                    let a = aid_save_profile.clone();
                                    let _ = this_save_profile.update(cx, |w, cx| {
                                        if let Some(ref mm) = w.account_manage_modal {
                                            let dir = mm
                                                .profile_dir_input
                                                .read(cx)
                                                .value()
                                                .trim()
                                                .to_string();
                                            let opt = if dir.is_empty() { None } else { Some(dir) };
                                            w.send_cmd(BackendCmd::BindAccountBrowserProfile {
                                                account_id: a,
                                                profile_dir: opt,
                                            });
                                        }
                                    });
                                })
                                .child("绑定路径"),
                        )
                        .into_any_element()
                })
                .child(
                    h_flex()
                        .id("drawer-open-camoufox")
                        .w_full()
                        .py(px(7.))
                        .px(px(10.))
                        .gap(px(6.))
                        .rounded_lg()
                        .bg(if has_valid_proxy {
                            palette.card_solid_bg
                        } else {
                            palette.subtle_bg
                        })
                        .border_1()
                        .border_color(palette.border)
                        .items_center()
                        .justify_center()
                        .cursor(if has_valid_proxy {
                            CursorStyle::PointingHand
                        } else {
                            CursorStyle::Arrow
                        })
                        .opacity(if has_valid_proxy { 1.0 } else { 0.45 })
                        .hover(|s| s.bg(palette.subtle_bg))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.text_primary)
                        .on_click(move |_, _, cx| {
                            if !has_valid_proxy {
                                return;
                            }
                            let a = aid_open_browser.clone();
                            let _ = this_open_browser.update(cx, |w, cx| {
                                w.trigger_open_account_browser(a, None, cx);
                            });
                        })
                        .child(lucide_icon(CatalogIcon::Globe, 12.5, palette.text_secondary))
                        .child("同出口打开浏览器"),
                ),
        )
        .child(
            v_flex()
                .gap(px(6.))
                .p(px(12.))
                .rounded_xl()
                .bg(palette.muted_surface_bg)
                .border_1()
                .border_color(palette.border)
                .child(
                    h_flex()
                        .w_full()
                        .justify_between()
                        .items_center()
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(5.))
                                .child(lucide_icon(CatalogIcon::Cpu, 13., palette.accent_indigo))
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(palette.text_primary)
                                        .child("双层设备指纹"),
                                ),
                        )
                        .child({
                            let fp_key = format!("regen-fp-{}", acc.id);
                            let fp_armed = ws.is_confirm_armed(&fp_key);
                            let fp_key_click = fp_key;
                            div()
                                .id("drawer-regen-fp")
                                .cursor_pointer()
                                .text_size(px(11.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if fp_armed {
                                    palette.status_err
                                } else {
                                    palette.accent_indigo
                                })
                                .on_click(move |_, _, cx| {
                                    let a = aid_regen.clone();
                                    let k = fp_key_click.clone();
                                    let _ = this_regen.update(cx, |w, cx| {
                                        if w.arm_or_confirm(
                                            &k,
                                            "高危：5 秒内再次点击确认重新生成设备指纹（将更换该号设备标识）",
                                            cx,
                                        ) {
                                            w.send_cmd(BackendCmd::RegenerateFingerprint(a));
                                        }
                                    });
                                })
                                .child(if fp_armed { "确认重生成?" } else { "重新生成" })
                        }),
                )
                .child(
                    h_flex()
                        .w_full()
                        .justify_between()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            div()
                                .text_size(px(10.5))
                                .text_color(palette.text_muted)
                                .truncate()
                                .child(format!(
                                    "agy: {}",
                                    ws.display_sensitive_id(&acc.device_profile.agy_installation_id)
                                )),
                        )
                        .child(
                            div()
                                .id("drawer-copy-agy-id")
                                .cursor_pointer()
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        agy_id_copy.clone(),
                                    ));
                                    let _ = this_copy_agy.update(cx, |w, cx| {
                                        w.set_toast(ToastKind::Ok, "已复制 agy installation_id");
                                        cx.notify();
                                    });
                                })
                                .child(lucide_icon(CatalogIcon::Copy, 11., palette.text_muted)),
                        ),
                )
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(palette.text_faint)
                        .truncate()
                        .child(format!(
                            "desktop: {}",
                            ws.display_sensitive_id(&acc.device_profile.dev_device_id)
                        )),
                ),
        )
        .child({
            let aid_exp = acc.id.clone();
            let rt_copy = acc.token.refresh_token.clone();
            let this_exp = this.clone();
            let this_copy_rt = this.clone();
            v_flex()
                .w_full()
                .gap(px(6.))
                .p(px(10.))
                .rounded_xl()
                .bg(palette.muted_surface_bg)
                .border_1()
                .border_color(palette.border)
                .child(
                    h_flex()
                        .w_full()
                        .justify_between()
                        .items_center()
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(5.))
                                .child(lucide_icon(
                                    CatalogIcon::KeyRound,
                                    12.5,
                                    palette.accent_indigo,
                                ))
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(palette.text_primary)
                                        .child("单号凭证导出"),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(10.5))
                                .text_color(palette.text_muted)
                                .child("明文凭据 · 请妥善保管"),
                        ),
                )
                .child(
                    h_flex()
                        .w_full()
                        .gap(px(8.))
                        .child(
                            h_flex()
                                .id("drawer-export-single-json")
                                .flex_1()
                                .py(px(6.5))
                                .px(px(10.))
                                .gap(px(5.))
                                .rounded_lg()
                                .bg(palette.card_solid_bg)
                                .border_1()
                                .border_color(palette.border)
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .hover(|s| s.bg(palette.subtle_bg))
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .on_click(move |_, _, cx| {
                                    let a = aid_exp.clone();
                                    let _ = this_exp.update(cx, |w, _| {
                                        w.send_cmd(BackendCmd::ExportAccountsToFile {
                                            account_ids: vec![a],
                                            format: crate::core::importer::ExportCredentialFormat::Json,
                                        });
                                    });
                                })
                                .child(lucide_icon(
                                    CatalogIcon::Download,
                                    12.,
                                    palette.accent_indigo,
                                ))
                                .child("导出该号 JSON"),
                        )
                        .child(
                            h_flex()
                                .id("drawer-copy-single-rt")
                                .flex_1()
                                .py(px(6.5))
                                .px(px(10.))
                                .gap(px(5.))
                                .rounded_lg()
                                .bg(palette.card_solid_bg)
                                .border_1()
                                .border_color(palette.border)
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .hover(|s| s.bg(palette.subtle_bg))
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .on_click(move |_, _, cx| {
                                    let rt = rt_copy.trim().to_string();
                                    let _ = this_copy_rt.update(cx, |w, cx| {
                                        if rt.is_empty() {
                                            w.set_toast(
                                                ToastKind::Err,
                                                "该账号未保存有效的 Refresh Token",
                                            );
                                        } else {
                                            cx.write_to_clipboard(ClipboardItem::new_string(rt));
                                            w.set_toast(
                                                ToastKind::Ok,
                                                "已复制明文 Refresh Token 到剪贴板，请妥善保管",
                                            );
                                        }
                                        cx.notify();
                                    });
                                })
                                .child(lucide_icon(
                                    CatalogIcon::Copy,
                                    12.,
                                    palette.text_secondary,
                                ))
                                .child("复制 Refresh Token"),
                        ),
                )
        })
        .child(
            h_flex()
                .w_full()
                .gap(px(8.))
                .pt(px(2.))
                .child(
                    h_flex()
                        .id("drawer-ban-probe")
                        .flex_1()
                        .py(px(7.5))
                        .px(px(10.))
                        .gap(px(6.))
                        .rounded_xl()
                        .border_1()
                        .border_color(if confirm_ban {
                            palette.status_warn
                        } else {
                            palette.border
                        })
                        .bg(if confirm_ban {
                            palette.warn_tint
                        } else {
                            palette.card_solid_bg
                        })
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .text_size(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if confirm_ban {
                            palette.status_warn
                        } else {
                            palette.text_primary
                        })
                        .on_click(move |_, _, cx| {
                            let a = aid_probe.clone();
                            let _ = this_probe.update(cx, |w, cx| {
                                if w.ban_probe_confirm_account_id.as_deref() == Some(&a) {
                                    w.ban_probe_confirm_account_id = None;
                                    w.send_cmd(BackendCmd::ProbeSingleBan(a));
                                } else {
                                    w.ban_probe_confirm_account_id = Some(a);
                                }
                                cx.notify();
                            });
                        })
                        .child(lucide_icon(
                            CatalogIcon::ShieldAlert,
                            13.,
                            if confirm_ban {
                                palette.status_warn
                            } else {
                                palette.text_secondary
                            },
                        ))
                        .child(if confirm_ban {
                            "再次点击确认验封"
                        } else {
                            "推理验封探活"
                        }),
                )
                .child(
                    div()
                        .id("drawer-delete-acc")
                        .px(px(16.))
                        .py(px(7.5))
                        .rounded_xl()
                        .border_1()
                        .border_color(if delete_armed {
                            palette.status_err
                        } else {
                            palette.status_err.opacity(0.4)
                        })
                        .bg(if delete_armed {
                            palette.status_err
                        } else {
                            palette.err_tint
                        })
                        .text_center()
                        .cursor_pointer()
                        .text_size(px(12.))
                        .font_weight(if delete_armed {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if delete_armed {
                            Hsla::from(rgb(0xffffff))
                        } else {
                            palette.status_err
                        })
                        .on_click(move |_, _, cx| {
                            let a = aid_del.clone();
                            let _ = this_del.update(cx, |w, cx| {
                                w.request_delete_account_with_confirm(a, cx);
                            });
                        })
                        .child(if delete_armed { "确认移除?" } else { "移除记录" }),
                ),
        ),
        move |_, cx| {
            let _ = this_dismiss.update(cx, |w, cx| {
                w.close_account_manage_modal(cx);
            });
        },
    )
}

/// OAuth 授权向导弹窗：先选一条已启用且未送中的桥接出口（支持多号共用），再生成授权链接并经该专属端口换码。
pub fn render_oauth_modal(
    ws: &Workspace,
    this: &Entity<Workspace>,
    palette: &Palette,
) -> AnyElement {
    let Some(ref m) = ws.oauth_modal else {
        return div().into_any_element();
    };
    let free = ws.available_free_proxies(None);
    let total_free = free.len();
    let selected_proxy_label = m.selected_proxy_id.as_deref().and_then(|sid| {
        free.iter()
            .find(|p| p.id == sid)
            .map(|p| format!("{} (:{})", p.name, p.effective_port()))
    });
    let filtered_free: Vec<_> = free
        .into_iter()
        .filter(|p| proxy_matches_search(p, &m.proxy_search_query))
        .collect();
    let matched_free = filtered_free.len();
    let this_clear_oauth_search = this.clone();
    let this_close = this.clone();
    let this_start = this.clone();
    let this_open = this.clone();
    let this_open_cfx = this.clone();
    let this_copy = this.clone();
    let this_tab_oauth = this.clone();
    let this_tab_rt = this.clone();
    let this_submit_rt = this.clone();
    let camoufox_ready = ws.camoufox.available;
    let is_rt_mode = m.mode == AddAccountMode::RefreshToken;
    let in_progress = m.in_progress;
    let egress_enabled = ws.settings.proxy_egress_enabled;
    let fallback_label = ws.egress_fallback_label();

    let mut proxy_list = v_flex().w_full().gap(px(5.));
    if total_free == 0 {
        let this_go_px = this.clone();
        let this_local_px = this.clone();
        proxy_list = proxy_list.child(
            h_flex()
                .w_full()
                .p(px(12.))
                .rounded_xl()
                .bg(palette.warn_tint)
                .border_1()
                .border_color(palette.status_warn.opacity(0.3))
                .items_center()
                .justify_between()
                .gap(px(10.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(12.))
                        .text_color(palette.text_primary)
                        .child("还没有代理节点：可直接一键复用本机代理（Clash/v2rayN）快速上手，或前往代理桥导入独立 IP。"),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            div()
                                .id("oauth-create-local-proxy")
                                .px(px(10.))
                                .py(px(5.5))
                                .rounded_lg()
                                .bg(palette.primary_bg)
                                .text_color(palette.primary_fg)
                                .cursor_pointer()
                                .hover(|s| s.opacity(0.9))
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .on_click(move |_, _, cx| {
                                    let _ = this_local_px.update(cx, |w, _| {
                                        w.send_cmd(BackendCmd::CreateLocalProxyNode {
                                            addr: None,
                                            bind_unbound_accounts: false,
                                        });
                                    });
                                })
                                .child("一键使用本机代理"),
                        )
                        .child(
                            div()
                                .id("oauth-go-proxies")
                                .px(px(10.))
                                .py(px(5.5))
                                .rounded_lg()
                                .bg(palette.card_solid_bg)
                                .border_1()
                                .border_color(palette.border)
                                .cursor_pointer()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.accent_indigo)
                                .on_click(move |_, window, cx| {
                                    let _ = this_go_px.update(cx, |w, cx| {
                                        w.close_oauth_modal(cx);
                                        w.switch_tab(crate::ui::workspace::NavTab::Proxies, window, cx);
                                    });
                                })
                                .child("前往代理桥 →"),
                        ),
                ),
        );
    } else if filtered_free.is_empty() {
        proxy_list = proxy_list.child(
            div()
                .p(px(12.))
                .rounded_xl()
                .bg(palette.subtle_bg)
                .text_size(px(12.))
                .text_color(palette.text_muted)
                .child(format!("未找到匹配「{}」的代理节点，可清空搜索重试。", m.proxy_search_query)),
        );
    } else {
        for p in filtered_free {
            let selected = m.selected_proxy_id.as_deref() == Some(p.id.as_str());
            let pid = p.id.clone();
            let this_sel = this.clone();
            let up = ws.is_bridge_listening(&p.id);
            let st = ws.proxy_bind_stats(&p.id);
            let bind_tag = if st.total == 0 {
                "空闲".to_string()
            } else if st.active == st.total {
                format!("在用 {} 号", st.active)
            } else {
                format!("在用 {} / 共 {} 号", st.active, st.total)
            };
            let cc = p
                .country_code
                .as_deref()
                .map(|c| format!("[{c}] "))
                .unwrap_or_default();
            proxy_list = proxy_list.child(
                h_flex()
                    .id(SharedString::from(format!("oauth-pick-{}", p.id)))
                    .w_full()
                    .px(px(10.))
                    .py(px(7.))
                    .rounded_xl()
                    .border_1()
                    .border_color(if selected {
                        palette.border_strong
                    } else {
                        palette.border
                    })
                    .bg(if selected {
                        palette.indigo_tint
                    } else {
                        palette.muted_surface_bg
                    })
                    .justify_between()
                    .items_center()
                    .cursor_pointer()
                    .on_click(move |_, _, cx| {
                        let pid_c = pid.clone();
                        let _ = this_sel.update(cx, |w, cx| {
                            if let Some(ref mut om) = w.oauth_modal {
                                if !om.in_progress {
                                    om.selected_proxy_id = Some(pid_c);
                                }
                            }
                            cx.notify();
                        });
                    })
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(7.))
                            .min_w_0()
                            .child(status_dot(
                                if up { palette.status_ok } else { palette.status_warn },
                                up,
                                6.5,
                            ))
                            .child(
                                div()
                                    .min_w_0()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_primary)
                                    .truncate()
                                    .child(format!(
                                        "{cc}{} · 127.0.0.1:{} · {} · {bind_tag}",
                                        p.name,
                                        p.effective_port(),
                                        p.last_egress_ip.as_deref().unwrap_or("待实测 IP")
                                    )),
                            )
                            .when(p.is_mihomo(), |el| {
                                el.child(
                                    div()
                                        .flex_shrink_0()
                                        .px(px(5.))
                                        .py(px(1.))
                                        .rounded_md()
                                        .bg(palette.indigo_tint)
                                        .border_1()
                                        .border_color(palette.border)
                                        .text_size(px(9.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(palette.accent_indigo)
                                        .child(ws.settings.active_kernel_display_name()),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if selected {
                                palette.accent_indigo
                            } else {
                                palette.text_muted
                            })
                            .child(if selected { "已选中" } else { "选择" }),
                    ),
            );
        }
    }

    let auth_url_copy = m.auth_url.clone();
    let this_dismiss_oauth = this.clone();

    modal_backdrop(
        "oauth-modal-backdrop",
        v_flex()
            .id("oauth-modal-card")
            .w(px(580.))
            .max_h(px(640.))
            .overflow_y_scroll()
            .p(px(22.))
            .gap(px(14.))
            .rounded_2xl()
            .bg(palette.panel_bg)
            .border_1()
            .border_color(palette.border)
            .shadow(palette.card_shadow(true))
            .child(
                h_flex()
                    .w_full()
                    .justify_between()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(8.))
                            .child(div().flex_shrink_0().child(lucide_icon(
                                CatalogIcon::ShieldCheck,
                                17.,
                                palette.accent_indigo,
                            )))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(15.5))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(palette.text_primary)
                                    .child(match m.reauth_email.as_deref() {
                                        Some(email) => {
                                            format!("重新授权 · {}", ws.display_email(email))
                                        }
                                        None => "添加账号".to_string(),
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .id("oauth-close")
                            .flex_shrink_0()
                            .cursor_pointer()
                            .on_click(move |_, _, cx| {
                                let _ = this_close.update(cx, |w, cx| w.close_oauth_modal(cx));
                            })
                            .child(lucide_icon(CatalogIcon::X, 16., palette.text_muted)),
                    ),
            )
            // 模式切换：浏览器 OAuth / 纯 Refresh Token 直录
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .p(px(3.))
                    .gap(px(4.))
                    .rounded_xl()
                    .bg(palette.subtle_bg)
                    .border_1()
                    .border_color(palette.border)
                    .child(
                        h_flex()
                            .id("add-mode-oauth")
                            .flex_1()
                            .min_w_0()
                            .px(px(6.))
                            .py(px(6.5))
                            .gap(px(5.))
                            .rounded_lg()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .bg(if !is_rt_mode {
                                palette.card_solid_bg
                            } else {
                                Hsla::transparent_black()
                            })
                            .when(!is_rt_mode, |el| el.shadow(palette.card_shadow(false)))
                            .text_size(px(12.))
                            .font_weight(if !is_rt_mode {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(if !is_rt_mode {
                                palette.text_primary
                            } else {
                                palette.text_muted
                            })
                            .on_click(move |_, _, cx| {
                                let _ = this_tab_oauth.update(cx, |w, cx| {
                                    if let Some(ref mut om) = w.oauth_modal {
                                        om.mode = AddAccountMode::OAuth;
                                        om.error = None;
                                        om.status_text =
                                            "选择出口后生成授权链接，并在同出口 Camoufox 中完成登录。"
                                                .into();
                                    }
                                    cx.notify();
                                });
                            })
                            .child(div().flex_shrink_0().child(lucide_icon(
                                CatalogIcon::Globe,
                                12.5,
                                if !is_rt_mode {
                                    palette.text_primary
                                } else {
                                    palette.text_muted
                                },
                            )))
                            .child(div().truncate().child("浏览器登录（OAuth）")),
                    )
                    .child(
                        h_flex()
                            .id("add-mode-rt")
                            .flex_1()
                            .min_w_0()
                            .px(px(6.))
                            .py(px(6.5))
                            .gap(px(5.))
                            .rounded_lg()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .bg(if is_rt_mode {
                                palette.card_solid_bg
                            } else {
                                Hsla::transparent_black()
                            })
                            .when(is_rt_mode, |el| el.shadow(palette.card_shadow(false)))
                            .text_size(px(12.))
                            .font_weight(if is_rt_mode {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(if is_rt_mode {
                                palette.text_primary
                            } else {
                                palette.text_muted
                            })
                            .on_click(move |_, _, cx| {
                                let _ = this_tab_rt.update(cx, |w, cx| {
                                    if let Some(ref mut om) = w.oauth_modal {
                                        om.mode = AddAccountMode::RefreshToken;
                                        om.error = None;
                                        om.status_text =
                                            "粘贴 refresh_token (1//...) 即可，系统将经所选出口自动换票并识别邮箱。"
                                                .into();
                                    }
                                    cx.notify();
                                });
                            })
                            .child(div().flex_shrink_0().child(lucide_icon(
                                CatalogIcon::KeyRound,
                                12.5,
                                if is_rt_mode {
                                    palette.text_primary
                                } else {
                                    palette.text_muted
                                },
                            )))
                            .child(div().truncate().child("凭证直录（RT）")),
                    )
                    .child({
                        let this_to_import = this.clone();
                        h_flex()
                            .id("add-mode-batch-import")
                            .flex_shrink_0()
                            .px(px(10.))
                            .py(px(6.5))
                            .gap(px(4.))
                            .rounded_lg()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(|s| s.bg(palette.card_solid_bg))
                            .text_size(px(12.))
                            .text_color(palette.text_muted)
                            .on_click(move |_, window, cx| {
                                let _ = this_to_import.update(cx, |w, cx| {
                                    w.close_oauth_modal(cx);
                                    w.open_import_modal(window, cx);
                                });
                            })
                            .child(div().flex_shrink_0().child(lucide_icon(
                                CatalogIcon::Upload,
                                12.5,
                                palette.text_muted,
                            )))
                            .child("目录导入")
                    }),
            )
            .when(!egress_enabled, |el| {
                el.child(
                    h_flex()
                        .w_full()
                        .p(px(11.))
                        .gap(px(8.))
                        .rounded_xl()
                        .bg(palette.ok_tint)
                        .border_1()
                        .border_color(palette.status_ok.opacity(0.35))
                        .items_center()
                        .child(status_dot(palette.status_ok, true, 7.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(12.))
                                .text_color(palette.text_primary)
                                .child(format!(
                                    "当前已关闭账号代理出口，将直接经 {fallback_label} 完成授权与换票（无需绑定独立代理节点）。"
                                )),
                        ),
                )
            })
            .when(egress_enabled, |el| {
                el.child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(palette.text_secondary)
                                .child("选择此账号绑定的代理出口（支持多号共用）："),
                        )
                        .when(total_free > 0, |el2| {
                            el2.child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(palette.text_muted)
                                    .child(if m.proxy_search_query.is_empty() {
                                        format!("共 {total_free} 个")
                                    } else {
                                        format!("匹配 {matched_free} / {total_free}")
                                    }),
                            )
                        }),
                )
                .when(total_free > 0, |el2| {
                    el2.child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .gap(px(6.))
                            .child(div().flex_1().min_w_0().child(Input::new(&m.proxy_search_input)))
                            .when(!m.proxy_search_query.is_empty(), |el3| {
                                el3.child(
                                    div()
                                        .id("oauth-proxy-search-clear")
                                        .flex_shrink_0()
                                        .px(px(9.))
                                        .py(px(5.5))
                                        .rounded_lg()
                                        .border_1()
                                        .border_color(palette.border)
                                        .bg(palette.card_solid_bg)
                                        .cursor_pointer()
                                        .hover(|s| s.bg(palette.subtle_bg))
                                        .text_size(px(11.5))
                                        .text_color(palette.text_secondary)
                                        .on_click(move |_, window, cx| {
                                            let _ = this_clear_oauth_search.update(cx, |w, cx| {
                                                if let Some(ref mut om) = w.oauth_modal {
                                                    om.proxy_search_query.clear();
                                                    om.proxy_search_input.update(cx, |s, cx| {
                                                        s.set_value("", window, cx);
                                                    });
                                                }
                                                cx.notify();
                                            });
                                        })
                                        .child("清空"),
                                )
                            }),
                    )
                })
                .when_some(
                    selected_proxy_label.filter(|_| !m.proxy_search_query.is_empty()),
                    |el2, lbl| {
                        el2.child(
                            div()
                                .text_size(px(11.))
                                .text_color(palette.accent_indigo)
                                .child(format!("当前已选出口：{lbl}")),
                        )
                    },
                )
                .child(
                    div()
                        .w_full()
                        .on_scroll_wheel(|_, _, cx| {
                            cx.stop_propagation();
                        })
                        .child(
                            div()
                                .id("oauth-proxy-scroll")
                                .max_h(px(195.))
                                .overflow_y_scroll()
                                .pr(px(3.))
                                .child(proxy_list),
                        ),
                )
            })
            .when(is_rt_mode, |el| {
                el.child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .gap(px(6.))
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.text_secondary)
                                .child("Refresh Token 或含 refresh_token 的 JSON（无需手填邮箱）："),
                        )
                        .child(div().w_full().min_w_0().child(Input::new(&m.rt_input))),
                )
            })
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .p(px(10.))
                    .rounded_xl()
                    .bg(palette.subtle_bg)
                    .text_size(px(12.))
                    .text_color(palette.text_secondary)
                    .child(m.status_text.clone()),
            )
            .when_some(m.error.clone(), |el, err| {
                el.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .p(px(10.))
                        .rounded_xl()
                        .bg(palette.err_tint)
                        .text_size(px(12.))
                        .text_color(palette.status_err)
                        .child(err),
                )
            })
            .when(is_rt_mode, |el| {
                el.child(
                    h_flex().justify_end().child(
                        h_flex()
                            .id("rt-submit-btn")
                            .items_center()
                            .gap(px(6.))
                            .px(px(16.))
                            .py(px(8.))
                            .rounded_lg()
                            .bg(palette.brand_gradient())
                            .shadow(palette.button_shadow())
                            .cursor(if in_progress {
                                CursorStyle::Arrow
                            } else {
                                CursorStyle::PointingHand
                            })
                            .opacity(if in_progress { 0.55 } else { 1.0 })
                            .text_size(px(12.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.primary_fg)
                            .on_click(move |_, _, cx| {
                                if in_progress {
                                    return;
                                }
                                let _ = this_submit_rt.update(cx, |w, cx| {
                                    w.submit_rt_via_proxy(cx);
                                });
                            })
                            .child(lucide_icon(CatalogIcon::Check, 13., palette.primary_fg))
                            .child(if in_progress {
                                "验证导入中..."
                            } else if egress_enabled {
                                "经所选出口验证并导入"
                            } else {
                                "验证并导入账号"
                            }),
                    ),
                )
            })
            .when(!is_rt_mode, |el| {
                el.when_some(m.auth_url.clone(), |el, url| {
                    el.child(
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .gap(px(8.))
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .p(px(9.))
                                    .rounded_xl()
                                    .border_1()
                                    .border_color(palette.border)
                                    .bg(palette.muted_surface_bg)
                                    .text_size(px(11.))
                                    .text_color(palette.text_muted)
                                    .child(if url.chars().count() > 120 {
                                        let prefix: String = url.chars().take(120).collect();
                                        format!("{prefix}...")
                                    } else {
                                        url
                                    }),
                            )
                            .child(
                                h_flex()
                                    .gap(px(7.))
                                    .flex_wrap()
                                    .child(
                                        h_flex()
                                            .id("oauth-open-camoufox")
                                            .items_center()
                                            .gap(px(5.))
                                            .px(px(12.))
                                            .py(px(7.))
                                            .rounded_lg()
                                            .bg(palette.brand_gradient())
                                            .when(camoufox_ready, |el| el.cursor_pointer())
                                            .opacity(if camoufox_ready { 1.0 } else { 0.5 })
                                            .text_size(px(12.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(palette.primary_fg)
                                            .on_click(move |_, _, cx| {
                                                if !camoufox_ready {
                                                    return;
                                                }
                                                let _ = this_open_cfx.update(cx, |w, cx| {
                                                    w.open_oauth_url_in_camoufox(cx);
                                                });
                                            })
                                            .child(lucide_icon(
                                                CatalogIcon::Globe,
                                                12.5,
                                                palette.primary_fg,
                                            ))
                                            .child(if camoufox_ready {
                                                "隔离浏览器打开（推荐）"
                                            } else {
                                                "Camoufox 未就绪"
                                            }),
                                    )
                                    .child(
                                        h_flex()
                                            .id("oauth-copy-url")
                                            .items_center()
                                            .gap(px(5.))
                                            .px(px(11.))
                                            .py(px(7.))
                                            .rounded_lg()
                                            .border_1()
                                            .border_color(palette.border)
                                            .bg(palette.card_solid_bg)
                                            .cursor_pointer()
                                            .hover(|s| s.bg(palette.subtle_bg))
                                            .text_size(px(12.))
                                            .text_color(palette.text_primary)
                                            .on_click(move |_, _, cx| {
                                                if let Some(ref u) = auth_url_copy {
                                                    cx.write_to_clipboard(
                                                        ClipboardItem::new_string(u.clone()),
                                                    );
                                                    let _ = this_copy.update(cx, |w, cx| {
                                                        w.set_toast(ToastKind::Ok, "授权链接已复制");
                                                        cx.notify();
                                                    });
                                                }
                                            })
                                            .child(lucide_icon(
                                                CatalogIcon::Copy,
                                                12.,
                                                palette.text_secondary,
                                            ))
                                            .child("复制链接"),
                                    )
                                    .child(
                                        h_flex()
                                            .id("oauth-open-browser")
                                            .items_center()
                                            .gap(px(5.))
                                            .px(px(11.))
                                            .py(px(7.))
                                            .rounded_lg()
                                            .border_1()
                                            .border_color(palette.border)
                                            .bg(palette.card_solid_bg)
                                            .cursor_pointer()
                                            .hover(|s| s.bg(palette.subtle_bg))
                                            .text_size(px(12.))
                                            .text_color(palette.text_secondary)
                                            .on_click(move |_, _, cx| {
                                                let _ = this_open.update(cx, |w, cx| {
                                                    w.open_oauth_url_in_browser(cx);
                                                });
                                            })
                                            .child(lucide_icon(
                                                CatalogIcon::ExternalLink,
                                                12.,
                                                palette.text_secondary,
                                            ))
                                            .child("系统浏览器"),
                                    ),
                            ),
                    )
                })
                .when(m.auth_url.is_none(), |el| {
                    el.child(
                        h_flex().justify_end().child(
                            h_flex()
                                .id("oauth-start-btn")
                                .items_center()
                                .gap(px(6.))
                                .px(px(16.))
                                .py(px(8.))
                                .rounded_lg()
                                .bg(palette.brand_gradient())
                                .shadow(palette.button_shadow())
                                .cursor_pointer()
                                .text_size(px(12.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.primary_fg)
                                .on_click(move |_, _, cx| {
                                    let _ = this_start.update(cx, |w, cx| w.start_oauth(cx));
                                })
                                .child(lucide_icon(CatalogIcon::Zap, 13., palette.primary_fg))
                                .child("生成授权链接并启动本地回调"),
                        ),
                    )
                })
            }),
        move |_, cx| {
            let _ = this_dismiss_oauth.update(cx, |w, cx| w.close_oauth_modal(cx));
        },
    )
}

/// 本地批量导入账号凭据弹窗（支持 Cockpit Tools 本机加密目录 / 导出 JSON 备份包 / `----` 分隔文本 / Antigravity Tools 目录）。
pub fn render_import_modal(
    ws: &Workspace,
    this: &Entity<Workspace>,
    palette: &Palette,
) -> AnyElement {
    let Some(ref m) = ws.import_modal else {
        return div().into_any_element();
    };
    let this_close = this.clone();
    let this_dismiss = this.clone();
    let this_imp_path = this.clone();
    let this_imp_text = this.clone();
    let this_q_cockpit = this.clone();
    let this_q_agtools = this.clone();

    let cockpit_path = crate::core::importer::detect_cockpit_tools_accounts_dir();
    let cockpit_detected = cockpit_path.exists();
    let cockpit_dir = cockpit_path.display().to_string();
    let ag_tools_path = crate::core::importer::detect_antigravity_tools_accounts_dir();
    let ag_tools_detected = ag_tools_path.exists();
    let ag_tools_dir = ag_tools_path.display().to_string();

    modal_backdrop(
        "import-modal-backdrop",
        v_flex()
            .id("import-modal-card")
            .w(px(560.))
            .max_h(px(640.))
            .overflow_y_scroll()
            .p(px(22.))
            .gap(px(14.))
            .rounded_2xl()
            .bg(palette.panel_bg)
            .border_1()
            .border_color(palette.border)
            .shadow(palette.card_shadow(true))
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .justify_between()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(8.))
                            .child(div().flex_shrink_0().child(lucide_icon(
                                CatalogIcon::FolderInput,
                                17.,
                                palette.accent_indigo,
                            )))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(15.5))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(palette.text_primary)
                                    .child("批量导入账号凭据（Cockpit / Antigravity Tools）"),
                            ),
                    )
                    .child(
                        div()
                            .id("imp-close")
                            .flex_shrink_0()
                            .cursor_pointer()
                            .on_click(move |_, _, cx| {
                                let _ = this_close.update(cx, |w, cx| {
                                    w.import_modal = None;
                                    cx.notify();
                                });
                            })
                            .child(lucide_icon(CatalogIcon::X, 16., palette.text_muted)),
                    ),
            )
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .gap(px(10.))
                    .p(px(14.))
                    .rounded_xl()
                    .bg(palette.muted_surface_bg)
                    .border_1()
                    .border_color(palette.border)
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text_primary)
                            .child("方式一：从本地目录或导出文件导入（只读解密落盘，不自动发网）"),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .gap(px(6.))
                            .flex_wrap()
                            .child(
                                div()
                                    .id("imp-quick-cockpit")
                                    .px(px(9.))
                                    .py(px(3.5))
                                    .rounded_full()
                                    .bg(if cockpit_detected {
                                        palette.ok_tint
                                    } else {
                                        palette.subtle_bg
                                    })
                                    .border_1()
                                    .border_color(if cockpit_detected {
                                        palette.status_ok.opacity(0.35)
                                    } else {
                                        palette.border
                                    })
                                    .cursor_pointer()
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if cockpit_detected {
                                        palette.status_ok
                                    } else {
                                        palette.text_secondary
                                    })
                                    .on_click(move |_, window, cx| {
                                        let p = cockpit_dir.clone();
                                        let _ = this_q_cockpit.update(cx, |w, cx| {
                                            w.set_import_quick_path(&p, window, cx);
                                        });
                                    })
                                    .child(if cockpit_detected {
                                        "Cockpit Tools · 已探测"
                                    } else {
                                        "填入 Cockpit Tools 目录"
                                    }),
                            )
                            .child(
                                div()
                                    .id("imp-quick-agtools")
                                    .px(px(9.))
                                    .py(px(3.5))
                                    .rounded_full()
                                    .bg(if ag_tools_detected {
                                        palette.ok_tint
                                    } else {
                                        palette.subtle_bg
                                    })
                                    .border_1()
                                    .border_color(if ag_tools_detected {
                                        palette.status_ok.opacity(0.35)
                                    } else {
                                        palette.border
                                    })
                                    .cursor_pointer()
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if ag_tools_detected {
                                        palette.status_ok
                                    } else {
                                        palette.text_secondary
                                    })
                                    .on_click(move |_, window, cx| {
                                        let p = ag_tools_dir.clone();
                                        let _ = this_q_agtools.update(cx, |w, cx| {
                                            w.set_import_quick_path(&p, window, cx);
                                        });
                                    })
                                    .child(if ag_tools_detected {
                                        "Antigravity Tools · 已探测"
                                    } else {
                                        "填入 Antigravity Tools 目录"
                                    }),
                            ),
                    )
                    .child(div().w_full().min_w_0().child(Input::new(&m.path_input)))
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .justify_between()
                            .items_center()
                            .gap(px(10.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(11.))
                                    .text_color(palette.text_muted)
                                    .child("支持 ~/.cockpit_tools、~/.antigravity_cockpit、~/.antigravity_tools 或导出 JSON / 文本文件"),
                            )
                            .child(
                                div()
                                    .id("imp-path-submit")
                                    .flex_shrink_0()
                                    .px(px(14.))
                                    .py(px(6.5))
                                    .rounded_lg()
                                    .bg(palette.primary_bg)
                                    .cursor_pointer()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.primary_fg)
                                    .on_click(move |_, _, cx| {
                                        let _ = this_imp_path.update(cx, |w, cx| {
                                            if let Some(ref mut im) = w.import_modal {
                                                let p =
                                                    im.path_input.read(cx).value().trim().to_string();
                                                if p.is_empty() {
                                                    im.error =
                                                        Some("请填写本地目录或导出文件路径".into());
                                                    cx.notify();
                                                    return;
                                                }
                                                let expanded =
                                                    crate::core::importer::expand_user_path(&p);
                                                let cmd = if !expanded.exists()
                                                    && (p.starts_with('{')
                                                        || p.starts_with('[')
                                                        || p.contains("----"))
                                                {
                                                    BackendCmd::ImportAccountsText(p)
                                                } else {
                                                    BackendCmd::ImportAccountsPath(expanded)
                                                };
                                                w.import_modal = None;
                                                w.send_cmd(cmd);
                                                cx.notify();
                                            }
                                        });
                                    })
                                    .child("导入路径"),
                            ),
                    ),
            )
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .gap(px(10.))
                    .p(px(14.))
                    .rounded_xl()
                    .bg(palette.muted_surface_bg)
                    .border_1()
                    .border_color(palette.border)
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text_primary)
                            .child("方式二：直接粘贴导出 JSON 或分隔文本"),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_size(px(11.))
                            .text_color(palette.text_muted)
                            .child("兼容本工具 / Cockpit Tools 导出 JSON、多平台迁移包及 email----refresh_token 行（自动保留备注并剥离明文密码与 2FA）"),
                    )
                    .child(div().w_full().min_w_0().child(Input::new(&m.paste_input)))
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .justify_between()
                            .items_center()
                            .gap(px(10.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(11.))
                                    .text_color(palette.text_muted)
                                    .child("无邮箱单条 Refresh Token 直录请使用「添加账号 → 凭证直录」"),
                            )
                            .child(
                                div()
                                    .id("imp-paste-submit")
                                    .flex_shrink_0()
                                    .px(px(14.))
                                    .py(px(6.5))
                                    .rounded_lg()
                                    .bg(palette.brand_gradient())
                                    .cursor_pointer()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.primary_fg)
                                    .on_click(move |_, _, cx| {
                                        let _ = this_imp_text.update(cx, |w, cx| {
                                            if let Some(ref mut im) = w.import_modal {
                                                let raw = im
                                                    .paste_input
                                                    .read(cx)
                                                    .value()
                                                    .trim()
                                                    .to_string();
                                                if raw.is_empty() {
                                                    im.error = Some(
                                                        "请粘贴导出的 JSON 或分隔行账号文本".into(),
                                                    );
                                                    cx.notify();
                                                    return;
                                                }
                                                w.import_modal = None;
                                                w.send_cmd(BackendCmd::ImportAccountsText(raw));
                                                cx.notify();
                                            }
                                        });
                                    })
                                    .child("导入粘贴内容"),
                            ),
                    ),
            )
            .when_some(m.error.clone(), |el, err| {
                el.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(px(12.))
                        .text_color(palette.status_err)
                        .child(err),
                )
            }),
        move |_, cx| {
            let _ = this_dismiss.update(cx, |w, cx| {
                w.import_modal = None;
                cx.notify();
            });
        },
    )
}

/// 新增/编辑桥接节点或批量导入 `registry.json` / `relays.json` 弹窗。
pub fn render_proxy_modal(
    ws: &Workspace,
    this: &Entity<Workspace>,
    palette: &Palette,
) -> AnyElement {
    let Some(ref m) = ws.proxy_modal else {
        return div().into_any_element();
    };
    let this_close = this.clone();
    let this_save = this.clone();
    let this_v6 = this.clone();
    let this_mode_managed = this.clone();
    let this_mode_ext = this.clone();
    let this_q_reg = this.clone();
    let this_clip_batch = this.clone();
    let this_clip_smart = this.clone();
    let this_scheme_socks = this.clone();
    let this_scheme_http = this.clone();

    let title = if m.batch_mode {
        "批量导入代理节点 (文本 / v2ray 链接 / JSON)"
    } else if m.editing_id.is_some() {
        "编辑桥接出口节点"
    } else {
        "新增专属桥接出口"
    };

    let mut body = v_flex().w_full().min_w_0().gap(px(10.));
    if m.batch_mode {
        let reg_path = ws.settings.browser_registry_path.clone();
        body = body
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .text_size(px(12.))
                    .text_color(palette.text_muted)
                    .child("每行一条，支持 v2ray Base64（socks://b64@host:port#名）、socks5:// / http://、host:port:user:pass，或粘贴 registry.json / relays.json 路径。"),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap(px(6.))
                    .flex_wrap()
                    .child(
                        h_flex()
                            .id("px-batch-paste-clip")
                            .items_center()
                            .gap(px(4.))
                            .px(px(8.5))
                            .py(px(3.5))
                            .rounded_full()
                            .bg(palette.subtle_bg)
                            .border_1()
                            .border_color(palette.border)
                            .cursor_pointer()
                            .hover(|s| s.border_color(palette.border_strong))
                            .text_size(px(10.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.text_primary)
                            .on_click(move |_, window, cx| {
                                let _ = this_clip_batch.update(cx, |w, cx| {
                                    w.paste_smart_proxy_from_clipboard(window, cx);
                                });
                            })
                            .child(lucide_icon(CatalogIcon::Sparkles, 11., palette.accent_indigo))
                            .child("从剪贴板粘贴"),
                    )
                    .when(!reg_path.trim().is_empty(), |el| {
                        el.child(
                            div()
                                .id("px-quick-reg")
                                .px(px(8.5))
                                .py(px(3.5))
                                .rounded_full()
                                .bg(palette.indigo_tint)
                                .cursor_pointer()
                                .text_size(px(10.5))
                                .text_color(palette.accent_indigo)
                                .on_click(move |_, window, cx| {
                                    let p = reg_path.clone();
                                    let _ = this_q_reg.update(cx, |w, cx| {
                                        w.set_proxy_batch_quick_path(&p, window, cx);
                                    });
                                })
                                .child("填入已配置的节点台账路径"),
                        )
                    }),
            )
            .child(div().w_full().min_w_0().child(Input::new(&m.batch_text)));
    } else {
        use crate::bridge::upstream::UpstreamScheme;
        let is_socks5 = m.scheme == UpstreamScheme::Socks5;
        body = body
            // 桥接模式选择（双模切换）
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(8.))
                    .child(
                        h_flex()
                            .id("pm-mode-managed")
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .p(px(9.))
                            .rounded_xl()
                            .border_1()
                            .border_color(if m.bridge_mode == BridgeMode::Managed {
                                palette.border_strong
                            } else {
                                palette.border
                            })
                            .bg(if m.bridge_mode == BridgeMode::Managed {
                                palette.indigo_tint
                            } else {
                                palette.muted_surface_bg
                            })
                            .cursor_pointer()
                            .gap(px(6.))
                            .items_center()
                            .on_click(move |_, _, cx| {
                                let _ = this_mode_managed.update(cx, |w, cx| {
                                    if let Some(ref mut pm) = w.proxy_modal {
                                        pm.bridge_mode = BridgeMode::Managed;
                                    }
                                    cx.notify();
                                });
                            })
                            .child(div().flex_shrink_0().child(lucide_icon(
                                CatalogIcon::Waypoints,
                                14.,
                                palette.accent_indigo,
                            )))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .w_full()
                                            .min_w_0()
                                            .text_size(px(12.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(palette.text_primary)
                                            .child("内置双协议托管 (109XX)"),
                                    )
                                    .child(
                                        div()
                                            .w_full()
                                            .min_w_0()
                                            .text_size(px(10.))
                                            .text_color(palette.text_muted)
                                            .child("独立常驻 + 实时域名监控"),
                                    ),
                            ),
                    )
                    .child(
                        h_flex()
                            .id("pm-mode-external")
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .p(px(9.))
                            .rounded_xl()
                            .border_1()
                            .border_color(if m.bridge_mode == BridgeMode::External {
                                palette.border_strong
                            } else {
                                palette.border
                            })
                            .bg(if m.bridge_mode == BridgeMode::External {
                                palette.cyan_tint
                            } else {
                                palette.muted_surface_bg
                            })
                            .cursor_pointer()
                            .gap(px(6.))
                            .items_center()
                            .on_click(move |_, _, cx| {
                                let _ = this_mode_ext.update(cx, |w, cx| {
                                    if let Some(ref mut pm) = w.proxy_modal {
                                        pm.bridge_mode = BridgeMode::External;
                                    }
                                    cx.notify();
                                });
                            })
                            .child(div().flex_shrink_0().child(lucide_icon(
                                CatalogIcon::Plug,
                                14.,
                                palette.accent_cyan,
                            )))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .w_full()
                                            .min_w_0()
                                            .text_size(px(12.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(palette.text_primary)
                                            .child("复用已有端口 (108XX)"),
                                    )
                                    .child(
                                        div()
                                            .w_full()
                                            .min_w_0()
                                            .text_size(px(10.))
                                            .text_color(palette.text_muted)
                                            .child("复用本机已有本地代理端口"),
                                    ),
                            ),
                    ),
            )
            // 智能识别粘贴区（托管模式）
            .when(m.bridge_mode == BridgeMode::Managed, |el| {
                el.child(
                    v_flex()
                        .w_full()
                        .p(px(10.))
                        .gap(px(6.))
                        .rounded_xl()
                        .bg(palette.muted_surface_bg)
                        .border_1()
                        .border_color(palette.border)
                        .child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .justify_between()
                                .gap(px(8.))
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap(px(5.))
                                        .child(lucide_icon(
                                            CatalogIcon::Sparkles,
                                            12.5,
                                            palette.accent_indigo,
                                        ))
                                        .child(
                                            div()
                                                .text_size(px(12.))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(palette.text_primary)
                                                .child("智能识别"),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .id("pm-smart-paste-btn")
                                        .items_center()
                                        .gap(px(4.))
                                        .px(px(8.))
                                        .py(px(3.))
                                        .rounded_md()
                                        .bg(palette.card_solid_bg)
                                        .border_1()
                                        .border_color(palette.border)
                                        .cursor_pointer()
                                        .hover(|s| s.border_color(palette.border_strong).bg(palette.subtle_bg))
                                        .text_size(px(11.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette.text_primary)
                                        .on_click(move |_, window, cx| {
                                            let _ = this_clip_smart.update(cx, |w, cx| {
                                                w.paste_smart_proxy_from_clipboard(window, cx);
                                            });
                                        })
                                        .child(lucide_icon(
                                            CatalogIcon::Copy,
                                            11.,
                                            palette.text_secondary,
                                        ))
                                        .child("剪贴板识别"),
                                ),
                        )
                        .child(Input::new(&m.smart_input))
                        .when_some(m.smart_hint.clone(), |box_el, (ok, msg)| {
                            box_el.child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(if ok {
                                        palette.status_ok
                                    } else {
                                        palette.status_warn
                                    })
                                    .truncate()
                                    .child(msg),
                            )
                        }),
                )
            })
            // 协议 + 主机 + 端口 + 用户名 + 密码（拆填表单）
            .when(m.bridge_mode == BridgeMode::Managed, |el| {
                el.child(
                    v_flex()
                        .w_full()
                        .gap(px(8.))
                        .child(
                            v_flex()
                                .w_full()
                                .gap(px(4.))
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette.text_secondary)
                                        .child("代理地址"),
                                )
                                .child(
                                    h_flex()
                                        .w_full()
                                        .items_center()
                                        .gap(px(6.))
                                        .child(
                                            h_flex()
                                                .flex_shrink_0()
                                                .p(px(2.5))
                                                .rounded_lg()
                                                .bg(palette.subtle_bg)
                                                .border_1()
                                                .border_color(palette.border)
                                                .gap(px(2.))
                                                .child(
                                                    div()
                                                        .id("pm-scheme-socks5")
                                                        .px(px(8.))
                                                        .py(px(4.))
                                                        .rounded_md()
                                                        .cursor_pointer()
                                                        .bg(if is_socks5 {
                                                            palette.card_solid_bg
                                                        } else {
                                                            Hsla::transparent_black()
                                                        })
                                                        .text_size(px(11.))
                                                        .font_weight(if is_socks5 {
                                                            FontWeight::SEMIBOLD
                                                        } else {
                                                            FontWeight::MEDIUM
                                                        })
                                                        .text_color(if is_socks5 {
                                                            palette.text_primary
                                                        } else {
                                                            palette.text_muted
                                                        })
                                                        .on_click(move |_, _, cx| {
                                                            let _ = this_scheme_socks.update(
                                                                cx,
                                                                |w, cx| {
                                                                    if let Some(ref mut pm) =
                                                                        w.proxy_modal
                                                                    {
                                                                        pm.scheme =
                                                                            UpstreamScheme::Socks5;
                                                                    }
                                                                    cx.notify();
                                                                },
                                                            );
                                                        })
                                                        .child("SOCKS5"),
                                                )
                                                .child(
                                                    div()
                                                        .id("pm-scheme-http")
                                                        .px(px(8.))
                                                        .py(px(4.))
                                                        .rounded_md()
                                                        .cursor_pointer()
                                                        .bg(if !is_socks5 {
                                                            palette.card_solid_bg
                                                        } else {
                                                            Hsla::transparent_black()
                                                        })
                                                        .text_size(px(11.))
                                                        .font_weight(if !is_socks5 {
                                                            FontWeight::SEMIBOLD
                                                        } else {
                                                            FontWeight::MEDIUM
                                                        })
                                                        .text_color(if !is_socks5 {
                                                            palette.text_primary
                                                        } else {
                                                            palette.text_muted
                                                        })
                                                        .on_click(move |_, _, cx| {
                                                            let _ = this_scheme_http.update(
                                                                cx,
                                                                |w, cx| {
                                                                    if let Some(ref mut pm) =
                                                                        w.proxy_modal
                                                                    {
                                                                        pm.scheme =
                                                                            UpstreamScheme::Http;
                                                                    }
                                                                    cx.notify();
                                                                },
                                                            );
                                                        })
                                                        .child("HTTP"),
                                                ),
                                        )
                                        .child(div().flex_1().min_w_0().child(Input::new(&m.host)))
                                        .child(
                                            div()
                                                .text_size(px(12.))
                                                .text_color(palette.text_muted)
                                                .child(":"),
                                        )
                                        .child(div().w(px(92.)).child(Input::new(&m.port))),
                                ),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .gap(px(10.))
                                .child(div().flex_1().child(field_row(
                                    "用户名",
                                    Input::new(&m.username),
                                    palette,
                                )))
                                .child(div().flex_1().child(field_row(
                                    "密码",
                                    Input::new(&m.password),
                                    palette,
                                ))),
                        ),
                )
            })
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(10.))
                    .child(div().flex_1().min_w_0().child(field_row(
                        "节点名称",
                        Input::new(&m.name),
                        palette,
                    )))
                    .child(div().flex_1().min_w_0().child(field_row(
                        "地区 / 性质备注",
                        Input::new(&m.nature),
                        palette,
                    ))),
            )
            .child(if m.bridge_mode == BridgeMode::Managed {
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(10.))
                    .child(div().w(px(140.)).child(field_row(
                        "本地监听端口",
                        Input::new(&m.local_port),
                        palette,
                    )))
                    .child(div().flex_1().min_w_0().child(field_row(
                        "本机前置跳板 hop",
                        Input::new(&m.local_hop),
                        palette,
                    )))
                    .into_any_element()
            } else {
                field_row(
                    "本机已有代理端口 (如 7890 / 10808)",
                    Input::new(&m.external_port),
                    palette,
                )
                .into_any_element()
            })
            .when(m.bridge_mode == BridgeMode::Managed, |el| {
                el.child(
                    h_flex()
                        .id("proxy-v6-toggle")
                        .w_full()
                        .items_center()
                        .justify_between()
                        .cursor_pointer()
                        .on_click(move |_, _, cx| {
                            let _ = this_v6.update(cx, |w, cx| {
                                if let Some(ref mut pm) = w.proxy_modal {
                                    pm.prefer_ipv6_local_dns = !pm.prefer_ipv6_local_dns;
                                }
                                cx.notify();
                            });
                        })
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(palette.text_secondary)
                                .child("纯 IPv6 模式（本地解析 AAAA 后直连）"),
                        )
                        .child(toggle_switch(m.prefer_ipv6_local_dns, palette)),
                )
            });
    }

    let this_dismiss_proxy = this.clone();
    modal_backdrop(
        "proxy-modal-backdrop",
        v_flex()
            .id("proxy-modal-card")
            .w(px(560.))
            .max_h(px(640.))
            .overflow_y_scroll()
            .p(px(22.))
            .gap(px(14.))
            .rounded_2xl()
            .bg(palette.panel_bg)
            .border_1()
            .border_color(palette.border)
            .shadow(palette.card_shadow(true))
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .justify_between()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(15.5))
                            .font_weight(FontWeight::BOLD)
                            .text_color(palette.text_primary)
                            .child(title),
                    )
                    .child(
                        div()
                            .id("proxy-modal-close")
                            .flex_shrink_0()
                            .cursor_pointer()
                            .on_click(move |_, _, cx| {
                                let _ = this_close.update(cx, |w, cx| {
                                    w.proxy_modal = None;
                                    cx.notify();
                                });
                            })
                            .child(lucide_icon(CatalogIcon::X, 16., palette.text_muted)),
                    ),
            )
            .child(body)
            .when_some(m.error.clone(), |el, err| {
                el.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(px(12.))
                        .text_color(palette.status_err)
                        .child(err),
                )
            })
            .child(
                h_flex().justify_end().gap(px(8.)).child(
                    div()
                        .id("proxy-modal-save")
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
                            let _ = this_save.update(cx, |w, cx| w.submit_proxy_modal(cx));
                        })
                        .child(if m.batch_mode { "开始批量导入" } else { "保存并同步桥接" }),
                ),
            ),
        move |_, cx| {
            let _ = this_dismiss_proxy.update(cx, |w, cx| {
                w.proxy_modal = None;
                cx.notify();
            });
        },
    )
}

/// 账号顺位双层点选编排弹窗：
/// 上层：已编排顺位轨道（#1 -> #2 -> #3，支持左右微调、移出、清空与回退池开关）；
/// 下层：可用健康账号网格（点击未选账号即依次编号 1 -> 2 -> 3，再次点击取消并自动重排后续编号）。
pub fn render_relay_order_modal(
    ws: &Workspace,
    this: &Entity<Workspace>,
    palette: &Palette,
) -> AnyElement {
    use crate::ui::widgets::{account_model_caps, analyze_relay_ip_collisions};
    use crate::ui::workspace::AccountModelFilter;

    let Some(ref m) = ws.relay_order_modal else {
        return div().into_any_element();
    };

    let this_close = this.clone();
    let this_cancel = this.clone();
    let this_dismiss = this.clone();
    let this_save = this.clone();
    let this_clear = this.clone();
    let this_fallback = this.clone();
    let this_smart = this.clone();
    let this_deconflict = this.clone();
    let this_close_menu = this.clone();

    let draft_len = m.draft_order.len();
    let fallback_pool = m.fallback_pool;
    let active_email = ws.active_keyring_email.as_deref();
    let ip_report = analyze_relay_ip_collisions(&m.draft_order, &ws.accounts, &ws.proxies);
    let ip_collisions = ip_report.total_collisions();

    // 1. 上层：已编排顺位横向轨道（标注相邻同 IP 与首尾回环同 IP）
    let mut track = h_flex()
        .w_full()
        .py(px(2.))
        .flex_wrap()
        .items_center()
        .gap(px(6.));
    if m.draft_order.is_empty() {
        track = track.child(
            div()
                .w_full()
                .px(px(12.))
                .py(px(12.))
                .rounded_xl()
                .bg(palette.muted_surface_bg)
                .border_1()
                .border_dashed()
                .border_color(palette.border)
                .text_size(px(11.5))
                .text_color(palette.text_muted)
                .child("尚未选择编排顺位：可直接点上方「智能编排」一键筛选高配号并错开同 IP，或依次点选下方账号。"),
        );
    } else {
        for (pos, acc_id) in m.draft_order.iter().enumerate() {
            let Some(acc) = ws.accounts.iter().find(|a| &a.id == acc_id) else {
                continue;
            };
            let is_same_ip_edge = ip_report.colliding_indices.contains(&pos);
            if pos > 0 {
                if is_same_ip_edge {
                    track = track.child(
                        h_flex()
                            .items_center()
                            .gap(px(2.))
                            .px(px(5.))
                            .py(px(1.5))
                            .rounded_full()
                            .bg(palette.warn_tint)
                            .border_1()
                            .border_color(palette.status_warn.opacity(0.45))
                            .text_size(px(9.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.status_warn)
                            .child("同IP"),
                    );
                } else {
                    track = track.child(lucide_icon(
                        CatalogIcon::ArrowRight,
                        12.,
                        palette.text_faint,
                    ));
                }
            }
            let short = ws.display_short_label(&acc.cli_alias, &acc.email);
            let aid_left = acc.id.clone();
            let aid_right = acc.id.clone();
            let aid_rm = acc.id.clone();
            let this_l = this.clone();
            let this_r = this.clone();
            let this_rm = this.clone();

            let chip_warn = is_same_ip_edge
                || (pos + 1 < draft_len && ip_report.colliding_indices.contains(&(pos + 1)))
                || (ip_report.wrap_collision && (pos == 0 || pos + 1 == draft_len));

            track = track.child(
                h_flex()
                    .id(("relay-track-chip", pos))
                    .items_center()
                    .gap(px(5.))
                    .pl(px(5.))
                    .pr(px(6.))
                    .py(px(3.5))
                    .rounded_full()
                    .bg(if chip_warn {
                        palette.warn_tint
                    } else {
                        palette.card_solid_bg
                    })
                    .border_1()
                    .border_color(if chip_warn {
                        palette.status_warn.opacity(0.45)
                    } else {
                        palette.border_strong
                    })
                    .child(
                        h_flex()
                            .w(px(18.))
                            .h(px(18.))
                            .rounded_full()
                            .bg(if chip_warn {
                                palette.status_warn
                            } else {
                                palette.primary_bg
                            })
                            .items_center()
                            .justify_center()
                            .text_size(px(10.5))
                            .font_weight(FontWeight::BOLD)
                            .text_color(palette.primary_fg)
                            .child(format!("{}", pos + 1)),
                    )
                    .child(
                        div()
                            .max_w(px(120.))
                            .truncate()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text_primary)
                            .child(short),
                    )
                    .when(pos > 0, |chip| {
                        chip.child(
                            div()
                                .id(("relay-chip-left", pos))
                                .px(px(3.))
                                .rounded_sm()
                                .cursor_pointer()
                                .hover(|s| s.bg(palette.subtle_bg))
                                .text_size(px(10.5))
                                .text_color(palette.text_muted)
                                .on_click(move |_, _, cx| {
                                    let id = aid_left.clone();
                                    let _ = this_l.update(cx, |w, cx| {
                                        w.move_relay_order_account(id, -1, cx);
                                    });
                                })
                                .child("‹"),
                        )
                    })
                    .when(pos + 1 < draft_len, |chip| {
                        chip.child(
                            div()
                                .id(("relay-chip-right", pos))
                                .px(px(3.))
                                .rounded_sm()
                                .cursor_pointer()
                                .hover(|s| s.bg(palette.subtle_bg))
                                .text_size(px(10.5))
                                .text_color(palette.text_muted)
                                .on_click(move |_, _, cx| {
                                    let id = aid_right.clone();
                                    let _ = this_r.update(cx, |w, cx| {
                                        w.move_relay_order_account(id, 1, cx);
                                    });
                                })
                                .child("›"),
                        )
                    })
                    .child(
                        div()
                            .id(("relay-chip-rm", pos))
                            .px(px(3.))
                            .rounded_sm()
                            .cursor_pointer()
                            .hover(|s| s.bg(palette.subtle_bg))
                            .text_size(px(11.))
                            .text_color(palette.text_muted)
                            .on_click(move |_, _, cx| {
                                let id = aid_rm.clone();
                                let _ = this_rm.update(cx, |w, cx| {
                                    w.toggle_relay_order_account(id, cx);
                                });
                            })
                            .child("×"),
                    ),
            );
        }
        if ip_report.wrap_collision {
            track = track.child(
                h_flex()
                    .items_center()
                    .px(px(6.))
                    .py(px(2.))
                    .rounded_full()
                    .bg(palette.warn_tint)
                    .border_1()
                    .border_color(palette.status_warn.opacity(0.45))
                    .text_size(px(10.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette.status_warn)
                    .child("首尾同IP"),
            );
        }
    }

    // 2. 下层：模型筛选下拉 + 等级切换 + 搜索过滤可选账号池
    let cur_model = m.model_filter;
    let cur_tier = m.tier_filter.as_str();
    let q = m.search_query.as_str();
    let matches_relay_filters = |acc: &crate::core::models::AccountRecord,
                                 model_f: AccountModelFilter,
                                 tier_f: &str|
     -> bool {
        let in_draft = m.draft_order.iter().any(|id| id == &acc.id);
        let eligible = ws.is_account_healthy(acc);
        if !in_draft && !eligible {
            return false;
        }
        if tier_f != "all" && !acc.tier_label().eq_ignore_ascii_case(tier_f) {
            return false;
        }
        if model_f != AccountModelFilter::All {
            let caps = account_model_caps(acc);
            if !model_f.matches(caps) {
                return false;
            }
        }
        if !q.is_empty() {
            let proxy = ws.proxy_for(acc.bound_proxy_id.as_deref());
            let p_name = proxy
                .map(|p| p.name.to_ascii_lowercase())
                .unwrap_or_default();
            let p_ip = proxy
                .and_then(|p| p.last_egress_ip.as_deref())
                .unwrap_or("")
                .to_ascii_lowercase();
            let hit = acc.email.to_ascii_lowercase().contains(q)
                || acc.cli_alias.to_ascii_lowercase().contains(q)
                || acc.notes.to_ascii_lowercase().contains(q)
                || p_name.contains(q)
                || p_ip.contains(q);
            if !hit {
                return false;
            }
        }
        true
    };

    // 模型下拉触发器
    let is_model_open = m.model_menu_open;
    let model_filtered = cur_model != AccountModelFilter::All;
    let this_model_toggle = this.clone();
    let relay_model_item = |id: &'static str, mf: AccountModelFilter, label: &'static str| {
        let selected = cur_model == mf;
        let cnt = ws
            .accounts
            .iter()
            .filter(|a| matches_relay_filters(a, mf, cur_tier))
            .count();
        let this_pick = this.clone();
        h_flex()
            .id(id)
            .w_full()
            .h(px(29.))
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
                    if let Some(ref mut modal) = w.relay_order_modal {
                        modal.model_filter = mf;
                        modal.model_menu_open = false;
                        cx.notify();
                    }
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
                            .text_size(px(11.5))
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
                    .text_size(px(10.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if cnt == 0 {
                        palette.text_faint
                    } else {
                        palette.text_muted
                    })
                    .child(cnt.to_string()),
            )
    };

    let model_dropdown = div()
        .relative()
        .flex_shrink_0()
        .child(
            h_flex()
                .id("relay-model-filter-trigger")
                .h(px(30.))
                .px(px(9.))
                .gap(px(5.))
                .items_center()
                .rounded_lg()
                .border_1()
                .border_color(if model_filtered || is_model_open {
                    palette.border_strong
                } else {
                    palette.border
                })
                .bg(if model_filtered || is_model_open {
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
                    let _ = this_model_toggle.update(cx, |w, cx| {
                        if let Some(ref mut modal) = w.relay_order_modal {
                            modal.model_menu_open = !modal.model_menu_open;
                            cx.notify();
                        }
                    });
                })
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(palette.text_muted)
                        .child("模型"),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(if model_filtered {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(palette.text_primary)
                        .child(cur_model.short_label()),
                )
                .child(lucide_icon(
                    if is_model_open {
                        CatalogIcon::ChevronUp
                    } else {
                        CatalogIcon::ChevronDown
                    },
                    11.5,
                    palette.text_muted,
                )),
        )
        .when(is_model_open, |el| {
            let panel = v_flex()
                .w(px(236.))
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
                .child(relay_model_item(
                    "relay-m-adv",
                    AccountModelFilter::Advanced,
                    "含高级模型（G4 旗舰 / Claude）",
                ))
                .child(relay_model_item(
                    "relay-m-g4",
                    AccountModelFilter::G4Flagship,
                    "G4 旗舰（Carbon / Neon / Argon）",
                ))
                .child(div().w_full().h(px(1.)).my(px(2.)).bg(palette.border))
                .child(relay_model_item(
                    "relay-m-carbon",
                    AccountModelFilter::G4Carbon,
                    "G4 Carbon",
                ))
                .child(relay_model_item(
                    "relay-m-neon",
                    AccountModelFilter::G4Neon,
                    "G4 Neon",
                ))
                .child(relay_model_item(
                    "relay-m-argon",
                    AccountModelFilter::G4Argon,
                    "G4 Argon",
                ))
                .child(relay_model_item(
                    "relay-m-claude",
                    AccountModelFilter::Claude,
                    "Claude（Opus / Sonnet）",
                ))
                .child(div().w_full().h(px(1.)).my(px(2.)).bg(palette.border))
                .child(relay_model_item(
                    "relay-m-all",
                    AccountModelFilter::All,
                    "全部可用（含仅基础模型）",
                ));
            el.child(
                div()
                    .absolute()
                    .top_full()
                    .left_0()
                    .mt(px(5.))
                    .child(deferred(panel).with_priority(20)),
            )
        });

    let tier_opts = [("all", "全部"), ("ULTRA", "ULTRA"), ("PRO", "PRO")];
    let mut tier_pills = h_flex()
        .flex_shrink_0()
        .p(px(2.5))
        .rounded_lg()
        .bg(palette.subtle_bg)
        .border_1()
        .border_color(palette.border)
        .gap(px(2.));
    for (idx, (val, label)) in tier_opts.iter().enumerate() {
        let active = m.tier_filter.eq_ignore_ascii_case(val);
        let this_t = this.clone();
        let next_t = (*val).to_string();
        tier_pills = tier_pills.child(
            div()
                .id(("relay-tier-pill", idx))
                .px(px(8.))
                .py(px(3.5))
                .rounded_md()
                .bg(if active {
                    palette.card_solid_bg
                } else {
                    Hsla::transparent_black()
                })
                .when(active, |el| el.shadow(palette.button_shadow()))
                .cursor_pointer()
                .text_size(px(11.))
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
                    let t = next_t.clone();
                    let _ = this_t.update(cx, |w, cx| {
                        if let Some(ref mut modal) = w.relay_order_modal {
                            modal.tier_filter = t;
                            modal.model_menu_open = false;
                            cx.notify();
                        }
                    });
                })
                .child(*label),
        );
    }

    let mut pool: Vec<&crate::core::models::AccountRecord> = ws
        .accounts
        .iter()
        .filter(|acc| matches_relay_filters(acc, cur_model, cur_tier))
        .collect();

    // 排序：已编排号按顺位靠前 -> 当前生效号 -> 满血(G4+Claude) > 单高配 > 基础 -> ULTRA > PRO > FREE -> 邮箱
    pool.sort_by(|a, b| {
        let key = |acc: &crate::core::models::AccountRecord| {
            let ord = m
                .draft_order
                .iter()
                .position(|id| id == &acc.id)
                .unwrap_or(usize::MAX);
            let is_cur = active_email.is_some_and(|e| e.eq_ignore_ascii_case(&acc.email));
            let caps = account_model_caps(acc);
            let model_r: u8 = if caps.is_full_flagship() {
                0
            } else if caps.has_advanced() {
                1
            } else {
                2
            };
            let tier_r: u8 = match acc.tier_label() {
                "ULTRA" => 0,
                "PRO" => 1,
                "FREE" => 2,
                _ => 3,
            };
            (ord, !is_cur, model_r, tier_r, acc.email.to_ascii_lowercase())
        };
        key(a).cmp(&key(b))
    });

    let pool_count = pool.len();
    let mut grid_rows = v_flex().w_full().gap(px(8.));
    if pool.is_empty() {
        grid_rows = grid_rows.child(
            div()
                .w_full()
                .py(px(28.))
                .text_center()
                .text_size(px(12.))
                .text_color(palette.text_muted)
                .child("当前筛选下没有匹配的可用健康账号（可切换模型筛选或先刷新配额）"),
        );
    } else {
        for chunk in pool.chunks(2) {
            let mut row = h_flex().w_full().gap(px(8.)).items_stretch();
            for acc in chunk {
                let selected_pos = m
                    .draft_order
                    .iter()
                    .position(|id| id == &acc.id)
                    .map(|i| i + 1);
                let is_selected = selected_pos.is_some();
                let is_cur = active_email.is_some_and(|e| e.eq_ignore_ascii_case(&acc.email));
                let proxy = ws.proxy_for(acc.bound_proxy_id.as_deref());
                let proxy_label = match proxy {
                    Some(p) => match p
                        .last_egress_ip
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        Some(ip) => format!("{} · {ip}", p.name),
                        None => p.name.clone(),
                    },
                    None => "未绑出口".into(),
                };
                let caps = account_model_caps(acc);
                let (cap_label, cap_is_adv) = if caps.is_full_flagship() {
                    ("G4+Claude", true)
                } else if caps.has_g4_flagship() {
                    ("G4 旗舰", true)
                } else if caps.claude {
                    ("Claude", true)
                } else {
                    ("无高配", false)
                };
                let (w_pct, h5_pct) = crate::ui::widgets::extract_w_5h_summary(acc);
                let quota_label = match (h5_pct, w_pct) {
                    (Some(h), Some(w)) => format!("5H {h:.0}% · 周 {w:.0}%"),
                    (Some(h), None) => format!("5H {h:.0}%"),
                    (None, Some(w)) => format!("周 {w:.0}%"),
                    _ => "待刷新".into(),
                };

                let aid_click = acc.id.clone();
                let this_pick = this.clone();
                let alias_clean = acc.cli_alias.trim().to_string();

                row = row.child(
                    h_flex()
                        .id(SharedString::from(format!("relay-pick-{}", acc.id)))
                        .flex_1()
                        .min_w_0()
                        .px(px(11.))
                        .py(px(9.))
                        .gap(px(10.))
                        .rounded_xl()
                        .bg(if is_selected {
                            palette.subtle_bg
                        } else {
                            palette.card_solid_bg
                        })
                        .border_1()
                        .border_color(if is_selected {
                            palette.border_strong
                        } else {
                            palette.border
                        })
                        .items_center()
                        .cursor_pointer()
                        .hover(|s| {
                            s.border_color(palette.border_strong).bg(palette.subtle_bg)
                        })
                        .on_click(move |_, _, cx| {
                            let id = aid_click.clone();
                            let _ = this_pick.update(cx, |w, cx| {
                                w.toggle_relay_order_account(id, cx);
                            });
                        })
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .w(px(26.))
                                .h(px(26.))
                                .rounded_full()
                                .bg(if is_selected {
                                    palette.primary_bg
                                } else {
                                    palette.subtle_bg
                                })
                                .border_1()
                                .border_color(if is_selected {
                                    palette.primary_bg
                                } else {
                                    palette.border_strong
                                })
                                .items_center()
                                .justify_center()
                                .text_size(px(12.))
                                .font_weight(FontWeight::BOLD)
                                .text_color(if is_selected {
                                    palette.primary_fg
                                } else {
                                    palette.text_faint
                                })
                                .child(match selected_pos {
                                    Some(n) => n.to_string(),
                                    None => "+".to_string(),
                                }),
                        )
                        .child(
                            v_flex()
                                .min_w_0()
                                .flex_1()
                                .gap(px(3.))
                                .child(
                                    h_flex()
                                        .w_full()
                                        .items_center()
                                        .gap(px(4.))
                                        .min_w_0()
                                        .child(
                                            div()
                                                .min_w_0()
                                                .flex_1()
                                                .truncate()
                                                .text_size(px(12.))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(palette.text_primary)
                                                .child(ws.display_email(&acc.email)),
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
                                                    .child(alias_clean.clone()),
                                            )
                                        })
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .px(px(5.))
                                                .py(px(1.))
                                                .rounded_sm()
                                                .bg(if cap_is_adv {
                                                    palette.ok_tint
                                                } else {
                                                    palette.subtle_bg
                                                })
                                                .text_size(px(9.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(if cap_is_adv {
                                                    palette.status_ok
                                                } else {
                                                    palette.text_faint
                                                })
                                                .child(cap_label),
                                        )
                                        .child(tier_badge(acc.tier_label(), palette))
                                        .when(is_cur, |el| {
                                            el.child(
                                                div()
                                                    .flex_shrink_0()
                                                    .px(px(5.))
                                                    .py(px(1.))
                                                    .rounded_sm()
                                                    .bg(palette.ok_tint)
                                                    .text_size(px(10.))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(palette.status_ok)
                                                    .child("当前"),
                                            )
                                        }),
                                )
                                .child(
                                    h_flex()
                                        .w_full()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(6.))
                                        .child(
                                            div()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(px(11.))
                                                .text_color(palette.text_muted)
                                                .child(proxy_label),
                                        )
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .text_size(px(11.))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(palette.text_secondary)
                                                .child(quota_label),
                                        ),
                                ),
                        ),
                );
            }
            if chunk.len() == 1 {
                row = row.child(div().flex_1());
            }
            grid_rows = grid_rows.child(row);
        }
    }

    modal_backdrop(
        "relay-order-modal-backdrop",
        v_flex()
            .w(px(820.))
            .max_w_full()
            .max_h(px(660.))
            .rounded_2xl()
            .bg(palette.panel_bg)
            .border_1()
            .border_color(palette.border)
            .shadow(palette.card_shadow(true))
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                let _ = this_close_menu.update(cx, |w, cx| {
                    if let Some(ref mut modal) = w.relay_order_modal {
                        if modal.model_menu_open {
                            modal.model_menu_open = false;
                            cx.notify();
                        }
                    }
                });
            })
            // 顶部标题栏
            .child(
                h_flex()
                    .flex_shrink_0()
                    .w_full()
                    .px(px(20.))
                    .py(px(14.))
                    .border_b_1()
                    .border_color(palette.divider)
                    .items_center()
                    .justify_between()
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(10.))
                            .child(
                                h_flex()
                                    .w(px(30.))
                                    .h(px(30.))
                                    .rounded_xl()
                                    .bg(palette.subtle_bg)
                                    .border_1()
                                    .border_color(palette.border)
                                    .items_center()
                                    .justify_center()
                                    .child(lucide_icon(
                                        CatalogIcon::ListOrdered,
                                        16.,
                                        palette.text_primary,
                                    )),
                            )
                            .child(
                                v_flex()
                                    .gap(px(1.))
                                    .child(
                                        div()
                                            .text_size(px(14.5))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(palette.text_primary)
                                            .child("常用账号顺位编排"),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.))
                                            .text_color(palette.text_muted)
                                            .child("默认仅展示含高级模型账号；支持一键智能编排自动错开同出口 IP"),
                                    ),
                            ),
                    )
                    .child(
                        h_flex()
                            .id("relay-modal-close")
                            .w(px(28.))
                            .h(px(28.))
                            .rounded_lg()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(|s| s.bg(palette.subtle_bg))
                            .on_click(move |_, _, cx| {
                                let _ = this_close.update(cx, |w, cx| {
                                    w.close_relay_order_modal(cx);
                                });
                            })
                            .child(lucide_icon(CatalogIcon::X, 15., palette.text_muted)),
                    ),
            )
            // 上层：已编排顺位轨道区（限高可滚 + 顶部留白防裁切）
            .child(
                v_flex()
                    .flex_shrink_0()
                    .w_full()
                    .px(px(20.))
                    .py(px(12.))
                    .gap(px(8.))
                    .bg(palette.muted_surface_bg)
                    .border_b_1()
                    .border_color(palette.divider)
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap(px(10.))
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(7.))
                                    .flex_wrap()
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(palette.text_primary)
                                            .child(format!("已编排顺位（{draft_len}）")),
                                    )
                                    .when(draft_len >= 2, |el| {
                                        if ip_collisions == 0 {
                                            el.child(
                                                h_flex()
                                                    .items_center()
                                                    .gap(px(3.))
                                                    .px(px(7.))
                                                    .py(px(2.))
                                                    .rounded_full()
                                                    .bg(palette.ok_tint)
                                                    .text_size(px(10.5))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(palette.status_ok)
                                                    .child(lucide_icon(
                                                        CatalogIcon::Check,
                                                        10.5,
                                                        palette.status_ok,
                                                    ))
                                                    .child("无相邻同 IP"),
                                            )
                                        } else {
                                            el.child(
                                                h_flex()
                                                    .items_center()
                                                    .gap(px(4.))
                                                    .px(px(7.))
                                                    .py(px(2.))
                                                    .rounded_full()
                                                    .bg(palette.warn_tint)
                                                    .text_size(px(10.5))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(palette.status_warn)
                                                    .child(format!("{ip_collisions} 处相邻同 IP")),
                                            )
                                            .child(
                                                div()
                                                    .id("relay-modal-deconflict-ip")
                                                    .px(px(7.))
                                                    .py(px(2.5))
                                                    .rounded_md()
                                                    .bg(palette.card_solid_bg)
                                                    .border_1()
                                                    .border_color(palette.status_warn.opacity(0.45))
                                                    .cursor_pointer()
                                                    .hover(|s| s.bg(palette.warn_tint))
                                                    .text_size(px(10.5))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(palette.status_warn)
                                                    .on_click(move |_, _, cx| {
                                                        let _ = this_deconflict.update(cx, |w, cx| {
                                                            w.deconflict_relay_draft_ips(cx);
                                                        });
                                                    })
                                                    .child("防同IP重排"),
                                            )
                                        }
                                    })
                                    .child(
                                        h_flex()
                                            .id("relay-modal-smart-arrange")
                                            .items_center()
                                            .gap(px(4.))
                                            .px(px(9.))
                                            .py(px(3.))
                                            .rounded_md()
                                            .bg(palette.primary_bg)
                                            .cursor_pointer()
                                            .hover(|s| s.opacity(0.9))
                                            .text_size(px(11.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(palette.primary_fg)
                                            .on_click(move |_, _, cx| {
                                                let _ = this_smart.update(cx, |w, cx| {
                                                    w.smart_arrange_relay_draft(cx);
                                                });
                                            })
                                            .child(lucide_icon(
                                                CatalogIcon::Sparkles,
                                                11.,
                                                palette.primary_fg,
                                            ))
                                            .child("智能编排"),
                                    )
                                    .when(draft_len > 0, |el| {
                                        el.child(
                                            div()
                                                .id("relay-modal-clear")
                                                .px(px(7.))
                                                .py(px(2.5))
                                                .rounded_md()
                                                .bg(palette.card_solid_bg)
                                                .border_1()
                                                .border_color(palette.border)
                                                .cursor_pointer()
                                                .hover(|s| s.border_color(palette.status_err))
                                                .text_size(px(10.5))
                                                .text_color(palette.text_muted)
                                                .on_click(move |_, _, cx| {
                                                    let _ = this_clear.update(cx, |w, cx| {
                                                        if let Some(ref mut modal) =
                                                            w.relay_order_modal
                                                        {
                                                            modal.draft_order.clear();
                                                            cx.notify();
                                                        }
                                                    });
                                                })
                                                .child("清空"),
                                        )
                                    }),
                            )
                            .child(
                                h_flex()
                                    .id("relay-modal-fallback-toggle")
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap(px(7.))
                                    .cursor_pointer()
                                    .on_click(move |_, _, cx| {
                                        let _ = this_fallback.update(cx, |w, cx| {
                                            if let Some(ref mut modal) = w.relay_order_modal {
                                                modal.fallback_pool = !modal.fallback_pool;
                                                cx.notify();
                                            }
                                        });
                                    })
                                    .child(
                                        div()
                                            .text_size(px(11.))
                                            .text_color(palette.text_secondary)
                                            .child("队列用完回退池内健康号"),
                                    )
                                    .child(toggle_switch(fallback_pool, palette)),
                            ),
                    )
                    .child(
                        div()
                            .id("relay-modal-track-scroll")
                            .w_full()
                            .max_h(px(124.))
                            .overflow_y_scroll()
                            .pr(px(4.))
                            .child(div().w_full().py(px(2.)).child(track)),
                    ),
            )
            // 下层：点击即编号账号池
            .child(
                v_flex()
                    .w_full()
                    .flex_1()
                    .min_h_0()
                    .px(px(20.))
                    .py(px(12.))
                    .gap(px(10.))
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .w_full()
                            .items_center()
                            .gap(px(8.))
                            .child(div().flex_1().min_w_0().child(Input::new(&m.search_input)))
                            .child(model_dropdown)
                            .child(tier_pills)
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(11.))
                                    .text_color(palette.text_muted)
                                    .child(format!("共 {pool_count} 个")),
                            ),
                    )
                    .child(
                        div()
                            .id("relay-modal-grid-scroll")
                            .w_full()
                            .flex_1()
                            .min_h(px(180.))
                            .overflow_y_scroll()
                            .pr(px(4.))
                            .child(grid_rows),
                    ),
            )
            // 底部保存栏
            .child(
                h_flex()
                    .flex_shrink_0()
                    .w_full()
                    .px(px(20.))
                    .py(px(12.))
                    .border_t_1()
                    .border_color(palette.divider)
                    .bg(palette.muted_surface_bg)
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(palette.text_muted)
                            .child("保存后同步生效于总览接力链、Antigravity 自动换号与终端 agyr next"),
                    )
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .child(
                                div()
                                    .id("relay-modal-cancel")
                                    .px(px(14.))
                                    .py(px(7.))
                                    .rounded_xl()
                                    .bg(palette.card_solid_bg)
                                    .border_1()
                                    .border_color(palette.border)
                                    .cursor_pointer()
                                    .hover(|s| s.bg(palette.subtle_bg))
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_secondary)
                                    .on_click(move |_, _, cx| {
                                        let _ = this_cancel.update(cx, |w, cx| {
                                            w.close_relay_order_modal(cx);
                                        });
                                    })
                                    .child("取消"),
                            )
                            .child(
                                div()
                                    .id("relay-modal-save")
                                    .px(px(16.))
                                    .py(px(7.))
                                    .rounded_xl()
                                    .bg(palette.primary_bg)
                                    .shadow(palette.button_shadow())
                                    .cursor_pointer()
                                    .hover(|s| s.opacity(0.9))
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.primary_fg)
                                    .on_click(move |_, _, cx| {
                                        let _ = this_save.update(cx, |w, cx| {
                                            w.save_relay_order_modal(cx);
                                        });
                                    })
                                    .child("保存编排"),
                            ),
                    ),
            ),
        move |_, cx| {
            let _ = this_dismiss.update(cx, |w, cx| w.close_relay_order_modal(cx));
        },
    )
}

/// 首次启动初始化与本机体检向导（660px 居中毛玻璃卡片）：
/// 1. 自动体检 Antigravity 客户端、`agy` CLI、本机代理跳板端口与 Keyring 登录态；
/// 2. 一键勾选落地「桌面免 TUN 快捷方式 + 开机静默自启 + agyr 终端命令 + agy CLI 底部遥测状态栏」。
pub fn render_onboarding_modal(
    ws: &Workspace,
    this: &Entity<Workspace>,
    palette: &Palette,
) -> AnyElement {
    let Some(ref m) = ws.onboarding_modal else {
        return div().into_any_element();
    };

    let this_dismiss = this.clone();
    let this_skip = this.clone();
    let this_submit = this.clone();
    let this_redetect = this.clone();
    let this_pick_ag = this.clone();
    let this_download_ag = this.clone();
    let this_install_cli = this.clone();
    let this_pick_cli = this.clone();
    let this_install_camoufox = this.clone();
    let this_pick_camoufox = this.clone();
    let this_probe_hop = this.clone();

    let ag_found = ws.detected_antigravity.path.is_some();
    let ag_desc = match &ws.detected_antigravity.path {
        Some(p) => format!(
            "v{} · {}",
            ws.detected_antigravity
                .version
                .as_deref()
                .unwrap_or("未知"),
            p.display()
        ),
        None => if cfg!(target_os = "macos") {
            "未自动探测到 Antigravity.app，可点击右侧官网下载或手动指定路径".to_string()
        } else {
            "未自动探测到 Antigravity.exe，可点击右侧官网下载或手动指定路径".to_string()
        },
    };

    let cli_found = ws.detected_agy_cli.is_some();
    let cli_desc = ws.detected_agy_cli.clone().unwrap_or_else(|| {
        if cfg!(target_os = "macos") {
            "未检测到 agy CLI（可选；点右侧「一键安装」自动走下方代理安装）".into()
        } else {
            "未检测到 agy.exe（可选；点右侧「一键安装」自动走下方代理安装）".into()
        }
    });

    let cfx_found = ws.camoufox.available;
    let cfx_installing = ws.camoufox_install.is_some();
    let cfx_title = if cfx_found {
        format!(
            "Camoufox 隔离指纹浏览器已就绪{}",
            ws.camoufox
                .version
                .as_deref()
                .map(|v| format!(" · {v}"))
                .unwrap_or_default()
        )
    } else {
        "未安装 Camoufox 隔离指纹浏览器（推荐安装）".to_string()
    };
    let cfx_desc = ws
        .camoufox
        .executable
        .clone()
        .unwrap_or_else(|| {
            "用于每号独立代理 OAuth 登录、风控验证与申诉防关联；点右侧「一键安装」自动走下方代理下载"
                .into()
        });

    let unimported_keyring = ws.active_keyring_email.clone().filter(|em| {
        !ws.accounts
            .iter()
            .any(|a| a.email.eq_ignore_ascii_case(em))
    });

    // 前置代理跳板点选胶囊：直连 + 扫描到的本机在线代理（含 Windows 系统代理）+ 常用软件默认端口快捷预设
    let current_norm_hop = crate::bridge::normalize_local_hop_input(&m.default_local_hop);
    // (addr, label, is_online)
    let mut hop_choices: Vec<(String, String, bool)> =
        vec![(String::new(), "直连（无跳板）".into(), false)];
    for cand in &ws.detected_local_hops {
        if !hop_choices
            .iter()
            .any(|(addr, _, _)| addr.eq_ignore_ascii_case(&cand.addr))
        {
            hop_choices.push((
                cand.addr.clone(),
                format!("{} · {} ({}ms)", cand.addr, cand.label, cand.latency_ms),
                true,
            ));
        }
    }
    #[cfg(target_os = "macos")]
    const PRESET_HOPS: &[(&str, &str)] = &[
        ("127.0.0.1:7890", "ClashX / FlClash (:7890)"),
        ("127.0.0.1:7897", "Clash Verge / Mihomo (:7897)"),
        ("127.0.0.1:6152", "Surge (:6152)"),
        ("127.0.0.1:1087", "V2RayU (:1087)"),
    ];
    #[cfg(not(target_os = "macos"))]
    const PRESET_HOPS: &[(&str, &str)] = &[
        ("127.0.0.1:7890", "Clash / FlClash (:7890)"),
        ("127.0.0.1:7897", "Clash Verge (:7897)"),
        ("127.0.0.1:10808", "v2rayN (:10808)"),
        ("127.0.0.1:2080", "NekoBox (:2080)"),
    ];
    for &(addr, label) in PRESET_HOPS {
        if !hop_choices
            .iter()
            .any(|(a, _, _)| a.eq_ignore_ascii_case(addr))
        {
            hop_choices.push((addr.to_string(), label.to_string(), false));
        }
    }

    let mut hop_pills = h_flex().w_full().flex_wrap().gap(px(6.));
    for (idx, (addr, label, is_online)) in hop_choices.into_iter().enumerate() {
        let active = current_norm_hop.eq_ignore_ascii_case(&addr);
        let this_hop = this.clone();
        let next_addr = addr.clone();
        hop_pills = hop_pills.child(
            h_flex()
                .id(("onboarding-hop-pill", idx))
                .items_center()
                .gap(px(5.))
                .px(px(9.))
                .py(px(4.5))
                .rounded_lg()
                .bg(if active {
                    palette.indigo_tint
                } else {
                    palette.card_solid_bg
                })
                .border_1()
                .border_color(if active {
                    palette.accent_indigo
                } else if is_online {
                    palette.status_ok.opacity(0.45)
                } else {
                    palette.border
                })
                .cursor_pointer()
                .hover(|s| s.opacity(0.9))
                .text_size(px(11.))
                .font_weight(if active || is_online {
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
                    let v = next_addr.clone();
                    let _ = this_hop.update(cx, |w, cx| {
                        if let Some(ref mut om) = w.onboarding_modal {
                            om.default_local_hop = v.clone();
                            om.hop_input_synced = true;
                        }
                        w.onboarding_hop_input
                            .update(cx, |state, cx| state.set_value(v, window, cx));
                        cx.notify();
                    });
                })
                .when(is_online, |el| {
                    el.child(status_dot(palette.status_ok, true, 6.))
                })
                .child(label),
        );
    }

    let toggle_row = |id: &'static str,
                      title: String,
                      subtitle: String,
                      checked: bool,
                      on_toggle: Box<dyn Fn(&mut Workspace) + 'static>| {
        let this_t = this.clone();
        h_flex()
            .id(id)
            .w_full()
            .px(px(12.))
            .py(px(9.))
            .rounded_xl()
            .bg(palette.muted_surface_bg)
            .border_1()
            .border_color(if checked {
                palette.accent_indigo.opacity(0.35)
            } else {
                palette.border
            })
            .items_center()
            .justify_between()
            .gap(px(10.))
            .cursor_pointer()
            .hover(|s| s.bg(palette.subtle_bg))
            .on_click(move |_, _, cx| {
                let _ = this_t.update(cx, |w, cx| {
                    on_toggle(w);
                    cx.notify();
                });
            })
            .child(
                v_flex()
                    .min_w_0()
                    .flex_1()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.text_primary)
                            .child(title),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(palette.text_muted)
                            .child(subtitle),
                    ),
            )
            .child(toggle_switch(checked, palette))
    };

    let mut setup_rows = v_flex()
        .w_full()
        .gap(px(8.))
        .child(toggle_row(
            "onboarding-toggle-shortcut",
            if cfg!(target_os = "macos") {
                "创建桌面与应用程序「Antigravity 启动器.app」".into()
            } else {
                "创建桌面与开始菜单「Antigravity 启动器」快捷方式".into()
            },
            if cfg!(target_os = "macos") {
                "双击或经 Spotlight 直启走 127.0.0.1:18921 动态路由，官方升级 Antigravity 零维护".into()
            } else {
                "双击无黑框走 127.0.0.1:18921 动态路由，官方升级 Antigravity 零维护".into()
            },
            m.install_shortcut,
            Box::new(|w| {
                if let Some(ref mut om) = w.onboarding_modal {
                    om.install_shortcut = !om.install_shortcut;
                }
            }),
        ))
        .child(toggle_row(
            "onboarding-toggle-autostart",
            if cfg!(target_os = "macos") {
                "开启 macOS 登录静默自启 (LaunchAgent)".into()
            } else {
                "开启 Windows 开机静默自启".into()
            },
            "登录自动驻留菜单栏/托盘并守护 :18921 路由端口，随时直接打开 Antigravity".into(),
            m.enable_autostart,
            Box::new(|w| {
                if let Some(ref mut om) = w.onboarding_modal {
                    om.enable_autostart = !om.enable_autostart;
                }
            }),
        ))
        .child(toggle_row(
            "onboarding-toggle-shims",
            "安装 agyr 与 agy-route-cli 终端命令".into(),
            if cli_found {
                "写入用户 PATH，任意目录输入 agyr 自动走当前账号隔离代理".into()
            } else if cfg!(target_os = "macos") {
                "未检测到 agy CLI，仍可提前安装 agy-route-cli 管理命令（可选）".into()
            } else {
                "未检测到 agy.exe，仍可提前安装 agy-route-cli 管理命令（可选）".into()
            },
            m.install_cli_shims,
            Box::new(|w| {
                if let Some(ref mut om) = w.onboarding_modal {
                    om.install_cli_shims = !om.install_cli_shims;
                }
            }),
        ))
        .child(toggle_row(
            "onboarding-toggle-statusline",
            "启用 agy CLI 底部 2 行实时遥测状态栏（statusLine）".into(),
            "在 agy 输入框下方实时展示上下文进度条、tok/s 速度、5H/周额度与专属出口".into(),
            m.enable_cli_statusline,
            Box::new(|w| {
                if let Some(ref mut om) = w.onboarding_modal {
                    om.enable_cli_statusline = !om.enable_cli_statusline;
                }
            }),
        ));

    if ws.proxies.is_empty() {
        let hop_hint = if m.default_local_hop.trim().is_empty() {
            "请先在上方选中或填写本机代理端口（Clash / FlClash / v2rayN）".to_string()
        } else {
            format!(
                "直接复用 {} 作为默认出口，无需额外购买独立 IP 即可立即切号与刷额度",
                m.default_local_hop.trim()
            )
        };
        setup_rows = setup_rows.child(toggle_row(
            "onboarding-toggle-local-proxy",
            "自动创建本机代理节点（免买独立 IP，立即上手）".into(),
            hop_hint,
            m.create_local_proxy,
            Box::new(|w| {
                if let Some(ref mut om) = w.onboarding_modal {
                    om.create_local_proxy = !om.create_local_proxy;
                }
            }),
        ));
    }

    if let Some(ref em) = unimported_keyring {
        let disp_em = ws.display_email(em);
        setup_rows = setup_rows.child(toggle_row(
            "onboarding-toggle-capture",
            format!("顺带捕获本机当前已登录账号（{disp_em}）"),
            if cfg!(target_os = "macos") {
                "自动读取 macOS 钥匙串 (Keychain) 与当前指纹入库，稍后绑定专属出口即可安全使用".into()
            } else {
                "自动读取 Windows Keyring 与当前指纹入库，稍后绑定专属出口即可安全使用".into()
            },
            m.capture_keyring,
            Box::new(|w| {
                if let Some(ref mut om) = w.onboarding_modal {
                    om.capture_keyring = !om.capture_keyring;
                }
            }),
        ));
    }

    let card = v_flex()
        .w(px(680.))
        .max_w_full()
        .max_h(px(720.))
        .rounded_2xl()
        .bg(palette.card_solid_bg)
        .border_1()
        .border_color(palette.border_strong)
        .shadow(palette.card_shadow(true))
        .overflow_hidden()
        // 顶栏
        .child(
            h_flex()
                .flex_shrink_0()
                .w_full()
                .px(px(20.))
                .py(px(15.))
                .border_b_1()
                .border_color(palette.divider)
                .items_center()
                .justify_between()
                .gap(px(12.))
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(10.))
                        .child(
                            div()
                                .w(px(34.))
                                .h(px(34.))
                                .rounded_xl()
                                .bg(palette.indigo_tint)
                                .border_1()
                                .border_color(palette.accent_indigo.opacity(0.3))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(lucide_icon(CatalogIcon::Sparkles, 16., palette.accent_indigo)),
                        )
                        .child(
                            v_flex()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .text_size(px(15.))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(palette.text_primary)
                                        .child("欢迎使用 agy-route · 首次初始化"),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(palette.text_muted)
                                        .child("自动完成本机路径体检，一键配齐 Antigravity 启动器与终端增强"),
                                ),
                        ),
                )
                .child(
                    div()
                        .id("onboarding-redetect")
                        .flex_shrink_0()
                        .px(px(10.))
                        .py(px(5.5))
                        .rounded_lg()
                        .bg(palette.muted_surface_bg)
                        .border_1()
                        .border_color(palette.border)
                        .cursor_pointer()
                        .hover(|s| s.bg(palette.subtle_bg))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.text_secondary)
                        .on_click(move |_, _, cx| {
                            let _ = this_redetect.update(cx, |w, _| {
                                w.send_cmd(BackendCmd::DetectEnvironment);
                            });
                        })
                        .child("重新探测"),
                ),
        )
        // 主体（可滚）
        .child(
            v_flex()
                .id("onboarding-modal-scroll")
                .w_full()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .px(px(20.))
                .py(px(16.))
                .gap(px(16.))
                // 区块 1：环境自动体检
                .child(
                    v_flex()
                        .w_full()
                        .gap(px(8.))
                        .child(
                            div()
                                .text_size(px(12.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text_secondary)
                                .child("1. 本机环境自动体检"),
                        )
                        // Antigravity 客户端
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
                                        .min_w_0()
                                        .flex_1()
                                        .gap(px(2.))
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .gap(px(7.))
                                                .child(status_dot(
                                                    if ag_found {
                                                        palette.status_ok
                                                    } else {
                                                        palette.status_warn
                                                    },
                                                    ag_found,
                                                    7.,
                                                ))
                                                .child(
                                                    div()
                                                        .text_size(px(12.5))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(palette.text_primary)
                                                        .child(if ag_found {
                                                            "Antigravity 桌面客户端已就绪"
                                                        } else {
                                                            "未找到 Antigravity 桌面客户端"
                                                        }),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.))
                                                .text_color(palette.text_muted)
                                                .truncate()
                                                .child(ag_desc),
                                        ),
                                )
                                .when(!ag_found, |el| {
                                    el.child(
                                        h_flex()
                                            .flex_shrink_0()
                                            .items_center()
                                            .gap(px(6.))
                                            .child(
                                                div()
                                                    .id("onboarding-download-ag")
                                                    .px(px(10.))
                                                    .py(px(5.))
                                                    .rounded_lg()
                                                    .bg(palette.indigo_tint)
                                                    .border_1()
                                                    .border_color(palette.accent_indigo.opacity(0.4))
                                                    .cursor_pointer()
                                                    .hover(|s| s.opacity(0.88))
                                                    .text_size(px(11.5))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(palette.accent_indigo)
                                                    .on_click(move |_, _, cx| {
                                                        let _ = this_download_ag.update(cx, |w, cx| {
                                                            if let Err(e) = crate::core::process::open_url_in_browser(
                                                                "https://antigravity.google/download",
                                                            ) {
                                                                w.set_toast(
                                                                    crate::ui::workspace::ToastKind::Err,
                                                                    e.to_string(),
                                                                );
                                                                cx.notify();
                                                            }
                                                        });
                                                    })
                                                    .child("官网下载"),
                                            )
                                            .child(
                                                div()
                                                    .id("onboarding-pick-ag")
                                                    .px(px(10.))
                                                    .py(px(5.))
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
                                                        let _ = this_pick_ag.update(cx, |w, _| {
                                                            w.send_cmd(
                                                                BackendCmd::PickExecutablePath {
                                                                    target: "antigravity".into(),
                                                                },
                                                            );
                                                        });
                                                    })
                                                    .child("选择路径"),
                                            ),
                                    )
                                }),
                        )
                        // agy CLI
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
                                        .min_w_0()
                                        .flex_1()
                                        .gap(px(2.))
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .gap(px(7.))
                                                .child(status_dot(
                                                    if cli_found {
                                                        palette.status_ok
                                                    } else {
                                                        palette.status_idle
                                                    },
                                                    cli_found,
                                                    7.,
                                                ))
                                                .child(
                                                    div()
                                                        .text_size(px(12.5))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(palette.text_primary)
                                                        .child(if cli_found {
                                                            "agy 终端 CLI 已就绪"
                                                        } else {
                                                            "未安装 agy 终端 CLI（可选）"
                                                        }),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.))
                                                .text_color(palette.text_muted)
                                                .truncate()
                                                .child(cli_desc),
                                        ),
                                )
                                .when(!cli_found, |el| {
                                    let hop_for_install = current_norm_hop.clone();
                                    el.child(
                                        h_flex()
                                            .flex_shrink_0()
                                            .items_center()
                                            .gap(px(6.))
                                            .child(
                                                div()
                                                    .id("onboarding-install-cli")
                                                    .px(px(10.))
                                                    .py(px(5.))
                                                    .rounded_lg()
                                                    .bg(palette.indigo_tint)
                                                    .border_1()
                                                    .border_color(palette.accent_indigo.opacity(0.45))
                                                    .cursor_pointer()
                                                    .hover(|s| s.opacity(0.88))
                                                    .text_size(px(11.5))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(palette.accent_indigo)
                                                    .on_click(move |_, _, cx| {
                                                        let proxy_addr = if hop_for_install.is_empty()
                                                        {
                                                            None
                                                        } else {
                                                            Some(hop_for_install.clone())
                                                        };
                                                        let _ = this_install_cli.update(cx, |w, _| {
                                                            w.send_cmd(BackendCmd::InstallAgyCli {
                                                                proxy_addr,
                                                            });
                                                        });
                                                    })
                                                    .child("一键安装"),
                                            )
                                            .child(
                                                div()
                                                    .id("onboarding-pick-cli")
                                                    .px(px(10.))
                                                    .py(px(5.))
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
                                                        let _ = this_pick_cli.update(cx, |w, _| {
                                                            w.send_cmd(
                                                                BackendCmd::PickExecutablePath {
                                                                    target: "agy".into(),
                                                                },
                                                            );
                                                        });
                                                    })
                                                    .child("选择路径"),
                                            ),
                                    )
                                }),
                        )
                        // Camoufox 隔离指纹浏览器
                        .child(
                            v_flex()
                                .w_full()
                                .px(px(12.))
                                .py(px(9.))
                                .rounded_xl()
                                .bg(palette.muted_surface_bg)
                                .border_1()
                                .border_color(palette.border)
                                .gap(px(8.))
                                .child(
                                    h_flex()
                                        .w_full()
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
                                                            if cfx_found {
                                                                palette.status_ok
                                                            } else {
                                                                palette.status_warn
                                                            },
                                                            cfx_found,
                                                            7.,
                                                        ))
                                                        .child(
                                                            div()
                                                                .text_size(px(12.5))
                                                                .font_weight(FontWeight::SEMIBOLD)
                                                                .text_color(palette.text_primary)
                                                                .child(cfx_title),
                                                        ),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(11.))
                                                        .text_color(palette.text_muted)
                                                        .truncate()
                                                        .child(cfx_desc),
                                                ),
                                        )
                                        .when(!cfx_found, |el| {
                                            let hop_for_cfx = current_norm_hop.clone();
                                            el.child(
                                                h_flex()
                                                    .flex_shrink_0()
                                                    .items_center()
                                                    .gap(px(6.))
                                                    .child(
                                                        div()
                                                            .id("onboarding-install-camoufox")
                                                            .px(px(10.))
                                                            .py(px(5.))
                                                            .rounded_lg()
                                                            .bg(if cfx_installing {
                                                                palette.subtle_bg
                                                            } else {
                                                                palette.indigo_tint
                                                            })
                                                            .border_1()
                                                            .border_color(if cfx_installing {
                                                                palette.border
                                                            } else {
                                                                palette.accent_indigo.opacity(0.45)
                                                            })
                                                            .when(!cfx_installing, |d| {
                                                                d.cursor_pointer()
                                                                    .hover(|s| s.opacity(0.88))
                                                            })
                                                            .text_size(px(11.5))
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(if cfx_installing {
                                                                palette.text_muted
                                                            } else {
                                                                palette.accent_indigo
                                                            })
                                                            .on_click(move |_, _, cx| {
                                                                if cfx_installing {
                                                                    return;
                                                                }
                                                                let proxy_addr = if hop_for_cfx
                                                                    .is_empty()
                                                                {
                                                                    None
                                                                } else {
                                                                    Some(hop_for_cfx.clone())
                                                                };
                                                                let _ = this_install_camoufox
                                                                    .update(cx, |w, _| {
                                                                        w.send_cmd(
                                                                            BackendCmd::InstallCamoufox {
                                                                                proxy_addr,
                                                                            },
                                                                        );
                                                                    });
                                                            })
                                                            .child(if cfx_installing {
                                                                "安装中…"
                                                            } else {
                                                                "一键安装"
                                                            }),
                                                    )
                                                    .child(
                                                        div()
                                                            .id("onboarding-pick-camoufox")
                                                            .px(px(10.))
                                                            .py(px(5.))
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
                                                                let _ = this_pick_camoufox
                                                                    .update(cx, |w, _| {
                                                                        w.send_cmd(
                                                                            BackendCmd::PickExecutablePath {
                                                                                target: "camoufox"
                                                                                    .into(),
                                                                            },
                                                                        );
                                                                    });
                                                            })
                                                            .child("选择路径"),
                                                    ),
                                            )
                                        }),
                                )
                                .when_some(ws.camoufox_install.clone(), |el, prog| {
                                    let pct = prog
                                        .total_bytes
                                        .filter(|&t| t > 0)
                                        .map(|t| {
                                            ((prog.downloaded_bytes as f64 / t as f64) * 100.0)
                                                .clamp(0.0, 100.0)
                                        })
                                        .unwrap_or(0.0);
                                    let detail = if let Some(total) =
                                        prog.total_bytes.filter(|&t| t > 0)
                                    {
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
                                            .px(px(10.))
                                            .py(px(7.))
                                            .rounded_lg()
                                            .bg(palette.indigo_tint)
                                            .border_1()
                                            .border_color(palette.border)
                                            .child(
                                                div()
                                                    .text_size(px(11.))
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
                                                            .w(relative(
                                                                (pct as f32 / 100.0).max(0.04),
                                                            ))
                                                            .rounded_full()
                                                            .bg(palette.accent_indigo),
                                                    ),
                                            ),
                                    )
                                }),
                        )
                        // 前置代理跳板
                        .child(
                            v_flex()
                                .w_full()
                                .px(px(12.))
                                .py(px(10.))
                                .rounded_xl()
                                .bg(palette.muted_surface_bg)
                                .border_1()
                                .border_color(palette.border)
                                .gap(px(8.))
                                .child(
                                    v_flex()
                                        .gap(px(2.))
                                        .child(
                                            div()
                                                .text_size(px(12.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(palette.text_primary)
                                                .child("前置代理跳板（Clash / FlClash / v2rayN 等本机端口）"),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.))
                                                .text_color(palette.text_muted)
                                                .child("自动探测系统代理与常见端口（带绿点为当前在线），也可直接选择常用预设或手填自定义端口号；海外/直连网络选「直连」即可"),
                                        ),
                                )
                                .child(hop_pills)
                                .child(
                                    h_flex()
                                        .w_full()
                                        .items_center()
                                        .gap(px(8.))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .child(Input::new(&ws.onboarding_hop_input)),
                                        )
                                        .child(
                                            div()
                                                .id("onboarding-probe-hop")
                                                .flex_shrink_0()
                                                .px(px(12.))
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
                                                    let _ = this_probe_hop.update(cx, |w, _| {
                                                        let raw = w
                                                            .onboarding_modal
                                                            .as_ref()
                                                            .map(|om| om.default_local_hop.clone())
                                                            .unwrap_or_default();
                                                        w.send_cmd(BackendCmd::ProbeLocalHop {
                                                            addr: raw,
                                                        });
                                                    });
                                                })
                                                .child("测通"),
                                        ),
                                ),
                        ),
                )
                // 区块 2：一键接管配置
                .child(
                    v_flex()
                        .w_full()
                        .gap(px(8.))
                        .child(
                            div()
                                .text_size(px(12.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text_secondary)
                                .child("2. 一键接管配置（稍后均可在设置页随时修改）"),
                        )
                        .child(setup_rows),
                ),
        )
        // 底栏
        .child(
            h_flex()
                .flex_shrink_0()
                .w_full()
                .px(px(20.))
                .py(px(12.))
                .border_t_1()
                .border_color(palette.divider)
                .bg(palette.muted_surface_bg)
                .items_center()
                .justify_between()
                .child(
                    div()
                        .id("onboarding-skip")
                        .px(px(12.))
                        .py(px(7.))
                        .rounded_xl()
                        .cursor_pointer()
                        .hover(|s| s.bg(palette.subtle_bg))
                        .text_size(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.text_muted)
                        .on_click(move |_, _, cx| {
                            let _ = this_skip.update(cx, |w, cx| {
                                w.close_onboarding_modal(true, cx);
                            });
                        })
                        .child("跳过，稍后在设置中配置"),
                )
                .child(
                    div()
                        .id("onboarding-submit")
                        .px(px(18.))
                        .py(px(8.))
                        .rounded_xl()
                        .bg(palette.brand_gradient())
                        .shadow(palette.button_shadow())
                        .cursor_pointer()
                        .hover(|s| s.opacity(0.92))
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.primary_fg)
                        .on_click(move |_, _, cx| {
                            let _ = this_submit.update(cx, |w, cx| {
                                w.submit_onboarding_modal(cx);
                            });
                        })
                        .child("一键完成初始化并进入"),
                ),
        );

    modal_backdrop("onboarding-modal-backdrop", card, move |_, cx| {
        let _ = this_dismiss.update(cx, |w, cx| w.close_onboarding_modal(true, cx));
    })
}

/// 添加或编辑内嵌订阅（Mihomo / sing-box 共用）弹窗。
pub fn render_mihomo_sub_modal(
    ws: &Workspace,
    this: &Entity<Workspace>,
    palette: &Palette,
) -> AnyElement {
    let Some(ref m) = ws.mihomo_sub_modal else {
        return div().into_any_element();
    };
    let is_edit = m.editing_sub_id.is_some();
    let this_close = this.clone();
    let this_cancel = this.clone();
    let this_dismiss = this.clone();
    let this_submit = this.clone();

    let card = v_flex()
        .id("mihomo-sub-modal-card")
        .w(px(560.))
        .max_h(px(620.))
        .overflow_y_scroll()
        .p(px(22.))
        .gap(px(13.))
        .rounded_2xl()
        .bg(palette.panel_bg)
        .border_1()
        .border_color(palette.border)
        .shadow(palette.card_shadow(true))
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .justify_between()
                .items_center()
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(8.))
                        .child(lucide_icon(
                            CatalogIcon::Waypoints,
                            17.,
                            palette.accent_indigo,
                        ))
                        .child(
                            div()
                                .text_size(px(15.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(palette.text_primary)
                                .child(if is_edit {
                                    "编辑订阅（改名 / 更换订阅链接）"
                                } else {
                                    "添加订阅 / 导入节点（Mihomo 与 sing-box 共用）"
                                }),
                        ),
                )
                .child(
                    div()
                        .id("mihomo-sub-close")
                        .flex_shrink_0()
                        .cursor_pointer()
                        .on_click(move |_, _, cx| {
                            let _ = this_close.update(cx, |w, cx| w.close_mihomo_sub_modal(cx));
                        })
                        .child(lucide_icon(CatalogIcon::X, 16., palette.text_muted)),
                ),
        )
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .p(px(10.))
                .gap(px(8.))
                .rounded_xl()
                .bg(palette.subtle_bg)
                .border_1()
                .border_color(palette.border)
                .items_center()
                .child(div().flex_shrink_0().child(lucide_icon(
                    CatalogIcon::ShieldCheck,
                    15.,
                    palette.status_ok,
                )))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(11.5))
                        .text_color(palette.text_secondary)
                        .child(if is_edit {
                            "只改名称将立即保存；填写新订阅链接时将自动重新拉取节点，并完整保留既有账号绑定与链式设置。".to_string()
                        } else {
                            "订阅链接与节点配置均经本机 DPAPI 加密落盘，一份订阅同时供 Mihomo 与 sing-box 双内核使用，绝不改动本机系统代理。".to_string()
                        }),
                ),
        )
        .child(field_row(
            if is_edit {
                "订阅名称（必填）"
            } else {
                "订阅名称（可选）"
            },
            Input::new(&m.name_input),
            palette,
        ))
        .when(is_edit, |el| {
            let cur_masked = m
                .existing_masked_url
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "（本地粘贴导入，当前无远程链接）".into());
            el.child(
                div()
                    .w_full()
                    .min_w_0()
                    .px(px(10.))
                    .py(px(7.))
                    .rounded_lg()
                    .bg(palette.muted_surface_bg)
                    .border_1()
                    .border_color(palette.border)
                    .text_size(px(11.))
                    .text_color(palette.text_muted)
                    .truncate()
                    .child(format!("当前订阅链接：{cur_masked}")),
            )
            .child(field_row(
                "更换订阅链接（可选，留空保持原链接不变）",
                Input::new(&m.url_input),
                palette,
            ))
        })
        .when(!is_edit, |el| {
            el.child(field_row(
                "方式 1：远程订阅链接（Clash YAML / Base64 均可）",
                Input::new(&m.url_input),
                palette,
            ))
            .child(field_row(
                "方式 2：或直接粘贴 YAML 配置 / 多行分享链接（vless / vmess / trojan / ss / hy2 / tuic / anytls / socks5）",
                Input::new(&m.raw_input),
                palette,
            ))
        })
        .when_some(m.error.clone(), |el, err| {
            el.child(
                div()
                    .w_full()
                    .min_w_0()
                    .px(px(10.))
                    .py(px(7.))
                    .rounded_lg()
                    .bg(palette.err_tint)
                    .text_size(px(11.5))
                    .text_color(palette.status_err)
                    .child(err),
            )
        })
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .justify_end()
                .items_center()
                .gap(px(8.))
                .pt(px(4.))
                .child(
                    div()
                        .id("mihomo-sub-cancel")
                        .flex_shrink_0()
                        .px(px(14.))
                        .py(px(8.))
                        .rounded_xl()
                        .border_1()
                        .border_color(palette.border)
                        .bg(palette.card_solid_bg)
                        .cursor_pointer()
                        .hover(|s| s.bg(palette.subtle_bg))
                        .text_size(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.text_secondary)
                        .on_click(move |_, _, cx| {
                            let _ = this_cancel.update(cx, |w, cx| w.close_mihomo_sub_modal(cx));
                        })
                        .child("取消"),
                )
                .child(
                    h_flex()
                        .id("mihomo-sub-submit")
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(6.))
                        .px(px(16.))
                        .py(px(8.))
                        .rounded_xl()
                        .bg(palette.primary_bg)
                        .cursor_pointer()
                        .shadow(palette.button_shadow())
                        .hover(|s| s.opacity(0.92))
                        .text_size(px(12.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.primary_fg)
                        .on_click(move |_, _, cx| {
                            let _ = this_submit.update(cx, |w, cx| w.submit_mihomo_sub_modal(cx));
                        })
                        .child(lucide_icon(CatalogIcon::Check, 13., palette.primary_fg))
                        .child(if is_edit { "保存修改" } else { "解析并导入" }),
                ),
        );

    modal_backdrop("mihomo-sub-modal-backdrop", card, move |_, cx| {
        let _ = this_dismiss.update(cx, |w, cx| w.close_mihomo_sub_modal(cx));
    })
}

/// 为 Mihomo 订阅内指定节点选择链式前置中转（`dialer-proxy`）弹窗。
pub fn render_mihomo_dialer_modal(
    ws: &Workspace,
    this: &Entity<Workspace>,
    palette: &Palette,
) -> AnyElement {
    let Some(ref m) = ws.mihomo_dialer_modal else {
        return div().into_any_element();
    };
    let Some(sub) = ws.mihomo.subscriptions.iter().find(|s| s.id == m.sub_id) else {
        return div().into_any_element();
    };
    let current_node = sub.nodes.iter().find(|n| n.name == m.node_name);
    let current_override = current_node.and_then(|n| n.override_dialer.clone());
    let raw_dialer = current_node.and_then(|n| n.source_dialer.clone());
    let effective_dialer = current_node.and_then(|n| n.effective_dialer.clone());

    let q = m.search_query.trim();
    let candidates: Vec<_> = sub
        .nodes
        .iter()
        .filter(|n| n.name != m.node_name)
        .filter(|n| {
            if q.is_empty() {
                return true;
            }
            n.name.to_ascii_lowercase().contains(q)
                || n.protocol.to_ascii_lowercase().contains(q)
                || n.server_masked.to_ascii_lowercase().contains(q)
        })
        .take(150)
        .collect();

    let sub_id_def = m.sub_id.clone();
    let node_name_def = m.node_name.clone();
    let sub_id_dir = m.sub_id.clone();
    let node_name_dir = m.node_name.clone();

    let this_close = this.clone();
    let this_dismiss = this.clone();
    let this_default = this.clone();
    let this_direct = this.clone();

    let is_default_active = current_override.is_none();
    let is_direct_active = current_override.as_deref() == Some(MIHOMO_DIALER_DIRECT_SENTINEL);

    let mut list_box = v_flex()
        .id("mihomo-dialer-list")
        .w_full()
        .min_w_0()
        .max_h(px(300.))
        .overflow_y_scroll()
        .gap(px(5.))
        .pr(px(4.));

    if candidates.is_empty() {
        list_box = list_box.child(
            div()
                .w_full()
                .py(px(20.))
                .text_center()
                .text_size(px(12.))
                .text_color(palette.text_muted)
                .child("没有匹配的其他同订阅节点"),
        );
    } else {
        for (idx, cand) in candidates.iter().enumerate() {
            let selected = current_override.as_deref() == Some(cand.name.as_str());
            let sid = m.sub_id.clone();
            let target_node = m.node_name.clone();
            let chosen_dialer = cand.name.clone();
            let this_pick = this.clone();
            let delay_str = cand
                .delay_ms
                .map(|ms| format!("{ms}ms"))
                .unwrap_or_else(|| "--".into());

            list_box = list_box.child(
                h_flex()
                    .id(SharedString::from(format!("mihomo-dialer-cand-{idx}")))
                    .w_full()
                    .min_w_0()
                    .px(px(10.))
                    .py(px(7.))
                    .gap(px(8.))
                    .rounded_xl()
                    .cursor_pointer()
                    .bg(if selected {
                        palette.blue_tint
                    } else {
                        palette.card_solid_bg
                    })
                    .border_1()
                    .border_color(if selected {
                        palette.border_strong
                    } else {
                        palette.border
                    })
                    .hover(|s| s.bg(palette.subtle_bg))
                    .items_center()
                    .justify_between()
                    .on_click(move |_, _, cx| {
                        let s = sid.clone();
                        let n = target_node.clone();
                        let d = chosen_dialer.clone();
                        let _ = this_pick.update(cx, |w, cx| {
                            w.apply_mihomo_dialer_override(s, n, Some(d), cx);
                        });
                    })
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(1.))
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_primary)
                                    .child(cand.name.clone()),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(10.5))
                                    .text_color(palette.text_faint)
                                    .child(format!(
                                        "{} · {} · 延迟 {delay_str}",
                                        cand.protocol.to_ascii_uppercase(),
                                        cand.server_masked
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .px(px(8.))
                            .py(px(2.5))
                            .rounded_full()
                            .bg(if selected {
                                palette.primary_bg
                            } else {
                                palette.subtle_bg
                            })
                            .text_size(px(10.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if selected {
                                palette.primary_fg
                            } else {
                                palette.text_muted
                            })
                            .child(if selected { "已选前置" } else { "选为前置" }),
                    ),
            );
        }
    }

    let current_desc = match effective_dialer {
        Some(d) => format!("当前生效：经「{d}」链式中转"),
        None => "当前生效：直连该落地节点（无链式前置）".into(),
    };

    let card = v_flex()
        .id("mihomo-dialer-modal-card")
        .w(px(540.))
        .max_h(px(620.))
        .overflow_y_scroll()
        .p(px(22.))
        .gap(px(12.))
        .rounded_2xl()
        .bg(palette.panel_bg)
        .border_1()
        .border_color(palette.border)
        .shadow(palette.card_shadow(true))
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .justify_between()
                .items_center()
                .gap(px(8.))
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap(px(8.))
                        .child(div().flex_shrink_0().child(lucide_icon(
                            CatalogIcon::SlidersHorizontal,
                            16.,
                            palette.accent_indigo,
                        )))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(15.))
                                .font_weight(FontWeight::BOLD)
                                .text_color(palette.text_primary)
                                .child(format!("链式前置中转 · {}", m.node_name)),
                        ),
                )
                .child(
                    div()
                        .id("mihomo-dialer-close")
                        .flex_shrink_0()
                        .cursor_pointer()
                        .on_click(move |_, _, cx| {
                            let _ = this_close.update(cx, |w, cx| w.close_mihomo_dialer_modal(cx));
                        })
                        .child(lucide_icon(CatalogIcon::X, 16., palette.text_muted)),
                ),
        )
        .child(
            div()
                .w_full()
                .min_w_0()
                .px(px(10.))
                .py(px(8.))
                .rounded_xl()
                .bg(palette.subtle_bg)
                .border_1()
                .border_color(palette.border)
                .text_size(px(11.5))
                .text_color(palette.text_secondary)
                .child(format!(
                    "{current_desc}（对应 sing-box detour / Mihomo dialer-proxy，自动防环路死锁；修改后立即热重载生效）"
                )),
        )
        // 快捷模式：恢复订阅默认 / 强制直连
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .gap(px(8.))
                .child(
                    v_flex()
                        .id("mihomo-dialer-opt-default")
                        .flex_1()
                        .min_w_0()
                        .p(px(10.))
                        .gap(px(2.))
                        .rounded_xl()
                        .cursor_pointer()
                        .bg(if is_default_active {
                            palette.card_solid_bg
                        } else {
                            palette.muted_surface_bg
                        })
                        .border_1()
                        .border_color(if is_default_active {
                            palette.border_strong
                        } else {
                            palette.border
                        })
                        .hover(|s| s.bg(palette.card_solid_bg))
                        .on_click(move |_, _, cx| {
                            let s = sub_id_def.clone();
                            let n = node_name_def.clone();
                            let _ = this_default.update(cx, |w, cx| {
                                w.apply_mihomo_dialer_override(s, n, None, cx);
                            });
                        })
                        .child(
                            div()
                                .text_size(px(12.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child("恢复订阅默认"),
                        )
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .truncate()
                                .text_size(px(10.5))
                                .text_color(palette.text_muted)
                                .child(match raw_dialer {
                                    Some(r) => format!("沿用原配置: {r}"),
                                    None => "原配置无前置（直连）".into(),
                                }),
                        ),
                )
                .child(
                    v_flex()
                        .id("mihomo-dialer-opt-direct")
                        .flex_1()
                        .min_w_0()
                        .p(px(10.))
                        .gap(px(2.))
                        .rounded_xl()
                        .cursor_pointer()
                        .bg(if is_direct_active {
                            palette.card_solid_bg
                        } else {
                            palette.muted_surface_bg
                        })
                        .border_1()
                        .border_color(if is_direct_active {
                            palette.border_strong
                        } else {
                            palette.border
                        })
                        .hover(|s| s.bg(palette.card_solid_bg))
                        .on_click(move |_, _, cx| {
                            let s = sub_id_dir.clone();
                            let n = node_name_dir.clone();
                            let _ = this_direct.update(cx, |w, cx| {
                                w.apply_mihomo_dialer_override(
                                    s,
                                    n,
                                    Some(MIHOMO_DIALER_DIRECT_SENTINEL.into()),
                                    cx,
                                );
                            });
                        })
                        .child(
                            div()
                                .text_size(px(12.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child("强制直连落地"),
                        )
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .truncate()
                                .text_size(px(10.5))
                                .text_color(palette.text_muted)
                                .child("忽略订阅自带 dialer-proxy"),
                        ),
                ),
        )
        .child(
            div()
                .w_full()
                .min_w_0()
                .child(Input::new(&m.search_input)),
        )
        .child(list_box);

    modal_backdrop("mihomo-dialer-modal-backdrop", card, move |_, cx| {
        let _ = this_dismiss.update(cx, |w, cx| w.close_mihomo_dialer_modal(cx));
    })
}

/// 居中弹窗：快速搜索并挑选 1 个订阅节点作为「全局前置 (:11899)」替代本机 Clash。
pub fn render_mihomo_hop_picker_modal(
    ws: &Workspace,
    this: &Entity<Workspace>,
    palette: &Palette,
) -> AnyElement {
    let Some(ref m) = ws.mihomo_hop_picker_modal else {
        return div().into_any_element();
    };
    let q = m.search_query.trim();
    let this_close = this.clone();
    let this_dismiss = this.clone();
    let this_add_sub = this.clone();

    let mut all_nodes: Vec<&crate::core::models::MihomoNodeSummary> = ws
        .mihomo
        .subscriptions
        .iter()
        .flat_map(|s| s.nodes.iter())
        .filter(|n| {
            if q.is_empty() {
                return true;
            }
            n.name.to_ascii_lowercase().contains(q)
                || n.sub_name.to_ascii_lowercase().contains(q)
                || n.protocol.to_ascii_lowercase().contains(q)
                || n.server_masked.to_ascii_lowercase().contains(q)
        })
        .collect();
    // 排序优先级：当前已是前置 -> 已测延迟由低到高 -> 名称
    all_nodes.sort_by(|a, b| {
        b.is_hop_node
            .cmp(&a.is_hop_node)
            .then_with(|| {
                a.delay_ms
                    .unwrap_or(u64::MAX)
                    .cmp(&b.delay_ms.unwrap_or(u64::MAX))
            })
            .then_with(|| a.name.cmp(&b.name))
    });

    let total_subs = ws.mihomo.subscriptions.len();
    let has_any_node = ws.mihomo.subscriptions.iter().any(|s| !s.nodes.is_empty());

    let mut list_box = v_flex()
        .id("mihomo-hop-picker-list")
        .w_full()
        .min_w_0()
        .max_h(px(340.))
        .overflow_y_scroll()
        .gap(px(6.))
        .pr(px(4.));

    if !has_any_node {
        list_box = list_box.child(
            v_flex()
                .w_full()
                .py(px(28.))
                .gap(px(10.))
                .items_center()
                .justify_center()
                .rounded_xl()
                .bg(palette.muted_surface_bg)
                .border_1()
                .border_color(palette.border)
                .child(
                    div()
                        .text_size(px(13.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary)
                        .child("当前还没有订阅节点可选"),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(palette.text_muted)
                        .child("导入你的机场订阅或节点链接后，即可任选 1 个节点作为全局前置替代本机 Clash"),
                )
                .child(
                    h_flex()
                        .id("hop-picker-add-sub")
                        .px(px(14.))
                        .py(px(7.))
                        .rounded_xl()
                        .bg(palette.primary_bg)
                        .cursor_pointer()
                        .hover(|s| s.opacity(0.9))
                        .text_size(px(12.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.primary_fg)
                        .on_click(move |_, window, cx| {
                            let _ = this_add_sub.update(cx, |w, cx| {
                                w.close_mihomo_hop_picker_modal(cx);
                                w.open_mihomo_sub_modal(window, cx);
                            });
                        })
                        .child("立即添加订阅"),
                ),
        );
    } else if all_nodes.is_empty() {
        list_box = list_box.child(
            div()
                .w_full()
                .py(px(24.))
                .text_center()
                .text_size(px(12.))
                .text_color(palette.text_muted)
                .child("没有匹配的订阅节点，请换个关键词试试"),
        );
    } else {
        for (idx, node) in all_nodes.iter().take(150).enumerate() {
            let sid = node.sub_id.clone();
            let nm = node.name.clone();
            let sid_test = sid.clone();
            let nm_test = nm.clone();
            let this_pick = this.clone();
            let this_test_one = this.clone();
            let is_cur = node.is_hop_node;
            let delay_str = node
                .delay_ms
                .map(|ms| format!("{ms}ms"))
                .unwrap_or_else(|| "测速".into());
            let delay_color = match node.delay_ms {
                Some(ms) if ms < 180 => palette.status_ok,
                Some(ms) if ms < 450 => palette.accent_amber,
                Some(_) => palette.status_err,
                None => palette.text_muted,
            };

            list_box = list_box.child(
                h_flex()
                    .id(SharedString::from(format!("hop-picker-item-{idx}")))
                    .w_full()
                    .min_w_0()
                    .px(px(11.))
                    .py(px(8.))
                    .gap(px(8.))
                    .rounded_xl()
                    .cursor_pointer()
                    .bg(if is_cur {
                        palette.ok_tint
                    } else {
                        palette.card_solid_bg
                    })
                    .border_1()
                    .border_color(if is_cur {
                        palette.status_ok.opacity(0.5)
                    } else {
                        palette.border
                    })
                    .hover(|s| s.bg(palette.subtle_bg))
                    .items_center()
                    .justify_between()
                    .on_click(move |_, _, cx| {
                        let s = sid.clone();
                        let n = nm.clone();
                        let _ = this_pick.update(cx, |w, cx| {
                            w.pick_mihomo_hop_from_modal(s, n, cx);
                        });
                    })
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(
                                h_flex()
                                    .min_w_0()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(status_dot(
                                        if is_cur {
                                            palette.status_ok
                                        } else {
                                            palette.status_idle
                                        },
                                        is_cur,
                                        6.,
                                    ))
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(12.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(palette.text_primary)
                                            .child(node.name.clone()),
                                    ),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(10.5))
                                    .text_color(palette.text_faint)
                                    .child(format!(
                                        "{} · {} · {}",
                                        node.sub_name,
                                        node.protocol.to_ascii_uppercase(),
                                        node.server_masked
                                    )),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                h_flex()
                                    .id(SharedString::from(format!("hop-picker-test-one-{idx}")))
                                    .items_center()
                                    .gap(px(3.))
                                    .px(px(7.))
                                    .py(px(2.5))
                                    .rounded_full()
                                    .bg(palette.subtle_bg)
                                    .border_1()
                                    .border_color(palette.border)
                                    .cursor_pointer()
                                    .hover(|s| s.border_color(palette.border_strong))
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(delay_color)
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(move |_, _, cx| {
                                        cx.stop_propagation();
                                        let s = sid_test.clone();
                                        let n = nm_test.clone();
                                        let _ = this_test_one.update(cx, |w, cx| {
                                            w.trigger_mihomo_nodes_delay_test(vec![(s, n)], cx);
                                        });
                                    })
                                    .child(lucide_icon(CatalogIcon::Zap, 10., delay_color))
                                    .child(delay_str),
                            )
                            .child(
                                div()
                                    .px(px(9.))
                                    .py(px(3.))
                                    .rounded_full()
                                    .bg(if is_cur {
                                        palette.status_ok
                                    } else {
                                        palette.primary_bg
                                    })
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.primary_fg)
                                    .child(if is_cur { "✓ 当前在用" } else { "选用" }),
                            ),
                    ),
            );
        }
    }

    let card = v_flex()
        .id("mihomo-hop-picker-card")
        .w(px(560.))
        .max_h(px(620.))
        .overflow_y_scroll()
        .p(px(22.))
        .gap(px(12.))
        .rounded_2xl()
        .bg(palette.panel_bg)
        .border_1()
        .border_color(palette.border)
        .shadow(palette.card_shadow(true))
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .justify_between()
                .items_center()
                .gap(px(8.))
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap(px(8.))
                        .child(div().flex_shrink_0().child(lucide_icon(
                            CatalogIcon::Waypoints,
                            16.5,
                            palette.accent_indigo,
                        )))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(15.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(palette.text_primary)
                                .child("选择全局前置节点（替代本机 Clash）"),
                        ),
                )
                .child(
                    div()
                        .id("mihomo-hop-picker-close")
                        .flex_shrink_0()
                        .cursor_pointer()
                        .on_click(move |_, _, cx| {
                            let _ =
                                this_close.update(cx, |w, cx| w.close_mihomo_hop_picker_modal(cx));
                        })
                        .child(lucide_icon(CatalogIcon::X, 16., palette.text_muted)),
                ),
        )
        .when_some(m.reason.clone(), |el, reason| {
            el.child(
                div()
                    .w_full()
                    .min_w_0()
                    .px(px(11.))
                    .py(px(8.))
                    .rounded_xl()
                    .bg(palette.subtle_bg)
                    .border_1()
                    .border_color(palette.border)
                    .text_size(px(11.5))
                    .text_color(palette.text_secondary)
                    .child(reason),
            )
        })
        .when(has_any_node, |el| {
            let this_batch_test = this.clone();
            let testing = ws.mihomo_delay_testing;
            let filtered_targets: Vec<(String, String)> = if m.search_query.trim().is_empty() {
                Vec::new()
            } else {
                all_nodes
                    .iter()
                    .take(150)
                    .map(|n| (n.sub_id.clone(), n.name.clone()))
                    .collect()
            };
            let test_btn_label = if testing {
                "测速中…".to_string()
            } else if filtered_targets.is_empty() {
                "全部测速".to_string()
            } else {
                format!("测当前 {} 个", filtered_targets.len())
            };
            el.child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex_1().min_w_0().child(Input::new(&m.search_input)))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(11.))
                            .text_color(palette.text_muted)
                            .child(format!("{total_subs} 订阅 · {} 节点", all_nodes.len())),
                    )
                    .child(
                        h_flex()
                            .id("hop-picker-batch-delay-test")
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(4.))
                            .px(px(9.))
                            .py(px(5.))
                            .rounded_lg()
                            .bg(if testing {
                                palette.warn_tint
                            } else {
                                palette.card_solid_bg
                            })
                            .border_1()
                            .border_color(if testing {
                                palette.accent_amber.opacity(0.45)
                            } else {
                                palette.border
                            })
                            .when(!testing, |b| b.cursor_pointer().hover(|s| s.bg(palette.subtle_bg)))
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if testing {
                                palette.accent_amber
                            } else {
                                palette.text_primary
                            })
                            .on_click(move |_, _, cx| {
                                let targets = filtered_targets.clone();
                                let _ = this_batch_test.update(cx, |w, cx| {
                                    w.trigger_mihomo_nodes_delay_test(targets, cx);
                                });
                            })
                            .child(lucide_icon(CatalogIcon::Zap, 11.5, palette.accent_amber))
                            .child(test_btn_label),
                    ),
            )
        })
        .child(list_box);

    modal_backdrop("mihomo-hop-picker-backdrop", card, move |_, cx| {
        let _ = this_dismiss.update(cx, |w, cx| w.close_mihomo_hop_picker_modal(cx));
    })
}

/// 居中弹窗：快速切换账号出口节点（手动家宽优先置顶，支持仅当前号 / 同节点批量 / 全号 / 一键均分家宽与顺手清理重复中转）。
pub fn render_account_egress_picker_modal(
    ws: &Workspace,
    this: &Entity<Workspace>,
    palette: &Palette,
) -> AnyElement {
    let Some(m) = ws.account_egress_picker_modal.as_ref() else {
        return div().into_any_element();
    };
    let this_close = this.clone();
    let this_dismiss = this.clone();
    let this_dist = this.clone();
    let this_clean_toggle = this.clone();
    let this_add_proxy = this.clone();

    let active_acc = ws.active_account_for_egress_picker();
    let active_email_display = active_acc
        .map(|a| ws.display_email(&a.email))
        .unwrap_or_else(|| "未检测到当前账号".into());
    let cur_bound_id = active_acc.and_then(|a| a.bound_proxy_id.clone());

    let enabled_accounts_count = ws.accounts.iter().filter(|a| !a.disabled).count();
    let same_proxy_count = match cur_bound_id.as_deref() {
        Some(pid) => ws
            .accounts
            .iter()
            .filter(|a| !a.disabled && a.bound_proxy_id.as_deref() == Some(pid))
            .count(),
        None => usize::from(active_acc.is_some()),
    };

    let manual_healthy_count = ws
        .proxies
        .iter()
        .filter(|p| !p.is_mihomo() && p.hk_redirected != Some(true))
        .count();

    let redundant_mihomo_name = ws
        .redundant_mihomo_egress_proxy_id()
        .and_then(|pid| ws.proxies.iter().find(|p| p.id == pid))
        .map(|p| p.name.clone());

    let global_hop_active = !ws.settings.default_local_hop.trim().is_empty();
    let hop_node_name = ws.settings.mihomo_hop_node_name.trim();

    let q = m.search_query.trim();
    let mut candidates: Vec<&crate::core::models::ProxyNode> = ws
        .proxies
        .iter()
        .filter(|p| proxy_matches_search(p, q))
        .collect();
    // 排序优先级：手动家宽健康节点置顶 -> 其它健康节点 -> 停用/送中节点；同层按端口升序
    candidates.sort_by_key(|p| {
        let is_hk = p.hk_redirected == Some(true);
        let is_manual = !p.is_mihomo();
        let rank = if is_hk {
            3u8
        } else if is_manual && p.enabled {
            0u8
        } else if is_manual {
            1u8
        } else {
            2u8
        };
        (rank, p.effective_port())
    });

    let scope_btn = |id: &'static str,
                     label: String,
                     target_scope: AccountEgressRebindScope,
                     active: bool| {
        let this_s = this.clone();
        div()
            .id(id)
            .flex_shrink_0()
            .px(px(9.))
            .py(px(4.))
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
            .on_click(move |_, _, cx| {
                let _ = this_s.update(cx, |w, cx| {
                    if let Some(ref mut pm) = w.account_egress_picker_modal {
                        pm.scope = target_scope;
                        cx.notify();
                    }
                });
            })
            .child(label)
    };

    let mut list_box = v_flex()
        .id("account-egress-picker-list")
        .w_full()
        .min_w_0()
        .max_h(px(330.))
        .overflow_y_scroll()
        .gap(px(6.));

    if ws.proxies.is_empty() {
        list_box = list_box.child(
            v_flex()
                .w_full()
                .py(px(22.))
                .px(px(14.))
                .gap(px(10.))
                .items_center()
                .rounded_xl()
                .bg(palette.muted_surface_bg)
                .border_1()
                .border_color(palette.border)
                .child(
                    div()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.text_secondary)
                        .child("代理池中尚未添加任何家宽或独立出口节点"),
                )
                .child(
                    div()
                        .id("egress-picker-add-proxy")
                        .px(px(14.))
                        .py(px(6.5))
                        .rounded_xl()
                        .bg(palette.primary_bg)
                        .cursor_pointer()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.primary_fg)
                        .on_click(move |_, window, cx| {
                            let _ = this_add_proxy.update(cx, |w, cx| {
                                w.close_account_egress_picker_modal(cx);
                                w.open_proxy_modal(None, false, window, cx);
                            });
                        })
                        .child("+ 新增家宽节点"),
                ),
        );
    } else if candidates.is_empty() {
        list_box = list_box.child(
            div()
                .w_full()
                .py(px(20.))
                .text_center()
                .text_size(px(12.))
                .text_color(palette.text_muted)
                .child("没有匹配当前搜索条件的出口节点"),
        );
    } else {
        for (idx, p) in candidates.iter().enumerate() {
            let pid = p.id.clone();
            let is_cur = cur_bound_id.as_deref() == Some(p.id.as_str());
            let is_manual = !p.is_mihomo();
            let is_hk = p.hk_redirected == Some(true);
            let is_dup_hop = !is_manual
                && ws.settings.has_mihomo_hop()
                && !hop_node_name.is_empty()
                && p.name.trim() == hop_node_name;
            let bound_cnt = ws
                .accounts
                .iter()
                .filter(|a| !a.disabled && a.bound_proxy_id.as_deref() == Some(p.id.as_str()))
                .count();

            let ip_part = p
                .last_egress_ip
                .as_deref()
                .map(|ip| format!("出口 {ip}"))
                .unwrap_or_else(|| "待实测".into());
            let lat_part = p
                .last_latency_ms
                .map(|ms| format!(" · {ms}ms"))
                .unwrap_or_default();
            let disabled_part = if !p.enabled { " · 选后自动启用" } else { "" };
            let subline = format!("{ip_part}{lat_part} · 已绑 {bound_cnt} 个号{disabled_part}");

            let this_pick = this.clone();
            let dot_color = if is_hk {
                palette.status_err
            } else if p.enabled && p.last_egress_ip.is_some() {
                palette.status_ok
            } else {
                palette.status_warn
            };

            list_box = list_box.child(
                h_flex()
                    .id(("egress-picker-row", idx))
                    .w_full()
                    .min_w_0()
                    .justify_between()
                    .items_center()
                    .gap(px(10.))
                    .px(px(12.))
                    .py(px(9.))
                    .rounded_xl()
                    .bg(if is_cur {
                        palette.card_active_bg
                    } else if is_manual && !is_hk {
                        palette.card_solid_bg
                    } else {
                        palette.muted_surface_bg
                    })
                    .border_1()
                    .border_color(if is_cur {
                        palette.border_strong
                    } else if is_manual && !is_hk {
                        palette.status_ok.opacity(0.32)
                    } else {
                        palette.border
                    })
                    .when(!is_hk, |el| {
                        el.cursor_pointer()
                            .hover(|s| s.bg(palette.subtle_bg))
                            .on_click(move |_, _, cx| {
                                let target_id = pid.clone();
                                let _ = this_pick.update(cx, |w, cx| {
                                    w.pick_account_egress_from_modal(target_id, cx);
                                });
                            })
                    })
                    .when(is_hk, |el| el.opacity(0.6))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(3.))
                            .child(
                                h_flex()
                                    .min_w_0()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(status_dot(dot_color, !is_hk && p.enabled, 6.))
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(palette.text_primary)
                                            .child(p.name.clone()),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .px(px(6.))
                                            .py(px(1.5))
                                            .rounded_md()
                                            .bg(palette.subtle_bg)
                                            .text_size(px(10.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(palette.text_secondary)
                                            .child(format!(":{}", p.effective_port())),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .px(px(6.))
                                            .py(px(1.5))
                                            .rounded_full()
                                            .bg(if is_manual {
                                                palette.ok_tint
                                            } else if is_dup_hop {
                                                palette.warn_tint
                                            } else {
                                                palette.subtle_bg
                                            })
                                            .text_size(px(10.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(if is_manual {
                                                palette.status_ok
                                            } else if is_dup_hop {
                                                palette.status_warn
                                            } else {
                                                palette.text_muted
                                            })
                                            .child(if is_manual {
                                                if global_hop_active {
                                                    "手动家宽 · 经前置链式"
                                                } else {
                                                    "手动家宽"
                                                }
                                            } else if is_dup_hop {
                                                "与全局前置重复"
                                            } else {
                                                "订阅出口"
                                            }),
                                    ),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(11.))
                                    .text_color(palette.text_muted)
                                    .child(subline),
                            ),
                    )
                    .child({
                        let this_probe_one = this.clone();
                        let pid_probe = p.id.clone();
                        let is_probing = ws.probing_proxies.contains(&p.id);
                        let lat_label = if is_probing {
                            "测速中…".to_string()
                        } else if let Some(ms) = p.last_latency_ms {
                            format!("{ms}ms")
                        } else {
                            "测速".to_string()
                        };
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                h_flex()
                                    .id(("egress-picker-probe-one", idx))
                                    .items_center()
                                    .gap(px(3.))
                                    .px(px(7.))
                                    .py(px(3.))
                                    .rounded_full()
                                    .bg(palette.subtle_bg)
                                    .border_1()
                                    .border_color(palette.border)
                                    .cursor_pointer()
                                    .hover(|s| s.border_color(palette.border_strong))
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if is_probing {
                                        palette.accent_amber
                                    } else {
                                        palette.text_secondary
                                    })
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(move |_, _, cx| {
                                        cx.stop_propagation();
                                        let id_c = pid_probe.clone();
                                        let _ = this_probe_one.update(cx, |w, cx| {
                                            w.trigger_probe_proxy(id_c, cx);
                                        });
                                    })
                                    .child(lucide_icon(CatalogIcon::Zap, 10., palette.accent_amber))
                                    .child(lat_label),
                            )
                            .child(
                                div()
                                    .px(px(10.))
                                    .py(px(4.))
                                    .rounded_full()
                                    .bg(if is_hk {
                                        palette.err_tint
                                    } else if is_cur {
                                        palette.subtle_bg
                                    } else {
                                        palette.primary_bg
                                    })
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(if is_hk {
                                        palette.status_err
                                    } else if is_cur {
                                        palette.text_secondary
                                    } else {
                                        palette.primary_fg
                                    })
                                    .child(if is_hk {
                                        "已送中"
                                    } else if is_cur {
                                        "当前出口"
                                    } else {
                                        "切换"
                                    }),
                            )
                    }),
            );
        }
    }

    let cleanup_checked = m.cleanup_redundant_mihomo;
    let card = v_flex()
        .id("account-egress-picker-card")
        .w(px(600.))
        .max_h(px(650.))
        .overflow_y_scroll()
        .p(px(22.))
        .gap(px(12.))
        .rounded_2xl()
        .bg(palette.panel_bg)
        .border_1()
        .border_color(palette.border)
        .shadow(palette.card_shadow(true))
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .justify_between()
                .items_center()
                .gap(px(8.))
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap(px(8.))
                        .child(div().flex_shrink_0().child(lucide_icon(
                            CatalogIcon::Network,
                            16.5,
                            palette.status_ok,
                        )))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(15.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(palette.text_primary)
                                .child("切换账号出口节点（即时热切，无需重启）"),
                        ),
                )
                .child(
                    div()
                        .id("account-egress-picker-close")
                        .flex_shrink_0()
                        .cursor_pointer()
                        .on_click(move |_, _, cx| {
                            let _ = this_close
                                .update(cx, |w, cx| w.close_account_egress_picker_modal(cx));
                        })
                        .child(lucide_icon(CatalogIcon::X, 16., palette.text_muted)),
                ),
        )
        .when_some(m.reason.clone(), |el, reason| {
            el.child(
                div()
                    .w_full()
                    .min_w_0()
                    .px(px(11.))
                    .py(px(8.5))
                    .rounded_xl()
                    .bg(palette.warn_tint)
                    .border_1()
                    .border_color(palette.status_warn.opacity(0.35))
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.text_primary)
                    .child(ws.display_text_redacted(&reason)),
            )
        })
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .flex_wrap()
                .justify_between()
                .items_center()
                .gap(px(8.))
                .px(px(11.))
                .py(px(8.))
                .rounded_xl()
                .bg(palette.muted_surface_bg)
                .border_1()
                .border_color(palette.border)
                .child(
                    h_flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(5.))
                        .child(
                            div()
                                .text_size(px(11.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text_muted)
                                .child("范围:"),
                        )
                        .child(scope_btn(
                            "egress-scope-active",
                            format!("仅当前号 ({active_email_display})"),
                            AccountEgressRebindScope::ActiveOnly,
                            m.scope == AccountEgressRebindScope::ActiveOnly,
                        ))
                        .when(same_proxy_count > 1, |el| {
                            el.child(scope_btn(
                                "egress-scope-same",
                                format!("同节点 {same_proxy_count} 个号"),
                                AccountEgressRebindScope::SameProxyAccounts,
                                m.scope == AccountEgressRebindScope::SameProxyAccounts,
                            ))
                        })
                        .when(enabled_accounts_count > 1, |el| {
                            el.child(scope_btn(
                                "egress-scope-all",
                                format!("全部 {enabled_accounts_count} 个号"),
                                AccountEgressRebindScope::AllAccounts,
                                m.scope == AccountEgressRebindScope::AllAccounts,
                            ))
                        }),
                )
                .when(manual_healthy_count >= 2 && enabled_accounts_count >= 2, |el| {
                    el.child(
                        h_flex()
                            .id("egress-picker-distribute-manual")
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(5.))
                            .px(px(10.))
                            .py(px(5.))
                            .rounded_lg()
                            .bg(palette.status_ok)
                            .cursor_pointer()
                            .hover(|s| s.opacity(0.9))
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.primary_fg)
                            .on_click(move |_, _, cx| {
                                let _ = this_dist.update(cx, |w, cx| {
                                    w.distribute_accounts_to_manual_from_modal(cx);
                                });
                            })
                            .child(lucide_icon(
                                CatalogIcon::Sparkles,
                                11.5,
                                palette.primary_fg,
                            ))
                            .child(format!("一键均分到 {manual_healthy_count} 个家宽")),
                    )
                }),
        )
        .when_some(redundant_mihomo_name, |el, dup_name| {
            el.child(
                h_flex()
                    .id("egress-picker-cleanup-toggle")
                    .w_full()
                    .min_w_0()
                    .justify_between()
                    .items_center()
                    .gap(px(8.))
                    .px(px(11.))
                    .py(px(7.5))
                    .rounded_xl()
                    .bg(palette.subtle_bg)
                    .border_1()
                    .border_color(palette.border)
                    .cursor_pointer()
                    .on_click(move |_, _, cx| {
                        let _ = this_clean_toggle.update(cx, |w, cx| {
                            if let Some(ref mut pm) = w.account_egress_picker_modal {
                                pm.cleanup_redundant_mihomo = !pm.cleanup_redundant_mihomo;
                                cx.notify();
                            }
                        });
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(11.))
                            .text_color(palette.text_secondary)
                            .child(format!(
                                "全部切走后顺手把「{dup_name}」移出账号出口（不影响它继续当全局前置）"
                            )),
                    )
                    .child(toggle_switch(cleanup_checked, palette)),
            )
        })
        .when(!ws.proxies.is_empty(), |el| {
            let this_probe_all = this.clone();
            let probe_ids: Vec<String> = candidates
                .iter()
                .filter(|p| p.hk_redirected != Some(true))
                .map(|p| p.id.clone())
                .collect();
            let any_probing = probe_ids
                .iter()
                .any(|id| ws.probing_proxies.contains(id));
            el.child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex_1().min_w_0().child(Input::new(&m.search_input)))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(11.))
                            .text_color(palette.text_muted)
                            .child(format!(
                                "共 {} 节点（{manual_healthy_count} 家宽）",
                                candidates.len()
                            )),
                    )
                    .child(
                        h_flex()
                            .id("egress-picker-probe-all")
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(4.))
                            .px(px(9.))
                            .py(px(5.))
                            .rounded_lg()
                            .bg(if any_probing {
                                palette.warn_tint
                            } else {
                                palette.card_solid_bg
                            })
                            .border_1()
                            .border_color(if any_probing {
                                palette.accent_amber.opacity(0.45)
                            } else {
                                palette.border
                            })
                            .cursor_pointer()
                            .hover(|s| s.bg(palette.subtle_bg))
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if any_probing {
                                palette.accent_amber
                            } else {
                                palette.text_primary
                            })
                            .on_click(move |_, _, cx| {
                                let ids = probe_ids.clone();
                                let _ = this_probe_all.update(cx, |w, cx| {
                                    for id in ids {
                                        w.trigger_probe_proxy(id, cx);
                                    }
                                });
                            })
                            .child(lucide_icon(CatalogIcon::Zap, 11.5, palette.accent_amber))
                            .child(if any_probing { "测速中…" } else { "全部测速" }),
                    ),
            )
        })
        .child(list_box);

    modal_backdrop("account-egress-picker-backdrop", card, move |_, cx| {
        let _ = this_dismiss.update(cx, |w, cx| w.close_account_egress_picker_modal(cx));
    })
}

/// 居中软件联网更新弹窗：展示版本对比、更新说明、实时下载/SHA-256 进度与一键原目录升级。
pub fn render_update_modal(
    ws: &Workspace,
    this: &Entity<Workspace>,
    palette: &Palette,
) -> AnyElement {
    if !ws.update_modal_open {
        return div().into_any_element();
    }
    let this_close = this.clone();
    let this_dismiss = this.clone();
    let this_recheck = this.clone();
    let this_install = this.clone();
    let this_open_page = this.clone();

    let cur_ver = env!("CARGO_PKG_VERSION");
    let cur_build = crate::core::models::APP_BUILD_ID;
    let info = ws.update_info.clone();
    let prog = ws.update_progress.clone();
    let downloading = prog.as_ref().is_some_and(|p| p.active);

    let (title_badge, badge_bg, badge_fg) = match info.as_ref() {
        Some(u) if u.has_update => (
            format!("发现新版 v{}", u.latest_version),
            palette.ok_tint,
            palette.status_ok,
        ),
        Some(_) => ("当前已是最新".into(), palette.subtle_bg, palette.text_muted),
        None if ws.update_checking => (
            "正在检查…".into(),
            palette.warn_tint,
            palette.accent_amber,
        ),
        None => ("等待检查".into(), palette.subtle_bg, palette.text_muted),
    };

    let progress_block = prog.as_ref().map(|p| {
        let pct = match p.total_bytes {
            Some(tot) if tot > 0 => ((p.downloaded_bytes as f64 / tot as f64) * 100.0).min(100.0),
            _ => 0.0,
        };
        let bytes_label = match p.total_bytes {
            Some(tot) if tot > 0 => format!(
                "{} / {} ({:.0}%)",
                crate::ui::widgets::format_bytes(p.downloaded_bytes),
                crate::ui::widgets::format_bytes(tot),
                pct
            ),
            _ if p.downloaded_bytes > 0 => crate::ui::widgets::format_bytes(p.downloaded_bytes),
            _ => String::new(),
        };
        v_flex()
            .w_full()
            .min_w_0()
            .p(px(11.))
            .gap(px(6.))
            .rounded_xl()
            .bg(if p.error.is_some() {
                palette.err_tint
            } else {
                palette.subtle_bg
            })
            .border_1()
            .border_color(if p.error.is_some() {
                palette.status_err.opacity(0.45)
            } else {
                palette.border
            })
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .justify_between()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if p.error.is_some() {
                                palette.status_err
                            } else {
                                palette.text_primary
                            })
                            .child(p.stage.clone()),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(11.))
                            .text_color(palette.text_muted)
                            .child(bytes_label),
                    ),
            )
            .when(p.total_bytes.is_some() && p.error.is_none(), |el| {
                el.child(
                    div()
                        .w_full()
                        .h(px(6.))
                        .rounded_full()
                        .bg(palette.muted_surface_bg)
                        .overflow_hidden()
                        .child(
                            div()
                                .h_full()
                                .w(relative((pct as f32 / 100.0).clamp(0.02, 1.0)))
                                .bg(palette.status_ok),
                        ),
                )
            })
            .when_some(p.error.clone(), |el, err| {
                el.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(px(11.))
                        .text_color(palette.status_err)
                        .child(err),
                )
            })
    });

    let can_install = !downloading
        && info
            .as_ref()
            .is_some_and(|u| u.has_update && u.download_url.is_some());
    let info_for_install = info.clone();
    let page_url_opt = info.as_ref().and_then(|u| u.release_page_url.clone());

    let card = v_flex()
        .id("app-update-modal-card")
        .w(px(540.))
        .max_h(px(620.))
        .overflow_y_scroll()
        .p(px(22.))
        .gap(px(13.))
        .rounded_2xl()
        .bg(palette.panel_bg)
        .border_1()
        .border_color(palette.border)
        .shadow(palette.card_shadow(true))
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
                        .gap(px(8.))
                        .child(lucide_icon(
                            CatalogIcon::Download,
                            17.,
                            palette.accent_indigo,
                        ))
                        .child(
                            div()
                                .text_size(px(15.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(palette.text_primary)
                                .child("软件联网更新"),
                        )
                        .child(
                            div()
                                .px(px(8.))
                                .py(px(2.))
                                .rounded_full()
                                .bg(badge_bg)
                                .text_size(px(10.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(badge_fg)
                                .child(title_badge),
                        ),
                )
                .child(
                    div()
                        .id("update-modal-close")
                        .flex_shrink_0()
                        .cursor_pointer()
                        .on_click(move |_, _, cx| {
                            let _ = this_close.update(cx, |w, cx| w.close_update_modal(cx));
                        })
                        .child(lucide_icon(CatalogIcon::X, 16., palette.text_muted)),
                ),
        )
        .child(
            v_flex()
                .w_full()
                .min_w_0()
                .p(px(12.))
                .gap(px(5.))
                .rounded_xl()
                .bg(palette.muted_surface_bg)
                .border_1()
                .border_color(palette.border)
                .child(
                    div()
                        .text_size(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.text_primary)
                        .child(format!("当前版本：v{cur_ver}  (build {cur_build})")),
                )
                .when_some(info.as_ref(), |el, u| {
                    let sha_tip = if u.expected_sha256.is_some() {
                        "含 SHA-256 强制验签"
                    } else {
                        "无哈希清单"
                    };
                    el.child(
                        div()
                            .w_full()
                            .min_w_0()
                            .truncate()
                            .text_size(px(11.5))
                            .text_color(palette.text_secondary)
                            .child(format!(
                                "最新版本：v{} ({}) · {} · {sha_tip}",
                                u.latest_version, u.latest_tag, u.source_label
                            )),
                    )
                }),
        )
        .when_some(
            info.as_ref()
                .filter(|u| !u.release_notes.trim().is_empty()),
            |el, u| {
                el.child(
                    v_flex()
                        .id("update-notes-scroll")
                        .w_full()
                        .min_w_0()
                        .max_h(px(210.))
                        .overflow_y_scroll()
                        .p(px(12.))
                        .rounded_xl()
                        .bg(palette.subtle_bg)
                        .border_1()
                        .border_color(palette.border)
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .text_size(px(11.5))
                                .text_color(palette.text_secondary)
                                .child(u.release_notes.clone()),
                        ),
                )
            },
        )
        .when_some(progress_block, |el, b| el.child(b))
        .child({
            let cur_mirror = crate::core::updater::normalize_github_mirror_setting(
                &ws.settings.github_download_mirror,
            );
            let presets: &[(&str, &str, &str)] = &[
                ("upd-m-auto", "自动(直连·慢切镜像)", ""),
                ("upd-m-ghfast", "ghfast.top", "https://ghfast.top/"),
                ("upd-m-ghproxy", "gh-proxy.com", "https://gh-proxy.com/"),
                ("upd-m-hk", "hk.gh-proxy.com", "https://hk.gh-proxy.com/"),
                ("upd-m-direct", "仅原站", crate::core::models::GITHUB_MIRROR_MODE_DIRECT),
            ];
            let is_custom = !cur_mirror.is_empty()
                && !presets.iter().any(|(_, _, v)| cur_mirror.eq_ignore_ascii_case(v));
            let mut row = h_flex()
                .w_full()
                .min_w_0()
                .flex_wrap()
                .items_center()
                .gap(px(5.))
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(palette.text_muted)
                        .child("下载通道："),
                );
            for &(id_s, lbl, val) in presets {
                let active = cur_mirror.eq_ignore_ascii_case(val);
                let this_pick = this.clone();
                let val_owned = val.to_string();
                row = row.child(
                    div()
                        .id(id_s)
                        .px(px(8.))
                        .py(px(3.))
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
                        .text_size(px(10.5))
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
                            if downloading {
                                return;
                            }
                            let _ = this_pick.update(cx, |w, cx| {
                                w.set_github_download_mirror(&val_owned, window, cx);
                            });
                        })
                        .child(lbl),
                );
            }
            if is_custom {
                row = row.child(
                    div()
                        .px(px(8.))
                        .py(px(3.))
                        .rounded_lg()
                        .bg(palette.ok_tint)
                        .text_size(px(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.status_ok)
                        .child(crate::core::updater::github_mirror_display_label(&cur_mirror)),
                );
            }
            row
        })
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .flex_wrap()
                .justify_between()
                .items_center()
                .gap(px(8.))
                .pt(px(4.))
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(7.))
                        .child(
                            div()
                                .id("update-btn-recheck")
                                .flex_shrink_0()
                                .px(px(11.))
                                .py(px(7.))
                                .rounded_xl()
                                .border_1()
                                .border_color(palette.border)
                                .bg(palette.card_solid_bg)
                                .cursor_pointer()
                                .hover(|s| s.bg(palette.subtle_bg))
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.text_secondary)
                                .on_click(move |_, _, cx| {
                                    let _ = this_recheck.update(cx, |w, cx| {
                                        w.trigger_check_update(true, cx);
                                    });
                                })
                                .child(if ws.update_checking {
                                    "检查中…"
                                } else {
                                    "重新检查"
                                }),
                        )
                        .when_some(page_url_opt, |el, url| {
                            el.child(
                                div()
                                    .id("update-btn-open-web")
                                    .flex_shrink_0()
                                    .px(px(11.))
                                    .py(px(7.))
                                    .rounded_xl()
                                    .border_1()
                                    .border_color(palette.border)
                                    .bg(palette.card_solid_bg)
                                    .cursor_pointer()
                                    .hover(|s| s.bg(palette.subtle_bg))
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_secondary)
                                    .on_click(move |_, _, cx| {
                                        let u = url.clone();
                                        if let Err(e) =
                                            crate::core::process::open_url_in_browser(&u)
                                        {
                                            let _ = this_open_page.update(cx, |w, cx| {
                                                w.set_toast(
                                                    ToastKind::Err,
                                                    format!("打开发布页失败: {e}"),
                                                );
                                                cx.notify();
                                            });
                                        }
                                    })
                                    .child("打开发布页"),
                            )
                        }),
                )
                .when(can_install, |el| {
                    el.child(
                        h_flex()
                            .id("update-btn-install")
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(6.))
                            .px(px(15.))
                            .py(px(8.))
                            .rounded_xl()
                            .bg(palette.primary_bg)
                            .cursor_pointer()
                            .shadow(palette.button_shadow())
                            .hover(|s| s.opacity(0.92))
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.primary_fg)
                            .on_click(move |_, _, cx| {
                                if let Some(u) = info_for_install.clone() {
                                    let _ = this_install.update(cx, |w, _| {
                                        w.send_cmd(BackendCmd::DownloadAndInstallUpdate(u));
                                    });
                                }
                            })
                            .child(lucide_icon(CatalogIcon::Download, 13., palette.primary_fg))
                            .child("下载并原地升级"),
                    )
                }),
        );

    modal_backdrop("app-update-modal-backdrop", card, move |_, cx| {
        let _ = this_dismiss.update(cx, |w, cx| w.close_update_modal(cx));
    })
}

fn field_row(label: &'static str, input: impl IntoElement, palette: &Palette) -> impl IntoElement {
    v_flex()
        .w_full()
        .min_w_0()
        .gap(px(4.))
        .child(
            div()
                .w_full()
                .min_w_0()
                .text_size(px(12.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.text_secondary)
                .child(label),
        )
        .child(div().w_full().min_w_0().child(input))
}

/// 轻量账号凭据导出弹窗（单号 & 批量共用，支持标准 JSON / 邮箱----RT / 仅 Refresh Token）。
pub fn render_export_modal(
    ws: &Workspace,
    this: &Entity<Workspace>,
    palette: &Palette,
) -> AnyElement {
    use crate::core::importer::{ExportCredentialFormat, format_accounts_credentials};

    let Some(ref em) = ws.export_modal else {
        return div().into_any_element();
    };
    let refs = ws.export_modal_accounts();
    let count = refs.len();
    let current_fmt = em.format;
    let subtitle = if count == 1 {
        ws.display_email(&em.title)
    } else {
        em.title.clone()
    };
    let privacy_masked = ws.is_privacy_masked();
    let preview_res = format_accounts_credentials(&refs, current_fmt);

    let this_bg = this.clone();
    let this_close = this.clone();
    let this_copy = this.clone();
    let this_save = this.clone();

    let format_pills = [
        ("exp-fmt-json", ExportCredentialFormat::Json),
        ("exp-fmt-delimited", ExportCredentialFormat::Delimited),
        ("exp-fmt-rt", ExportCredentialFormat::RefreshTokenOnly),
    ]
    .into_iter()
    .fold(
        h_flex()
            .p(px(3.))
            .rounded_xl()
            .bg(palette.subtle_bg)
            .border_1()
            .border_color(palette.border)
            .gap(px(3.)),
        |row, (id, fmt)| {
            let active = current_fmt == fmt;
            let this_pick = this.clone();
            row.child(
                div()
                    .id(id)
                    .flex_1()
                    .py(px(5.5))
                    .px(px(10.))
                    .rounded_lg()
                    .cursor_pointer()
                    .bg(if active {
                        palette.card_solid_bg
                    } else {
                        Hsla::transparent_black()
                    })
                    .when(active, |el| el.shadow(palette.nav_active_shadow()))
                    .text_center()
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
                        let _ = this_pick.update(cx, |w, cx| {
                            w.set_export_format(fmt, cx);
                        });
                    })
                    .child(fmt.label()),
            )
        },
    );

    let preview_box: AnyElement = if privacy_masked {
        h_flex()
            .w_full()
            .p(px(14.))
            .gap(px(8.))
            .rounded_xl()
            .bg(palette.muted_surface_bg)
            .border_1()
            .border_color(palette.border)
            .items_center()
            .child(lucide_icon(CatalogIcon::Shield, 15., palette.text_muted))
            .child(
                div()
                    .flex_1()
                    .text_size(px(11.5))
                    .text_color(palette.text_secondary)
                    .child("隐私遮蔽已开启 · 已隐藏明文预览，点击下方按钮仍会复制或导出真实凭据"),
            )
            .into_any_element()
    } else {
        match preview_res {
            Ok(ref text) => {
                let total_lines = text.lines().count();
                let preview_text = if total_lines > 14 {
                    let head = text.lines().take(14).collect::<Vec<_>>().join("\n");
                    format!("{head}\n…（共 {total_lines} 行，完整内容将直接复制或写入文件）")
                } else {
                    text.clone()
                };
                div()
                    .id("export-preview-scroll")
                    .w_full()
                    .max_h(px(210.))
                    .overflow_y_scroll()
                    .p(px(10.))
                    .rounded_xl()
                    .bg(palette.muted_surface_bg)
                    .border_1()
                    .border_color(palette.border)
                    .text_size(px(11.))
                    .text_color(palette.text_secondary)
                    .child(preview_text)
                    .into_any_element()
            }
            Err(ref e) => div()
                .w_full()
                .p(px(12.))
                .rounded_xl()
                .bg(palette.err_tint)
                .text_size(px(11.5))
                .text_color(palette.status_err)
                .child(e.to_string())
                .into_any_element(),
        }
    };

    let can_export = count > 0 && preview_res.is_ok();

    modal_backdrop(
        "export-modal-backdrop",
        v_flex()
            .id("export-modal-card")
            .w(px(500.))
            .p(px(20.))
            .gap(px(14.))
            .rounded_2xl()
            .bg(palette.panel_bg)
            .border_1()
            .border_color(palette.border)
            .shadow(palette.card_shadow(true))
            .child(
                h_flex()
                    .w_full()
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
                                    .child(lucide_icon(
                                        CatalogIcon::Download,
                                        15.,
                                        palette.accent_indigo,
                                    ))
                                    .child(
                                        div()
                                            .text_size(px(15.))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(palette.text_primary)
                                            .child("导出账号凭据"),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(palette.text_muted)
                                    .truncate()
                                    .child(subtitle),
                            ),
                    )
                    .child(
                        div()
                            .id("export-modal-close")
                            .size(px(28.))
                            .rounded_lg()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(|s| s.bg(palette.subtle_bg))
                            .on_click(move |_, _, cx| {
                                let _ = this_close.update(cx, |w, cx| w.close_export_modal(cx));
                            })
                            .child(lucide_icon(CatalogIcon::X, 15., palette.text_muted)),
                    ),
            )
            .child(format_pills)
            .child(preview_box)
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(palette.text_muted)
                            .child("标准 JSON 兼容本工具、Antigravity Tools 与 Cockpit Tools 导入"),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                h_flex()
                                    .id("btn-export-copy")
                                    .items_center()
                                    .gap(px(5.))
                                    .px(px(12.))
                                    .py(px(7.))
                                    .rounded_lg()
                                    .border_1()
                                    .border_color(palette.border_strong)
                                    .bg(palette.card_solid_bg)
                                    .cursor(if can_export {
                                        CursorStyle::PointingHand
                                    } else {
                                        CursorStyle::Arrow
                                    })
                                    .opacity(if can_export { 1.0 } else { 0.45 })
                                    .hover(|s| s.bg(palette.subtle_bg))
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_primary)
                                    .on_click(move |_, _, cx| {
                                        if !can_export {
                                            return;
                                        }
                                        let _ = this_copy.update(cx, |w, cx| {
                                            w.copy_export_credentials(cx);
                                        });
                                    })
                                    .child(lucide_icon(
                                        CatalogIcon::Copy,
                                        12.5,
                                        palette.text_secondary,
                                    ))
                                    .child("复制"),
                            )
                            .child(
                                h_flex()
                                    .id("btn-export-save-file")
                                    .items_center()
                                    .gap(px(5.))
                                    .px(px(13.))
                                    .py(px(7.))
                                    .rounded_lg()
                                    .bg(palette.primary_bg)
                                    .shadow(palette.button_shadow())
                                    .cursor(if can_export {
                                        CursorStyle::PointingHand
                                    } else {
                                        CursorStyle::Arrow
                                    })
                                    .opacity(if can_export { 1.0 } else { 0.45 })
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.primary_fg)
                                    .on_click(move |_, _, cx| {
                                        if !can_export {
                                            return;
                                        }
                                        let _ = this_save.update(cx, |w, cx| {
                                            w.save_export_credentials_to_file(cx);
                                        });
                                    })
                                    .child(lucide_icon(
                                        CatalogIcon::Download,
                                        12.5,
                                        palette.primary_fg,
                                    ))
                                    .child("导出文件"),
                            ),
                    ),
            ),
        move |_, cx| {
            let _ = this_bg.update(cx, |w, cx| w.close_export_modal(cx));
        },
    )
}

fn modal_backdrop(
    id: &'static str,
    content: impl IntoElement,
    on_dismiss: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .absolute()
        .inset_0()
        .p(px(20.))
        .bg(Hsla::from(rgb(0x020617)).opacity(0.42))
        .flex()
        .items_center()
        .justify_center()
        .occlude()
        .on_scroll_wheel(|_, _, cx| {
            cx.stop_propagation();
        })
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            on_dismiss(window, cx);
        })
        .child(
            div()
                .max_w_full()
                .max_h_full()
                .flex()
                .flex_col()
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .on_scroll_wheel(|_, _, cx| {
                    cx.stop_propagation();
                })
                .child(content),
        )
        .into_any_element()
}
