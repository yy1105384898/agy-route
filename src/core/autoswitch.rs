use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;
use url::Url;

use crate::core::fingerprint::desktop_user_data_dir;
use crate::core::models::{
    AccountRecord, ProxyNode, QuotaBucket, QuotaGroup, SwitchTarget,
};

/// 智能排序后的单个接力候选账号。
#[derive(Clone, Debug, Serialize)]
pub struct AutoSwitchCandidate {
    pub account_id: String,
    pub email: String,
    pub cli_alias: String,
    pub tier: String,
    pub proxy_id: String,
    pub proxy_name: String,
    pub proxy_port: u16,
    pub egress_ip: Option<String>,
    pub score_5h: f64,
    pub score_weekly: f64,
    pub active_weekly_ready: bool,
    /// 若来自常用编排队列，则为 1-based 顺位（如 `Some(1)` 表示 `#1`）；否则为 `None`（池内回退）
    pub queue_position: Option<usize>,
    pub reason: String,
}

/// 从运行中的 Antigravity IDE 本地只读探测到的实时快照（零 Google 外网请求）。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct IdeLiveProbe {
    pub ide_running: bool,
    pub cdp_connected: bool,
    pub email: Option<String>,
    pub active_model: Option<String>,
    pub is_turn_running: bool,
    /// 通过本地 SQLite 观测到的活跃主会话/子 Agent 数量（零误伤后台任务）
    pub active_agent_count: usize,
    pub active_agent_titles: Vec<String>,
    pub quota_groups: Vec<LiveQuotaGroup>,
    pub depleted_group: Option<String>,
    /// 触发切换时观测到的最低剩余百分比（如 0 / 8 / 15）
    pub trigger_remaining_pct: Option<i32>,
    pub log_quota_error: bool,
    pub observed_at: i64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct LiveQuotaGroup {
    pub display_name: String,
    pub key: String,
    pub buckets: Vec<LiveQuotaBucket>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct LiveQuotaBucket {
    pub bucket_id: String,
    pub window: String,
    pub remaining_fraction: Option<f64>,
    pub reset_time_ms: Option<i64>,
}

/// 自动换号守护线程对外呈现的实时状态（供 Dashboard 与控制 API 展示）。
#[derive(Clone, Debug, Default, Serialize)]
pub struct AutoSwitchStatus {
    pub enabled: bool,
    pub quota_group: String,
    pub trigger_pct: i32,
    pub mode: String,
    pub ide_running: bool,
    pub cdp_connected: bool,
    pub live_email: Option<String>,
    pub active_model: Option<String>,
    pub is_turn_running: bool,
    pub active_agent_count: usize,
    pub depleted_group: Option<String>,
    pub trigger_remaining_pct: Option<i32>,
    /// 全部 Agent 刚停止后，连续空闲缓冲剩余秒数
    pub idle_grace_remaining_secs: Option<u64>,
    /// 非空表示正处于自动切号倒计时（可随时取消）
    pub pending_target_email: Option<String>,
    pub pending_target_alias: Option<String>,
    pub pending_target_proxy: Option<String>,
    pub countdown_secs_remaining: Option<u64>,
    /// 半自动提醒模式（`notify`）下的推荐切换目标
    pub notify_target_id: Option<String>,
    pub notify_target_email: Option<String>,
    pub notify_target_alias: Option<String>,
    pub last_auto_switch_at: Option<i64>,
    pub last_message: Option<String>,
}

/// 归一配额分组键：`"argon" | "claude" | "gemini" | slug`。
pub fn quota_group_key(display_name: &str, bucket_ids: &str) -> String {
    let combined = format!("{display_name} {bucket_ids}").to_ascii_lowercase();
    if combined.contains("argon") {
        "argon".to_string()
    } else if combined.contains("claude")
        || combined.contains("gpt")
        || combined.contains("openai")
        || combined.contains("3p")
    {
        "claude".to_string()
    } else if combined.contains("gemini") {
        "gemini".to_string()
    } else {
        let slug: String = display_name
            .to_ascii_lowercase()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let trimmed = slug.trim_matches('-').to_string();
        if trimmed.is_empty() {
            "gemini".to_string()
        } else {
            trimmed
        }
    }
}

/// 根据当前选中模型名反推其所属配额分组键。
pub fn resolve_model_quota_group(model_label: &str) -> &'static str {
    let lower = model_label.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return "";
    }
    if lower.contains("argon") {
        "argon"
    } else if lower.contains("claude")
        || lower.contains("gpt")
        || lower.contains("openai")
        || lower.contains("3p")
    {
        "claude"
    } else if lower.contains("gemini") || lower.contains("orchestrator") {
        "gemini"
    } else {
        ""
    }
}

fn parse_rfc3339_secs(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    DateTime::parse_from_rfc3339(trimmed)
        .ok()
        .map(|dt| dt.with_timezone(&Utc).timestamp())
}

/// 计算桶在 `now_unix` 时刻的有效剩余比例：若已过 `reset_time` 且快照采集于重置之前，按自然重置为 1.0 计。
fn effective_bucket_fraction(bucket: &QuotaBucket, fetched_at: i64, now_unix: i64) -> (f64, bool, Option<i64>) {
    let raw = bucket.remaining_fraction.clamp(0.0, 1.0);
    let reset_ts = parse_rfc3339_secs(&bucket.reset_time);
    let is_reset = match reset_ts {
        Some(rt) if fetched_at < rt && now_unix >= rt && raw < 1.0 => true,
        _ => false,
    };
    let eff = if is_reset { 1.0 } else { raw };
    (eff, is_reset, reset_ts)
}

fn account_supports_group_and_model(
    acc: &AccountRecord,
    active_model: &str,
    target_group: &str,
) -> bool {
    let tier = acc.tier_label().to_ascii_uppercase();
    let is_free = tier == "FREE";
    let model_lower = active_model.trim().to_ascii_lowercase();

    // Free 账号不具备 Gemini 4 Neon/Carbon、Argon、Claude Opus 能力
    if is_free {
        if target_group == "argon" || target_group == "claude" {
            return false;
        }
        if model_lower.contains("gemini-4")
            || model_lower.contains("neon")
            || model_lower.contains("carbon")
            || model_lower.contains("argon")
            || model_lower.contains("claude")
        {
            return false;
        }
    }

    // PRO / ULTRA 账号天然支持 Gemini 与 Claude/GPT 全系模型；
    // 轻量控制面刷新有时只返回部分 quota_groups（如仅返回 Claude 组、暂缺 Gemini 组），不应误判为不支持。
    // 仅当目标组为 argon 等专属分组，或账号并非已确认 PRO/ULTRA 时，才用缓存 quota_groups 做严格包含过滤。
    let is_paid = tier == "PRO" || tier == "ULTRA";
    if let Some(ref q) = acc.quota {
        if !q.quota_groups.is_empty() && !target_group.is_empty() {
            let group_keys: HashSet<String> = q
                .quota_groups
                .iter()
                .map(|g| {
                    let bids = g
                        .buckets
                        .iter()
                        .map(|b| b.bucket_id.as_str())
                        .collect::<Vec<_>>()
                        .join(" ");
                    quota_group_key(&g.display_name, &bids)
                })
                .collect();
            let skip_partial_check =
                is_paid && (target_group == "gemini" || target_group == "claude");
            if !skip_partial_check && !group_keys.contains(target_group) {
                return false;
            }
        }
    }
    true
}

/// 智能推荐下一接力账号列表（无自定义编排顺位的兼容入口）。
pub fn rank_auto_switch_candidates(
    accounts: &[AccountRecord],
    proxies: &[ProxyNode],
    active_account_id: Option<&str>,
    active_email: Option<&str>,
    depleted_group_key: &str,
    active_model: &str,
    quota_group_mode: &str,
    min_pct: i32,
    now_unix: i64,
) -> Vec<AutoSwitchCandidate> {
    rank_auto_switch_candidates_with_order(
        accounts,
        proxies,
        active_account_id,
        active_email,
        depleted_group_key,
        active_model,
        quota_group_mode,
        min_pct,
        0,
        &[],
        true,
        now_unix,
    )
}

/// 支持「常用账号编排队列 + 回退池 + 防乒乓阈值保护」的接力候选排序：
/// 1. 严格排除禁用号、未绑有效出口/送中出口号、403/TOS 封禁/需验证号、不支持当前模型的号与余量未高于有效下限的号；
/// 2. 有效下限 `max(min_pct, trigger_pct)`（严格大于），避免切过去立刻再次触发阈值造成乒乓循环；
/// 3. 若配置了 `preferred_order`：编排队列内的健康账号永远排在队列外账号前，并以当前账号为起点按环形顺位循环推进（如 A→B→C→A；B 用完即使 A 已恢复也优先切 C，C 之后才绕回 A）；
/// 4. 若 `fallback_to_pool = false` 且 `preferred_order` 非空，则严格仅在编排队列内选号；
/// 5. 池内回退账号仍沿用智能评分：优先消耗「已开启周倒计时」的账号 → PRO 优先 → 5h 余量降序 → 周余量降序 → 最久未使用优先。
#[allow(clippy::too_many_arguments)]
pub fn rank_auto_switch_candidates_with_order(
    accounts: &[AccountRecord],
    proxies: &[ProxyNode],
    active_account_id: Option<&str>,
    active_email: Option<&str>,
    depleted_group_key: &str,
    active_model: &str,
    quota_group_mode: &str,
    min_pct: i32,
    trigger_pct: i32,
    preferred_order: &[String],
    fallback_to_pool: bool,
    now_unix: i64,
) -> Vec<AutoSwitchCandidate> {
    rank_auto_switch_candidates_with_egress(
        accounts,
        proxies,
        active_account_id,
        active_email,
        depleted_group_key,
        active_model,
        quota_group_mode,
        min_pct,
        trigger_pct,
        preferred_order,
        fallback_to_pool,
        true,
        "",
        now_unix,
    )
}

/// 支持「账号代理出口总开关」的接力候选排序：当 `proxy_egress_enabled == false` 时不要求账号绑定代理节点。
#[allow(clippy::too_many_arguments)]
pub fn rank_auto_switch_candidates_with_egress(
    accounts: &[AccountRecord],
    proxies: &[ProxyNode],
    active_account_id: Option<&str>,
    active_email: Option<&str>,
    depleted_group_key: &str,
    active_model: &str,
    quota_group_mode: &str,
    min_pct: i32,
    trigger_pct: i32,
    preferred_order: &[String],
    fallback_to_pool: bool,
    proxy_egress_enabled: bool,
    default_local_hop: &str,
    now_unix: i64,
) -> Vec<AutoSwitchCandidate> {
    let mode = match quota_group_mode.trim().to_ascii_lowercase().as_str() {
        "active" => "active",
        "gemini" => "gemini",
        "claude" => "claude",
        _ => "any",
    };
    let resolved_active_group = resolve_model_quota_group(active_model);
    let normalized_depleted = if depleted_group_key.trim().eq_ignore_ascii_case("any") {
        ""
    } else {
        depleted_group_key.trim()
    };
    let target_group = match mode {
        "gemini" => "gemini",
        "claude" => "claude",
        "active" => {
            if normalized_depleted == "gemini" && resolved_active_group == "argon" {
                "gemini"
            } else if !resolved_active_group.is_empty() {
                resolved_active_group
            } else {
                normalized_depleted
            }
        }
        _ => normalized_depleted,
    };
    let effective_model = if (mode == "gemini" || mode == "claude") && resolved_active_group != mode
    {
        ""
    } else {
        active_model
    };
    // 候选余量必须严格高于触发阈值，防止切入后瞬间再次触发自动切号
    let effective_min_pct = min_pct.max(trigger_pct.clamp(0, 50)).clamp(0, 95);
    let min_fraction = (effective_min_pct as f64) / 100.0;

    let mut ordered_ids: Vec<&str> = Vec::new();
    let mut order_map: HashMap<&str, usize> = HashMap::new();
    for id in preferred_order {
        let trimmed = id.trim();
        if !trimmed.is_empty() && !order_map.contains_key(trimmed) {
            let idx = ordered_ids.len();
            ordered_ids.push(trimmed);
            order_map.insert(trimmed, idx);
        }
    }
    let order_len = ordered_ids.len();
    let has_queue = order_len > 0;
    let current_order_idx = active_account_id
        .and_then(|id| order_map.get(id).copied())
        .or_else(|| {
            active_email.and_then(|em| {
                accounts
                    .iter()
                    .find(|a| a.email.eq_ignore_ascii_case(em))
                    .and_then(|a| order_map.get(a.id.as_str()).copied())
            })
        });

    let mut ranked: Vec<(AutoSwitchCandidate, Option<usize>, u8, i64)> = Vec::new();

    for acc in accounts {
        if acc.disabled {
            continue;
        }
        if active_account_id.is_some_and(|id| id == acc.id) {
            continue;
        }
        if active_email.is_some_and(|em| em.eq_ignore_ascii_case(&acc.email)) {
            continue;
        }

        let order_idx = order_map.get(acc.id.as_str()).copied();
        let queue_position = order_idx.map(|idx| idx + 1);
        let cycle_rank = order_idx.map(|idx| {
            if let Some(cur_idx) = current_order_idx {
                // 环形顺位：以当前账号位置为起点顺时针推进 (cur+1 .. len-1, 0 .. cur-1)
                (idx + order_len - cur_idx) % order_len
            } else {
                idx
            }
        });
        if has_queue && !fallback_to_pool && queue_position.is_none() {
            continue;
        }

        // 开启账号代理出口时必须绑定启用且未送中的出口；关闭时统一走前置代理/直连
        let (proxy_id, proxy_name, proxy_port, egress_ip) = if proxy_egress_enabled {
            let Some(ref pid) = acc.bound_proxy_id else {
                continue;
            };
            let Some(proxy) = proxies.iter().find(|p| p.id == *pid) else {
                continue;
            };
            if !proxy.enabled || proxy.hk_redirected == Some(true) {
                continue;
            }
            (
                proxy.id.clone(),
                proxy.name.clone(),
                proxy.effective_port(),
                proxy.last_egress_ip.clone(),
            )
        } else {
            let hop = default_local_hop.trim();
            let label = if hop.is_empty() {
                "本机直连".to_string()
            } else {
                format!("前置代理 {hop}")
            };
            (String::new(), label, 0, None)
        };

        // 跳过明确异常号（含 403 / 需验证 / 2.37 IDE 不可用 / 地区受限 / TOS 封禁）
        if let Some(ref q) = acc.quota {
            if q.has_ide_issue() {
                continue;
            }
        }

        if !account_supports_group_and_model(acc, effective_model, target_group) {
            continue;
        }

        let (score_5h, score_weekly, active_weekly_ready) = match acc.quota.as_ref() {
            Some(q) if !q.quota_groups.is_empty() => {
                let matching_group: Option<&QuotaGroup> = if !target_group.is_empty() {
                    q.quota_groups.iter().find(|g| {
                        let bids = g
                            .buckets
                            .iter()
                            .map(|b| b.bucket_id.as_str())
                            .collect::<Vec<_>>()
                            .join(" ");
                        quota_group_key(&g.display_name, &bids) == target_group
                    })
                } else {
                    q.quota_groups.first()
                };

                let buckets: Vec<&QuotaBucket> = match matching_group {
                    Some(g) => g.buckets.iter().collect(),
                    None => q.quota_groups.iter().flat_map(|g| g.buckets.iter()).collect(),
                };

                let mut b5: Option<(f64, bool, Option<i64>)> = None;
                let mut bw: Option<(f64, bool, Option<i64>)> = None;
                for b in buckets {
                    let is_weekly = b.window.eq_ignore_ascii_case("weekly")
                        || b.bucket_id.to_ascii_lowercase().contains("weekly");
                    let eff = effective_bucket_fraction(b, q.fetched_at, now_unix);
                    if is_weekly {
                        if bw.map(|cur| eff.0 < cur.0).unwrap_or(true) {
                            bw = Some(eff);
                        }
                    } else if b5.map(|cur| eff.0 < cur.0).unwrap_or(true) {
                        b5 = Some(eff);
                    }
                }

                if let Some((f5, _, _)) = b5 {
                    if f5 <= min_fraction + 1e-6 {
                        continue;
                    }
                }
                if let Some((fw, _, _)) = bw {
                    if fw <= min_fraction + 1e-6 {
                        continue;
                    }
                }

                let s5 = b5.map(|x| x.0).or_else(|| bw.map(|x| x.0)).unwrap_or(0.5);
                let sw = bw.map(|x| x.0).unwrap_or(1.0);
                let awr = bw
                    .map(|(fw, is_reset, reset_ts)| {
                        reset_ts.is_some_and(|rt| rt > now_unix)
                            && !is_reset
                            && fw < 1.0
                            && fw >= 0.15
                            && s5 >= 0.15
                    })
                    .unwrap_or(false);
                (s5, sw, awr)
            }
            Some(q) if !q.models.is_empty() => {
                let min_model_pct = q.models.iter().map(|m| m.percentage).min().unwrap_or(50);
                let frac = (min_model_pct.clamp(0, 100) as f64) / 100.0;
                if frac <= min_fraction + 1e-6 {
                    continue;
                }
                (frac, 1.0, false)
            }
            // 未刷过额度的已绑出口正常号作为保底候选（排在已观测满血号之后）
            _ => (0.5, 0.5, false),
        };

        let tier_rank: u8 = match acc.tier_label() {
            "PRO" => 3,
            "ULTRA" => 2,
            "UNKNOWN" => 1,
            _ => 0,
        };
        let reason = if let Some(pos) = queue_position {
            format!(
                "编排 #{pos} · 5H {:.0}% / 周 {:.0}% · {}",
                score_5h * 100.0,
                score_weekly * 100.0,
                proxy_name
            )
        } else if active_weekly_ready {
            format!(
                "{}优先消耗已开启周倒计时（5H {:.0}% / 周 {:.0}%）",
                if has_queue { "池内回退 · " } else { "" },
                score_5h * 100.0,
                score_weekly * 100.0
            )
        } else {
            format!(
                "{}5H {:.0}% / 周 {:.0}% · {}",
                if has_queue { "池内回退 · " } else { "" },
                score_5h * 100.0,
                score_weekly * 100.0,
                proxy_name
            )
        };

        ranked.push((
            AutoSwitchCandidate {
                account_id: acc.id.clone(),
                email: acc.email.clone(),
                cli_alias: acc.cli_alias.clone(),
                tier: acc.tier_label().to_string(),
                proxy_id,
                proxy_name,
                proxy_port,
                egress_ip,
                score_5h,
                score_weekly,
                active_weekly_ready,
                queue_position,
                reason,
            },
            cycle_rank,
            tier_rank,
            acc.last_used_at.unwrap_or(0),
        ));
    }

    ranked.sort_by(|(a, cra, ta, lua), (b, crb, tb, lub)| {
        // 编排队列内账号永远优先于队列外回退号，队内以当前账号为起点按环形顺位循环排序
        match (cra, crb) {
            (Some(pa), Some(pb)) => pa.cmp(pb),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => b
                .active_weekly_ready
                .cmp(&a.active_weekly_ready)
                .then_with(|| tb.cmp(ta))
                .then_with(|| {
                    b.score_5h
                        .partial_cmp(&a.score_5h)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .then_with(|| {
                    b.score_weekly
                        .partial_cmp(&a.score_weekly)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .then_with(|| lua.cmp(lub)),
        }
    });

    ranked.into_iter().map(|(c, _, _, _)| c).collect()
}

/// 按规则检测实时观测到的分组里是否存在低于触发阈值的桶（`remaining_fraction <= trigger_pct / 100`）。
/// 返回 `(group_key, min_remaining_pct)`。
pub fn detect_triggered_group(
    groups: &[LiveQuotaGroup],
    active_model: Option<&str>,
    quota_group_mode: &str,
    trigger_pct: i32,
) -> Option<(String, i32)> {
    let mode = match quota_group_mode.trim().to_ascii_lowercase().as_str() {
        "active" => "active",
        "gemini" => "gemini",
        "claude" => "claude",
        _ => "any",
    };

    let target_filter: Option<String> = match mode {
        "gemini" => Some("gemini".to_string()),
        "claude" => Some("claude".to_string()),
        "active" => {
            let model = active_model.unwrap_or_default();
            let resolved = resolve_model_quota_group(model);
            if resolved.is_empty() {
                if groups.len() == 1 {
                    None
                } else {
                    return None;
                }
            } else {
                Some(resolved.to_string())
            }
        }
        _ => None,
    };

    let threshold = (trigger_pct.clamp(0, 50) as f64) / 100.0 + 1e-6;
    let mut worst: Option<(String, f64)> = None;

    for g in groups {
        if let Some(ref want) = target_filter {
            if g.key != *want {
                continue;
            }
        }
        for b in &g.buckets {
            if let Some(f) = b.remaining_fraction {
                let clamped = f.clamp(0.0, 1.0);
                if clamped <= threshold {
                    if worst.as_ref().map(|(_, cur)| clamped < *cur).unwrap_or(true) {
                        worst = Some((g.key.clone(), clamped));
                    }
                }
            }
        }
    }

    worst.map(|(k, frac)| (k, (frac * 100.0).round().clamp(0.0, 100.0) as i32))
}

/// 按规则检测实时观测到的分组里是否存在已耗尽桶（`remaining_fraction <= 0.0`）。
pub fn detect_depleted_group(
    groups: &[LiveQuotaGroup],
    active_model: Option<&str>,
    quota_group_mode: &str,
) -> Option<String> {
    detect_triggered_group(groups, active_model, quota_group_mode, 0).map(|(k, _)| k)
}

/// 按与 `rank_auto_switch_candidates_with_order` 完全一致的口径，检查某账号在给定模型提示下
/// 是否触达或低于止损线 `min_pct`（`<= min_pct`，自动忽略已过重置时间的过期旧窗口）。
/// 若触达止损线，返回 `Some(min_remaining_pct)`；否则返回 `None`。
pub fn account_breaches_quota_floor(
    acc: &AccountRecord,
    model_hint: Option<&str>,
    min_pct: i32,
    now_unix: i64,
) -> Option<i32> {
    if min_pct <= 0 {
        return None;
    }
    let min_fraction = (min_pct.clamp(0, 80) as f64) / 100.0;
    let q = acc.quota.as_ref()?;
    let target_group = model_hint
        .map(resolve_model_quota_group)
        .filter(|g| !g.is_empty())
        .unwrap_or("");

    if !q.quota_groups.is_empty() {
        let matching_group: Option<&QuotaGroup> = if !target_group.is_empty() {
            q.quota_groups.iter().find(|g| {
                let bids = g
                    .buckets
                    .iter()
                    .map(|b| b.bucket_id.as_str())
                    .collect::<Vec<_>>()
                    .join(" ");
                quota_group_key(&g.display_name, &bids) == target_group
            })
        } else {
            None
        };

        let buckets: Vec<&QuotaBucket> = match matching_group {
            Some(g) => g.buckets.iter().collect(),
            None => q.quota_groups.iter().flat_map(|g| g.buckets.iter()).collect(),
        };

        let mut worst: Option<f64> = None;
        for b in buckets {
            let (eff_frac, _, _) = effective_bucket_fraction(b, q.fetched_at, now_unix);
            if worst.map(|cur| eff_frac < cur).unwrap_or(true) {
                worst = Some(eff_frac);
            }
        }
        if let Some(frac) = worst {
            if frac <= min_fraction + 1e-6 {
                return Some((frac * 100.0).round().clamp(0.0, 100.0) as i32);
            }
        }
        return None;
    }

    if !q.models.is_empty() {
        let min_model_pct = q.models.iter().map(|m| m.percentage).min().unwrap_or(100);
        let frac = (min_model_pct.clamp(0, 100) as f64) / 100.0;
        if frac <= min_fraction + 1e-6 {
            return Some(min_model_pct.clamp(0, 100));
        }
    }
    None
}

// ---------- 本地只读 IDE 运行态探针（DevToolsActivePort CDP + language_server.log，零外网请求） ----------

/// 只读探测当前运行的 Antigravity 2.x 桌面端状态（通过 `DevToolsActivePort` 纯本地回环 + SQLite 权威活跃会话检测）。
pub async fn probe_running_ide_readonly(quota_group_mode: &str, trigger_pct: i32) -> IdeLiveProbe {
    let now = Utc::now().timestamp();
    let app_pids = crate::core::process::list_running_app_pids(SwitchTarget::Classic);
    if app_pids.is_empty() {
        return IdeLiveProbe {
            ide_running: false,
            observed_at: now,
            ..Default::default()
        };
    }

    let db_activity = crate::core::session_telemetry::detect_active_agent_activity();

    let mut probe = IdeLiveProbe {
        ide_running: true,
        is_turn_running: db_activity.active_count > 0,
        active_agent_count: db_activity.active_count,
        active_agent_titles: db_activity.titles,
        observed_at: now,
        ..Default::default()
    };

    if let Ok(user_dir) = desktop_user_data_dir(SwitchTarget::Classic) {
        // 1. 尝试本地回环 CDP 只读读取 React/Redux 状态（零外网请求）
        let port_file = user_dir.join("DevToolsActivePort");
        if let Ok(cdp_data) = probe_ide_via_cdp(&port_file).await {
            probe.cdp_connected = true;
            probe.email = cdp_data.email;
            probe.active_model = cdp_data.active_model;
            probe.is_turn_running = probe.is_turn_running || cdp_data.is_turn_running;
            if probe.is_turn_running && probe.active_agent_count == 0 {
                probe.active_agent_count = 1;
            }
            probe.quota_groups = cdp_data.quota_groups;
            if let Some((grp, rem_pct)) = detect_triggered_group(
                &probe.quota_groups,
                probe.active_model.as_deref(),
                quota_group_mode,
                trigger_pct,
            ) {
                probe.depleted_group = Some(grp);
                probe.trigger_remaining_pct = Some(rem_pct);
            }
            if probe.depleted_group.is_none() && cdp_data.ui_quota_exhausted {
                let fallback = probe
                    .active_model
                    .as_deref()
                    .map(resolve_model_quota_group)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("gemini")
                    .to_string();
                probe.depleted_group = Some(fallback);
                probe.trigger_remaining_pct = Some(0);
            }
        }

        // 2. 辅助检查 language_server.log 尾部是否出现近期配额耗尽错误
        let ls_log = user_dir.join("logs").join("language_server.log");
        probe.log_quota_error = check_recent_ls_log_quota_error(&ls_log);
    }

    probe
}

/// 将只读探测到的实时配额组同步回写到当前账号的本地缓存，让 UI 展示实时保持鲜活且零额外 API 请求。
pub fn merge_live_probe_into_account(acc: &mut AccountRecord, probe: &IdeLiveProbe) -> bool {
    if probe.quota_groups.is_empty() {
        return false;
    }
    let groups: Vec<QuotaGroup> = probe
        .quota_groups
        .iter()
        .map(|g| QuotaGroup {
            display_name: g.display_name.clone(),
            description: None,
            buckets: g
                .buckets
                .iter()
                .filter_map(|b| {
                    let frac = b.remaining_fraction?;
                    let reset_time = b
                        .reset_time_ms
                        .and_then(|ms| DateTime::from_timestamp_millis(ms))
                        .map(|dt| dt.to_rfc3339())
                        .unwrap_or_default();
                    Some(QuotaBucket {
                        bucket_id: b.bucket_id.clone(),
                        window: b.window.clone(),
                        remaining_fraction: frac.clamp(0.0, 1.0),
                        reset_time,
                        display_name: None,
                    })
                })
                .collect(),
        })
        .filter(|g| !g.buckets.is_empty())
        .collect();

    if groups.is_empty() {
        return false;
    }

    let snap = acc.quota.get_or_insert_with(Default::default);
    let mut merged_groups = groups;
    for pg in &mut merged_groups {
        if pg.description.is_none() {
            if let Some(old_desc) = snap
                .quota_groups
                .iter()
                .find(|og| og.display_name.eq_ignore_ascii_case(&pg.display_name))
                .and_then(|og| og.description.clone())
            {
                pg.description = Some(old_desc);
            }
        }
    }
    snap.quota_groups = merged_groups;
    snap.fetched_at = probe.observed_at;
    true
}

fn check_recent_ls_log_quota_error(log_path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(log_path) else {
        return false;
    };
    let Ok(modified) = meta.modified() else {
        return false;
    };
    if modified.elapsed().unwrap_or(Duration::from_secs(999)) > Duration::from_secs(90) {
        return false;
    }
    let Ok(bytes) = std::fs::read(log_path) else {
        return false;
    };
    let start = bytes.len().saturating_sub(8192);
    let tail = String::from_utf8_lossy(&bytes[start..]);
    tail.lines().rev().take(25).any(|line| {
        let lower = line.to_ascii_lowercase();
        lower.contains("resource_exhausted")
            || lower.contains("quota exceeded")
            || lower.contains("rate limit exceeded")
    })
}

#[derive(Default)]
struct CdpProbeData {
    email: Option<String>,
    active_model: Option<String>,
    is_turn_running: bool,
    quota_groups: Vec<LiveQuotaGroup>,
    ui_quota_exhausted: bool,
}

#[derive(Deserialize)]
struct CdpTarget {
    #[serde(rename = "type")]
    kind: Option<String>,
    url: Option<String>,
    #[serde(rename = "webSocketDebuggerUrl")]
    ws_url: Option<String>,
}

/// 纯只读前端状态提取脚本（不改动任何 DOM/Store，不发起任何网络请求）。
const CDP_READONLY_PROBE_EXPR: &str = r#"(() => {
  try {
    const out = { email: '', activeModel: '', isTurnRunning: false, quotaGroups: [], uiQuotaExhausted: false };
    const root = document.getElementById('root') || document.body;
    const fiberKey = root && Object.keys(root).find(k => k.startsWith('__reactContainer$') || k.startsWith('__reactFiber$'));
    const visited = new Set();
    let store = null;
    let selectedModel = '';
    const walk = (node, depth) => {
      if (!node || depth > 80 || visited.has(node)) return;
      visited.add(node);
      const mp = node.memoizedProps;
      if (mp && mp.value && typeof mp.value === 'object') {
        if (!store && mp.value.store && typeof mp.value.store.getState === 'function') {
          store = mp.value.store;
        }
        const cc = mp.value.cascadeContext;
        if (!selectedModel && cc && cc.state && cc.state.selectedModel && cc.state.selectedModel.label) {
          selectedModel = String(cc.state.selectedModel.label);
        }
      }
      if (node.child) walk(node.child, depth + 1);
      if (node.sibling) walk(node.sibling, depth + 1);
    };
    if (fiberKey) walk(root[fiberKey], 0);
    if (store) {
      const st = store.getState() || {};
      const us = st.userStatus || {};
      if (typeof us.email === 'string') out.email = us.email.trim();
      const rawGroups = us.quotaSummary?.groups || st.quota?.groups || st.userQuota?.groups || [];
      if (Array.isArray(rawGroups)) {
        for (const g of rawGroups) {
          if (!g || typeof g !== 'object') continue;
          const buckets = [];
          for (const b of (Array.isArray(g.buckets) ? g.buckets : [])) {
            if (!b || b.disabled === true) continue;
            const frac = (b.remaining && b.remaining.case === 'remainingFraction')
              ? b.remaining.value
              : b.remainingFraction;
            const rt = b.resetTime;
            const resetMs = rt && rt.seconds != null
              ? Number(rt.seconds) * 1000 + Math.floor((Number(rt.nanos) || 0) / 1e6)
              : (Number.isFinite(b.resetTimeMs) ? b.resetTimeMs : null);
            const bid = String(b.bucketId || '');
            buckets.push({
              bucket_id: bid,
              window: (b.window === 'weekly' || /weekly/i.test(bid)) ? 'weekly' : '5h',
              remaining_fraction: (typeof frac === 'number' && Number.isFinite(frac)) ? frac : null,
              reset_time_ms: resetMs
            });
          }
          if (buckets.length) {
            out.quotaGroups.push({
              display_name: String(g.displayName || ''),
              key: '',
              buckets
            });
          }
        }
      }
    }
    if (selectedModel) out.activeModel = selectedModel;
    // 检测是否有运行中的生成轮次（只读 DOM 按钮与状态属性）
    const stopBtn = document.querySelector('button[aria-label*="Stop" i], button[title*="Stop" i], button[data-testid*="stop" i]');
    if (stopBtn && stopBtn.offsetParent !== null && !stopBtn.disabled) {
      out.isTurnRunning = true;
    }
    const bodyText = (document.body?.innerText || '').slice(-4000).toLowerCase();
    if (bodyText.includes('quota exceeded') || bodyText.includes('model quota limit') || bodyText.includes('reached your usage limit')) {
      out.uiQuotaExhausted = true;
    }
    return JSON.stringify(out);
  } catch (e) {
    return JSON.stringify({ error: String(e) });
  }
})()"#;

async fn probe_ide_via_cdp(port_file: &Path) -> Result<CdpProbeData> {
    let raw = std::fs::read_to_string(port_file).context("读取 DevToolsActivePort 失败")?;
    let port_line = raw
        .lines()
        .next()
        .map(str::trim)
        .ok_or_else(|| anyhow!("DevToolsActivePort 为空"))?;
    let port: u16 = port_line.parse().context("解析 CDP 端口失败")?;
    if port == 0 {
        bail!("无效 CDP 端口 0");
    }

    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(1200))
        .build()?;
    let list_url = format!("http://127.0.0.1:{port}/json/list");
    let targets: Vec<CdpTarget> = client.get(&list_url).send().await?.json().await?;

    let hub_ws_urls: Vec<String> = targets
        .into_iter()
        .filter(|t| {
            let is_page = t.kind.as_deref() == Some("page");
            let url = t.url.as_deref().unwrap_or_default();
            let is_hub = (url.starts_with("https://127.0.0.1:")
                || url.starts_with("http://127.0.0.1:")
                || url.starts_with("https://localhost:")
                || url.starts_with("http://localhost:"))
                && !url.contains("devtools");
            is_page && is_hub && t.ws_url.is_some()
        })
        .filter_map(|t| t.ws_url)
        .collect();
    if hub_ws_urls.is_empty() {
        bail!("未找到 Antigravity Hub CDP 页面目标");
    }

    // 遍历全部打开的 Hub 窗口聚合活跃状态：只要任一窗口正在执行对话即判定 is_turn_running = true
    let mut primary_parsed: Option<serde_json::Value> = None;
    let mut any_turn_running = false;
    let mut any_ui_quota_exhausted = false;
    for ws_url in &hub_ws_urls {
        let Ok(val) =
            cdp_evaluate_once(ws_url, CDP_READONLY_PROBE_EXPR, Duration::from_millis(1800)).await
        else {
            continue;
        };
        let Ok(p) = serde_json::from_str::<serde_json::Value>(&val) else {
            continue;
        };
        if p["isTurnRunning"].as_bool().unwrap_or(false) {
            any_turn_running = true;
        }
        if p["uiQuotaExhausted"].as_bool().unwrap_or(false) {
            any_ui_quota_exhausted = true;
        }
        if primary_parsed.is_none() {
            primary_parsed = Some(p);
        }
    }
    let parsed = primary_parsed.ok_or_else(|| anyhow!("未能从任何 Antigravity Hub 页面读取 CDP 状态"))?;

    let email = parsed["email"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let active_model = parsed["activeModel"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let is_turn_running = any_turn_running;
    let ui_quota_exhausted = any_ui_quota_exhausted;

    let mut quota_groups = Vec::new();
    if let Some(arr) = parsed["quotaGroups"].as_array() {
        for item in arr {
            let display_name = item["display_name"].as_str().unwrap_or_default().to_string();
            let mut buckets = Vec::new();
            let mut bid_join = String::new();
            if let Some(bs) = item["buckets"].as_array() {
                for b in bs {
                    let bucket_id = b["bucket_id"].as_str().unwrap_or_default().to_string();
                    bid_join.push(' ');
                    bid_join.push_str(&bucket_id);
                    buckets.push(LiveQuotaBucket {
                        bucket_id,
                        window: b["window"].as_str().unwrap_or("5h").to_string(),
                        remaining_fraction: b["remaining_fraction"].as_f64(),
                        reset_time_ms: b["reset_time_ms"].as_i64(),
                    });
                }
            }
            if !buckets.is_empty() {
                let key = quota_group_key(&display_name, &bid_join);
                quota_groups.push(LiveQuotaGroup {
                    display_name,
                    key,
                    buckets,
                });
            }
        }
    }

    Ok(CdpProbeData {
        email,
        active_model,
        is_turn_running,
        quota_groups,
        ui_quota_exhausted,
    })
}

/// 零外部依赖最小 RFC 6455 本地回环 WebSocket 客户端，专用于发一次只读 `Runtime.evaluate`。
pub async fn cdp_evaluate_once(
    ws_url: &str,
    expression: &str,
    op_timeout: Duration,
) -> Result<String> {
    let parsed = Url::parse(ws_url)?;
    if parsed.scheme() != "ws" {
        bail!("仅支持本地明文 ws:// CDP 地址");
    }
    let host = parsed.host_str().unwrap_or("127.0.0.1");
    if host != "127.0.0.1" && host != "localhost" && host != "::1" && host != "[::1]" {
        bail!("安全拦截：拒绝连接非回环 CDP 主机 {host}");
    }
    let connect_host = if host == "localhost" { "127.0.0.1" } else { host.trim_matches(|c| c == '[' || c == ']') };
    let port = parsed.port().unwrap_or(80);
    let mut path_q = parsed.path().to_string();
    if let Some(q) = parsed.query() {
        path_q.push('?');
        path_q.push_str(q);
    }

    timeout(op_timeout, async move {
        let mut stream = TcpStream::connect((connect_host, port)).await?;
        let _ = stream.set_nodelay(true);

        let key_bytes: [u8; 16] = rand::random();
        let ws_key = STANDARD.encode(key_bytes);
        let req = format!(
            "GET {path_q} HTTP/1.1\r\n\
             Host: 127.0.0.1:{port}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: {ws_key}\r\n\
             Sec-WebSocket-Version: 13\r\n\r\n"
        );
        stream.write_all(req.as_bytes()).await?;

        // 读 HTTP 101 握手响应头（可能同时带首帧残余字节）
        let mut buf = Vec::with_capacity(1024);
        let mut tmp = [0u8; 512];
        let hdr_end = loop {
            let n = stream.read(&mut tmp).await?;
            if n == 0 {
                bail!("CDP WebSocket 握手提前断开");
            }
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
            if buf.len() > 16 * 1024 {
                bail!("CDP 握手响应头过大");
            }
        };
        let hdr_str = String::from_utf8_lossy(&buf[..hdr_end]);
        if !hdr_str.lines().next().unwrap_or_default().contains("101") {
            bail!("CDP WebSocket 升级失败: {}", hdr_str.lines().next().unwrap_or_default());
        }
        let mut pending = buf[hdr_end..].to_vec();

        // 发送 Runtime.evaluate 请求帧（客户端发帧必须带 4 字节 mask）
        let payload = serde_json::json!({
            "id": 1,
            "method": "Runtime.evaluate",
            "params": {
                "expression": expression,
                "returnByValue": true,
                "awaitPromise": false
            }
        })
        .to_string();
        ws_write_client_text(&mut stream, payload.as_bytes()).await?;

        // 循环接收文本帧，直到收到 id == 1 的回复
        let mut assembled = Vec::new();
        loop {
            let (opcode, fin, frame_payload) = ws_read_frame(&mut stream, &mut pending).await?;
            match opcode {
                0x1 | 0x0 => {
                    assembled.extend_from_slice(&frame_payload);
                    if fin {
                        let txt = String::from_utf8_lossy(&assembled).to_string();
                        assembled.clear();
                        if let Ok(msg) = serde_json::from_str::<serde_json::Value>(&txt) {
                            if msg["id"].as_i64() == Some(1) {
                                if let Some(v) = msg["result"]["result"]["value"].as_str() {
                                    return Ok(v.to_string());
                                }
                                bail!("CDP Runtime.evaluate 返回异常: {txt}");
                            }
                        }
                    }
                }
                0x8 => bail!("CDP 服务端关闭连接"),
                0x9 => {
                    // Ping -> Pong
                    ws_write_client_pong(&mut stream, &frame_payload).await?;
                }
                _ => {}
            }
        }
    })
    .await
    .map_err(|_| anyhow!("本地 CDP 读取超时"))?
}

async fn ws_write_client_frame(stream: &mut TcpStream, opcode: u8, payload: &[u8]) -> Result<()> {
    let mask: [u8; 4] = rand::random();
    let mut header = Vec::with_capacity(14);
    header.push(0x80 | (opcode & 0x0F));
    let len = payload.len();
    if len <= 125 {
        header.push(0x80 | (len as u8));
    } else if len <= 65535 {
        header.push(0x80 | 126);
        header.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        header.push(0x80 | 127);
        header.extend_from_slice(&(len as u64).to_be_bytes());
    }
    header.extend_from_slice(&mask);
    stream.write_all(&header).await?;
    let masked: Vec<u8> = payload
        .iter()
        .enumerate()
        .map(|(i, b)| b ^ mask[i & 3])
        .collect();
    stream.write_all(&masked).await?;
    Ok(())
}

async fn ws_write_client_text(stream: &mut TcpStream, payload: &[u8]) -> Result<()> {
    ws_write_client_frame(stream, 0x1, payload).await
}

async fn ws_write_client_pong(stream: &mut TcpStream, payload: &[u8]) -> Result<()> {
    ws_write_client_frame(stream, 0xA, payload).await
}

async fn read_exact_buffered(
    stream: &mut TcpStream,
    pending: &mut Vec<u8>,
    n: usize,
) -> Result<Vec<u8>> {
    while pending.len() < n {
        let mut tmp = [0u8; 2048];
        let got = stream.read(&mut tmp).await?;
        if got == 0 {
            bail!("CDP WebSocket EOF");
        }
        pending.extend_from_slice(&tmp[..got]);
    }
    let out = pending.drain(..n).collect();
    Ok(out)
}

async fn ws_read_frame(
    stream: &mut TcpStream,
    pending: &mut Vec<u8>,
) -> Result<(u8, bool, Vec<u8>)> {
    let hdr = read_exact_buffered(stream, pending, 2).await?;
    let fin = (hdr[0] & 0x80) != 0;
    let opcode = hdr[0] & 0x0F;
    let masked = (hdr[1] & 0x80) != 0;
    let len_code = hdr[1] & 0x7F;
    let payload_len: usize = match len_code {
        0..=125 => len_code as usize,
        126 => {
            let ext = read_exact_buffered(stream, pending, 2).await?;
            u16::from_be_bytes([ext[0], ext[1]]) as usize
        }
        127 => {
            let ext = read_exact_buffered(stream, pending, 8).await?;
            let v = u64::from_be_bytes([
                ext[0], ext[1], ext[2], ext[3], ext[4], ext[5], ext[6], ext[7],
            ]);
            if v > 4 * 1024 * 1024 {
                bail!("CDP WebSocket 帧过大 ({v})");
            }
            v as usize
        }
        _ => unreachable!(),
    };
    let mask_key = if masked {
        Some(read_exact_buffered(stream, pending, 4).await?)
    } else {
        None
    };
    let mut payload = read_exact_buffered(stream, pending, payload_len).await?;
    if let Some(mk) = mask_key {
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= mk[i & 3];
        }
    }
    Ok((opcode, fin, payload))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::models::{BridgeMode, DeviceProfile, OAuthToken, QuotaSnapshot};

    fn make_proxy(id: &str, name: &str, port: u16, enabled: bool, hk: Option<bool>) -> ProxyNode {
        ProxyNode {
            id: id.into(),
            name: name.into(),
            local_port: port,
            upstream_url: "socks5://127.0.0.1:1080".into(),
            local_hop: None,
            prefer_ipv6_local_dns: false,
            nature: "US".into(),
            enabled,
            bridge_mode: BridgeMode::Managed,
            external_port: None,
            country_code: Some("US".into()),
            isp: None,
            external_relay: None,
            source: "manual".into(),
            last_egress_ip: Some("1.2.3.4".into()),
            last_latency_ms: Some(50),
            hk_redirected: hk,
            last_checked_at: None,
            last_error: None,
            notes: String::new(),
        }
    }

    fn make_acc(
        id: &str,
        email: &str,
        tier: &str,
        proxy_id: Option<&str>,
        f5: f64,
        fw: f64,
        weekly_reset_offset_secs: i64,
        now: i64,
    ) -> AccountRecord {
        let reset_ts = DateTime::from_timestamp(now + weekly_reset_offset_secs, 0)
            .unwrap()
            .to_rfc3339();
        AccountRecord {
            id: id.into(),
            email: email.into(),
            name: None,
            token: OAuthToken::default(),
            bound_proxy_id: proxy_id.map(Into::into),
            browser_profile_dir: None,
            device_profile: DeviceProfile::generate(),
            quota: Some(QuotaSnapshot {
                subscription_tier: Some(tier.into()),
                quota_groups: vec![QuotaGroup {
                    display_name: "Gemini".into(),
                    description: None,
                    buckets: vec![
                        QuotaBucket {
                            bucket_id: "gemini-5h".into(),
                            window: "5h".into(),
                            remaining_fraction: f5,
                            reset_time: DateTime::from_timestamp(now + 3600, 0)
                                .unwrap()
                                .to_rfc3339(),
                            display_name: None,
                        },
                        QuotaBucket {
                            bucket_id: "gemini-weekly".into(),
                            window: "weekly".into(),
                            remaining_fraction: fw,
                            reset_time: reset_ts,
                            display_name: None,
                        },
                    ],
                }],
                fetched_at: now - 60,
                ..Default::default()
            }),
            disabled: false,
            disabled_reason: None,
            created_at: now - 1000,
            last_used_at: None,
            notes: String::new(),
            cli_alias: String::new(),
            starred: false,
        }
    }

    #[test]
    fn ranking_prefers_active_weekly_before_fresh_and_skips_hk_or_free() {
        let now = 1_800_000_000i64;
        let proxies = vec![
            make_proxy("p_ok", "us-clean", 10901, true, Some(false)),
            make_proxy("p_hk", "hk-bad", 10902, true, Some(true)),
        ];
        let accounts = vec![
            // 当前活跃号，应跳过
            make_acc("a0", "cur@gmail.com", "PRO", Some("p_ok"), 0.0, 0.4, 86400, now),
            // 全新未开封 100% 周额度号
            make_acc("a_fresh", "fresh@gmail.com", "PRO", Some("p_ok"), 1.0, 1.0, 604800, now),
            // 周倒计时已开启且剩余 60% 的号（应排第一！）
            make_acc("a_ticking", "ticking@gmail.com", "PRO", Some("p_ok"), 0.8, 0.6, 200000, now),
            // 绑定送中出口，应排除
            make_acc("a_hk", "hk@gmail.com", "PRO", Some("p_hk"), 0.9, 0.7, 200000, now),
            // Free 号在 gemini-4-neon 下应排除
            make_acc("a_free", "free@gmail.com", "FREE", Some("p_ok"), 1.0, 1.0, 200000, now),
            // 已耗尽 5h 号（<= 5%），应排除
            make_acc("a_empty", "empty@gmail.com", "PRO", Some("p_ok"), 0.02, 0.8, 200000, now),
            // 2.37 IDE 不可用号（地区受限），即使 is_forbidden=false 也应排除
            {
                let mut a = make_acc("a_loc", "loc@gmail.com", "PRO", Some("p_ok"), 0.9, 0.8, 200000, now);
                if let Some(ref mut q) = a.quota {
                    q.ide_ineligible = true;
                    q.ineligible_reason_code = Some("UNSUPPORTED_LOCATION".into());
                }
                a
            },
        ];

        let ranked = rank_auto_switch_candidates(
            &accounts,
            &proxies,
            Some("a0"),
            Some("cur@gmail.com"),
            "gemini",
            "Gemini 4 Neon",
            "active",
            5,
            now,
        );
        let emails: Vec<&str> = ranked.iter().map(|c| c.email.as_str()).collect();
        assert_eq!(emails, vec!["ticking@gmail.com", "fresh@gmail.com"]);
        assert!(ranked[0].active_weekly_ready);
        assert!(!ranked[1].active_weekly_ready);
    }

    #[test]
    fn expired_reset_bucket_recovers_locally_without_network() {
        let now = 1_800_000_000i64;
        let proxies = vec![make_proxy("p_ok", "us-clean", 10901, true, Some(false))];
        // 5h 桶上次抓取时 0%，但 reset_time 已早于 now（已重置）
        let mut acc = make_acc("a1", "recovered@gmail.com", "PRO", Some("p_ok"), 0.0, 0.5, 86400, now);
        acc.quota.as_mut().unwrap().fetched_at = now - 7200;
        acc.quota.as_mut().unwrap().quota_groups[0].buckets[0].reset_time =
            DateTime::from_timestamp(now - 300, 0).unwrap().to_rfc3339();

        let ranked = rank_auto_switch_candidates(
            &[acc],
            &proxies,
            None,
            None,
            "gemini",
            "",
            "any",
            5,
            now,
        );
        assert_eq!(ranked.len(), 1);
        assert!((ranked[0].score_5h - 1.0).abs() < 1e-6);
    }

    #[tokio::test]
    async fn cdp_websocket_minimal_client_roundtrip() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf).await.unwrap();
            let resp = "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: dummy\r\n\r\n";
            s.write_all(resp.as_bytes()).await.unwrap();
            let mut pending = Vec::new();
            let (op, fin, req) = ws_read_frame(&mut s, &mut pending).await.unwrap();
            assert_eq!(op, 0x1);
            assert!(fin);
            let req_json: serde_json::Value = serde_json::from_slice(&req).unwrap();
            assert_eq!(req_json["id"].as_i64(), Some(1));
            // 服务端回未加 mask 的文本帧
            let reply = serde_json::json!({
                "id": 1,
                "result": { "result": { "type": "string", "value": "{\"email\":\"ok@gmail.com\"}" } }
            })
            .to_string();
            let b = reply.as_bytes();
            let mut frame = vec![0x81];
            frame.push(b.len() as u8);
            frame.extend_from_slice(b);
            s.write_all(&frame).await.unwrap();
        });

        let val = cdp_evaluate_once(
            &format!("ws://127.0.0.1:{port}/devtools/page/1"),
            "1+1",
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        assert_eq!(val, r#"{"email":"ok@gmail.com"}"#);
        server.await.unwrap();
    }

    #[test]
    fn preferred_order_priority_fallback_and_anti_pingpong_threshold() {
        let now = 1_800_000_000i64;
        let proxies = vec![make_proxy("p_ok", "us-clean", 10901, true, Some(false))];
        let mut a1 = make_acc("a1", "first@gmail.com", "PRO", Some("p_ok"), 0.50, 0.80, 200000, now);
        a1.cli_alias = "a".into();
        let mut a2 = make_acc("a2", "second@gmail.com", "PRO", Some("p_ok"), 0.14, 0.90, 200000, now);
        a2.cli_alias = "b".into();
        let a_pool = make_acc("a_pool", "pool@gmail.com", "PRO", Some("p_ok"), 1.0, 0.70, 200000, now);
        let accounts = vec![a1, a2, a_pool];

        // 编排顺序 [a2, a1]，触发阈值 15%：a2 (14%) 应被防乒乓规则跳过，选中编排 #2 的 a1（仍排在未入队的 a_pool 之前）
        let order = vec!["a2".to_string(), "a1".to_string()];
        let ranked = rank_auto_switch_candidates_with_order(
            &accounts,
            &proxies,
            None,
            None,
            "gemini",
            "",
            "any",
            5,
            15,
            &order,
            true,
            now,
        );
        let ids: Vec<&str> = ranked.iter().map(|c| c.account_id.as_str()).collect();
        assert_eq!(ids, vec!["a1", "a_pool"]);
        assert_eq!(ranked[0].queue_position, Some(2));
        assert_eq!(ranked[0].cli_alias, "a");
        assert_eq!(ranked[1].queue_position, None);

        // 严格仅限编排队列（fallback_to_pool = false）：绝不出现 a_pool
        let strict = rank_auto_switch_candidates_with_order(
            &accounts,
            &proxies,
            None,
            None,
            "gemini",
            "",
            "any",
            5,
            15,
            &order,
            false,
            now,
        );
        let strict_ids: Vec<&str> = strict.iter().map(|c| c.account_id.as_str()).collect();
        assert_eq!(strict_ids, vec!["a1"]);
    }

    #[test]
    fn preferred_order_cycles_round_robin_without_bouncing_back_to_recovered_head() {
        let now = 1_800_000_000i64;
        let proxies = vec![make_proxy("p_ok", "us-clean", 10901, true, Some(false))];
        let a = make_acc("a", "a@gmail.com", "PRO", Some("p_ok"), 1.0, 0.90, 200000, now);
        let b = make_acc("b", "b@gmail.com", "PRO", Some("p_ok"), 1.0, 0.90, 200000, now);
        let c = make_acc("c", "c@gmail.com", "PRO", Some("p_ok"), 1.0, 0.90, 200000, now);
        let d = make_acc("d", "d@gmail.com", "PRO", Some("p_ok"), 1.0, 0.90, 200000, now);
        let accounts = vec![a, b, c, d];
        let order = vec![
            "a".to_string(),
            "b".to_string(),
            "c".to_string(),
            "d".to_string(),
        ];

        // 1) 当前在 a -> 下一顺位顺序应为 b, c, d
        let from_a = rank_auto_switch_candidates_with_order(
            &accounts,
            &proxies,
            Some("a"),
            Some("a@gmail.com"),
            "gemini",
            "",
            "any",
            5,
            10,
            &order,
            false,
            now,
        );
        let ids_a: Vec<&str> = from_a.iter().map(|x| x.account_id.as_str()).collect();
        assert_eq!(ids_a, vec!["b", "c", "d"]);

        // 2) 当前在 b，即使 a 已恢复 100%，也必须先切 c -> d -> 最后才绕回 a
        let from_b = rank_auto_switch_candidates_with_order(
            &accounts,
            &proxies,
            Some("b"),
            Some("b@gmail.com"),
            "gemini",
            "",
            "any",
            5,
            10,
            &order,
            false,
            now,
        );
        let ids_b: Vec<&str> = from_b.iter().map(|x| x.account_id.as_str()).collect();
        assert_eq!(ids_b, vec!["c", "d", "a"]);
        assert_eq!(from_b[0].queue_position, Some(3));

        // 3) 仅传 active_email 时同样正确识别当前位置（当前在 c -> d, a, b）
        let from_c_by_email = rank_auto_switch_candidates_with_order(
            &accounts,
            &proxies,
            None,
            Some("c@gmail.com"),
            "gemini",
            "",
            "any",
            5,
            10,
            &order,
            false,
            now,
        );
        let ids_c: Vec<&str> = from_c_by_email.iter().map(|x| x.account_id.as_str()).collect();
        assert_eq!(ids_c, vec!["d", "a", "b"]);

        // 4) 当前在队尾 d -> 正常一圈绕回 a, b, c
        let from_d = rank_auto_switch_candidates_with_order(
            &accounts,
            &proxies,
            Some("d"),
            Some("d@gmail.com"),
            "gemini",
            "",
            "any",
            5,
            10,
            &order,
            false,
            now,
        );
        let ids_d: Vec<&str> = from_d.iter().map(|x| x.account_id.as_str()).collect();
        assert_eq!(ids_d, vec!["a", "b", "c"]);
    }

    #[test]
    fn detect_triggered_group_respects_custom_threshold() {
        let groups = vec![
            LiveQuotaGroup {
                display_name: "Gemini".into(),
                key: "gemini".into(),
                buckets: vec![LiveQuotaBucket {
                    bucket_id: "gemini_5h".into(),
                    window: "5h".into(),
                    remaining_fraction: Some(0.12),
                    reset_time_ms: None,
                }],
            },
            LiveQuotaGroup {
                display_name: "Claude".into(),
                key: "claude".into(),
                buckets: vec![LiveQuotaBucket {
                    bucket_id: "claude_5h".into(),
                    window: "5h".into(),
                    remaining_fraction: Some(0.85),
                    reset_time_ms: None,
                }],
            },
        ];

        assert_eq!(detect_triggered_group(&groups, None, "any", 0), None);
        assert_eq!(detect_triggered_group(&groups, None, "any", 10), None);
        assert_eq!(
            detect_triggered_group(&groups, None, "any", 15),
            Some(("gemini".into(), 12))
        );
        assert_eq!(detect_triggered_group(&groups, None, "claude", 20), None);
    }

    #[test]
    fn pro_account_with_partial_quota_groups_remains_eligible_for_gemini() {
        let now = 1_800_000_000i64;
        let proxies = vec![make_proxy("p_ok", "us-node-1", 10935, true, Some(false))];
        let mut acc = make_acc("a_partial", "partial@example.com", "PRO", Some("p_ok"), 1.0, 1.0, 200000, now);
        // 模拟轻量控制面刷新仅缓存了 Claude 组、暂缺 Gemini 组的满血 PRO 号
        acc.quota.as_mut().unwrap().quota_groups[0].display_name = "Claude and GPT models".into();
        acc.quota.as_mut().unwrap().quota_groups[0].buckets[0].bucket_id = "3p-5h".into();
        acc.quota.as_mut().unwrap().quota_groups[0].buckets[1].bucket_id = "3p-weekly".into();

        let ranked = rank_auto_switch_candidates_with_order(
            &[acc],
            &proxies,
            None,
            None,
            "gemini",
            "Gemini 4 Neon",
            "any",
            5,
            15,
            &["a_partial".to_string()],
            true,
            now,
        );
        assert_eq!(ranked.len(), 1);
        assert_eq!(ranked[0].account_id, "a_partial");
        assert_eq!(ranked[0].queue_position, Some(1));
    }
}
