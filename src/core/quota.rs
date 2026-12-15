use std::collections::{HashMap, HashSet};

use anyhow::{Result, anyhow, bail};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::bridge::probe::{ProxyTarget, build_http_client_for_target};
use crate::core::models::{
    AccountRecord, AppSettings, ModelQuota, ProxyNode, QuotaBucket, QuotaGroup, QuotaSnapshot,
};

const LOAD_CODE_ASSIST_ENDPOINTS: &[&str] = &[
    "https://daily-cloudcode-pa.googleapis.com/v1internal:loadCodeAssist",
    "https://daily-cloudcode-pa.sandbox.googleapis.com/v1internal:loadCodeAssist",
    "https://cloudcode-pa.googleapis.com/v1internal:loadCodeAssist",
];

// 严格禁用旧 Prod 端点：Prod 与 Daily 配额口径存在跳变
const FETCH_MODELS_ENDPOINTS: &[&str] = &[
    "https://daily-cloudcode-pa.googleapis.com/v1internal:fetchAvailableModels",
    "https://daily-cloudcode-pa.sandbox.googleapis.com/v1internal:fetchAvailableModels",
];

const QUOTA_SUMMARY_ENDPOINTS: &[&str] = &[
    "https://daily-cloudcode-pa.googleapis.com/v1internal:retrieveUserQuotaSummary",
    "https://daily-cloudcode-pa.sandbox.googleapis.com/v1internal:retrieveUserQuotaSummary",
];

const BAN_PROBE_ENDPOINTS: &[&str] = &[
    "https://daily-cloudcode-pa.googleapis.com/v1internal:generateContent",
    "https://cloudcode-pa.googleapis.com/v1internal:generateContent",
];

#[derive(Debug, Deserialize)]
struct LoadProjectResp {
    #[serde(rename = "cloudaicompanionProject")]
    project_id: Option<String>,
    #[serde(rename = "currentTier")]
    current_tier: Option<TierObj>,
    #[serde(rename = "paidTier")]
    paid_tier: Option<TierObj>,
    #[serde(rename = "allowedTiers")]
    allowed_tiers: Option<Vec<TierObj>>,
    #[serde(rename = "ineligibleTiers", default)]
    ineligible_tiers: Vec<IneligibleTierObj>,
}

#[derive(Debug, Deserialize)]
struct TierObj {
    #[serde(rename = "isDefault")]
    is_default: Option<bool>,
    id: Option<String>,
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct IneligibleTierObj {
    #[serde(rename = "tierId")]
    tier_id: Option<String>,
    #[serde(rename = "reasonCode")]
    reason_code: Option<String>,
    #[serde(rename = "reasonMessage")]
    reason_message: Option<String>,
    #[serde(rename = "validationErrorMessage")]
    validation_error_message: Option<String>,
    #[serde(rename = "validationUrl")]
    validation_url: Option<String>,
}

/// `v1internal:loadCodeAssist` + 数据面验封探针的结构化解析结果（对齐 Antigravity 2.37+ 与 Antigravity Tools）。
#[derive(Clone, Debug, Default)]
pub struct LoadCodeAssistOutcome {
    pub fetched: bool,
    pub project_id: Option<String>,
    pub subscription_tier: Option<String>,
    pub raw_tier: Option<String>,
    pub ide_ineligible: bool,
    pub validation_required: bool,
    pub reason_code: Option<String>,
    pub reason_message: Option<String>,
    pub validation_url: Option<String>,
    pub forbidden_body: Option<String>,
    pub ban_probe_status: Option<String>,
    pub ban_probe_at: Option<i64>,
}

/// 上游封禁证据（对齐 Antigravity Tools `AccountBanInfo`）。
///
/// 控制面端点（`loadCodeAssist` / `fetchAvailableModels` / `retrieveUserQuotaSummary`）
/// 对被 TOS 封禁的账号仍返回 200；只有数据面推理端点（`v1internal:generateContent`）
/// 会在鉴权层返回 `403 PERMISSION_DENIED` + `TOS_VIOLATION`。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountBanInfo {
    pub code: String,
    pub message: String,
    pub appeal_url: Option<String>,
    pub raw_body: String,
}

/// 从 403 响应体中识别高置信账号级 TOS 封禁证据（100% 对齐 Antigravity Tools `AccountBanInfo::classify_text`）。
pub fn classify_ban_403(body: &str) -> Option<AccountBanInfo> {
    let lower = body.to_ascii_lowercase();

    const BAN_REASON_CODES: [&str; 8] = [
        "tos_violation",
        "terms_of_service_violation",
        "policy_violation",
        "abuse_detected",
        "account_suspended",
        "account_banned",
        "user_disabled",
        "account_disabled",
    ];
    const BAN_PHRASES: [&str; 6] = [
        "violation of terms of service",
        "violation of the terms of service",
        "service has been disabled in this account",
        "account has been suspended",
        "account is suspended",
        "account has been disabled",
    ];

    let matched_code = BAN_REASON_CODES
        .iter()
        .find(|code| lower.contains(**code))
        .map(|code| code.to_ascii_uppercase());
    let has_phrase = BAN_PHRASES.iter().any(|phrase| lower.contains(*phrase));

    if matched_code.is_none() && !has_phrase {
        return None;
    }

    let mut message: Option<String> = None;
    let mut code = matched_code;
    let mut appeal_url: Option<String> = None;

    if let Ok(parsed) = serde_json::from_str::<Value>(body) {
        let err = parsed.get("error").unwrap_or(&parsed);
        if let Some(m) = err
            .get("message")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            message = Some(m.to_string());
        }
        if let Some(details) = err.get("details").and_then(|v| v.as_array()) {
            for detail in details {
                if let Some(reason) = detail
                    .get("reason")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let lr = reason.to_ascii_lowercase();
                    if [
                        "violation",
                        "suspend",
                        "account_disabled",
                        "user_disabled",
                        "ban",
                    ]
                    .iter()
                    .any(|marker| lr.contains(marker))
                    {
                        code = Some(reason.to_string());
                    }
                }
                if appeal_url.is_none() {
                    if let Some(u) = detail
                        .get("metadata")
                        .and_then(|m| m.get("appeal_url"))
                        .and_then(|v| v.as_str())
                    {
                        appeal_url = Some(u.replace("\\u0026", "&"));
                    }
                }
            }
        }
    }

    if appeal_url.is_none() {
        appeal_url = extract_action_url(body);
    }

    let fallback_msg = body
        .trim()
        .strip_prefix("Forbidden (403): ")
        .unwrap_or_else(|| body.trim());
    let final_msg = message.unwrap_or_else(|| {
        if fallback_msg.is_empty() {
            "This service has been disabled in this account for violation of Terms of Service."
                .to_string()
        } else {
            fallback_msg.chars().take(400).collect()
        }
    });

    Some(AccountBanInfo {
        code: code.unwrap_or_else(|| "TOS_VIOLATION".to_string()),
        message: final_msg,
        appeal_url,
        raw_body: body.to_string(),
    })
}

#[derive(Default)]
struct QuotaSummaryOutcome {
    groups: Vec<QuotaGroup>,
    is_forbidden: bool,
    validation_required: bool,
    reason_code: Option<String>,
    reason_message: Option<String>,
    validation_url: Option<String>,
    raw_error: Option<String>,
}

#[derive(Debug, Deserialize)]
struct FetchModelsResp {
    #[serde(default)]
    models: HashMap<String, RawModelInfo>,
    #[serde(rename = "agentModelSorts", default)]
    agent_model_sorts: Vec<AgentModelSort>,
    #[serde(rename = "clientModelSorts", default)]
    client_model_sorts: Vec<AgentModelSort>,
    #[serde(rename = "imageGenerationModelIds", default)]
    image_generation_model_ids: Vec<String>,
    #[serde(rename = "tieredModelIds", default)]
    tiered_model_ids: Option<HashMap<String, Vec<String>>>,
}

#[derive(Debug, Deserialize)]
struct AgentModelSort {
    #[serde(default)]
    groups: Vec<AgentModelSortGroup>,
}

#[derive(Debug, Deserialize)]
struct AgentModelSortGroup {
    #[serde(rename = "modelIds", default)]
    model_ids: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct RawModelInfo {
    #[serde(rename = "displayName")]
    display_name: Option<String>,
    #[serde(default)]
    disabled: Option<bool>,
    #[serde(rename = "quotaInfo")]
    quota_info: Option<RawQuotaInfo>,
}

#[derive(Debug, Deserialize)]
struct RawQuotaInfo {
    #[serde(rename = "remainingFraction")]
    remaining_fraction: Option<f64>,
    #[serde(rename = "resetTime")]
    reset_time: Option<String>,
}

#[derive(Debug, Deserialize)]
struct QuotaSummaryResp {
    #[serde(default)]
    groups: Vec<RawSummaryGroup>,
}

#[derive(Debug, Deserialize)]
struct RawSummaryGroup {
    #[serde(rename = "displayName")]
    display_name: Option<String>,
    description: Option<String>,
    #[serde(default)]
    buckets: Vec<RawSummaryBucket>,
}

#[derive(Debug, Deserialize)]
struct RawSummaryBucket {
    #[serde(rename = "bucketId")]
    bucket_id: Option<String>,
    window: Option<String>,
    #[serde(rename = "remainingFraction")]
    remaining_fraction: Option<f64>,
    #[serde(rename = "resetTime")]
    reset_time: Option<String>,
    #[serde(rename = "displayName")]
    display_name: Option<String>,
}

pub fn normalize_subscription_tier(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.contains("ultra") {
        "ULTRA".to_string()
    } else if lower.contains("pro") {
        "PRO".to_string()
    } else {
        "FREE".to_string()
    }
}

/// 从错误体中提取 validation_url / appeal_url（兼容转义 `&`）。
pub fn extract_action_url(body: &str) -> Option<String> {
    if let Ok(parsed) = serde_json::from_str::<Value>(body) {
        if let Some(details) = parsed
            .get("error")
            .and_then(|e| e.get("details"))
            .and_then(|d| d.as_array())
        {
            for item in details {
                if let Some(u) = item
                    .get("metadata")
                    .and_then(|m| m.get("validation_url").or_else(|| m.get("appeal_url")))
                    .and_then(|v| v.as_str())
                {
                    return Some(u.replace("\\u0026", "&"));
                }
                if let Some(u) = item
                    .get("links")
                    .and_then(|l| l.as_array())
                    .and_then(|arr| arr.first())
                    .and_then(|x| x.get("url"))
                    .and_then(|v| v.as_str())
                {
                    return Some(u.replace("\\u0026", "&"));
                }
            }
        }
    }
    None
}

/// 从错误体中提取 `(validation_required, reason_code, reason_message, validation_url)`。
/// 严格遵循 Antigravity Tools `banned > validation` 优先级：若命中高置信 TOS 封禁，绝不误判为临时验证挑战。
fn parse_forbidden_error(body: &str) -> (bool, Option<String>, Option<String>, Option<String>) {
    if let Some(ban) = classify_ban_403(body) {
        return (
            false,
            Some(ban.code),
            Some(ban.message),
            ban.appeal_url,
        );
    }
    let lower = body.to_ascii_lowercase();
    let mut reason_code = None;
    let mut reason_message = None;
    if let Ok(parsed) = serde_json::from_str::<Value>(body) {
        if let Some(err) = parsed.get("error") {
            reason_message = err
                .get("message")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            if let Some(details) = err.get("details").and_then(|d| d.as_array()) {
                for item in details {
                    if let Some(r) = item
                        .get("reason")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        reason_code = Some(r.to_string());
                        break;
                    }
                }
            }
            if reason_code.is_none() {
                reason_code = err
                    .get("status")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned);
            }
        }
    }
    let validation_url = extract_action_url(body);
    let is_validation = reason_code
        .as_deref()
        .is_some_and(|c| c.eq_ignore_ascii_case("VALIDATION_REQUIRED"))
        || validation_url.is_some()
        || lower.contains("validation_required")
        || lower.contains("verify your account")
        || lower.contains("validation_url")
        || lower.contains("further action is required");
    (is_validation, reason_code, reason_message, validation_url)
}

fn parse_load_code_assist_resp(data: LoadProjectResp) -> LoadCodeAssistOutcome {
    let raw_tier = data
        .paid_tier
        .as_ref()
        .and_then(|t| t.id.clone().or_else(|| t.name.clone()))
        .or_else(|| {
            data.current_tier
                .as_ref()
                .and_then(|t| t.id.clone().or_else(|| t.name.clone()))
        })
        .or_else(|| {
            data.allowed_tiers.as_ref().and_then(|list| {
                list.iter()
                    .find(|t| t.id.as_deref() == Some("free-tier") || t.is_default == Some(true))
                    .and_then(|t| t.id.clone().or_else(|| t.name.clone()))
            })
        })
        .unwrap_or_else(|| "free-tier".to_string());
    let tier = normalize_subscription_tier(&raw_tier);

    // 对齐 Antigravity 2.37 `ValidateAndOnboardAccount`：
    // 个人消费者账号需要 free-tier 位于 currentTier 或 allowedTiers 中；
    // 若 free-tier 落入 ineligibleTiers，2.37 会返回 reason=ineligible 并把前端扔回登录页。
    let current_is_free = data
        .current_tier
        .as_ref()
        .and_then(|t| t.id.as_deref())
        .is_some_and(|id| id == "free-tier");
    let allowed_has_free = data
        .allowed_tiers
        .as_ref()
        .is_some_and(|list| list.iter().any(|t| t.id.as_deref() == Some("free-tier")));

    let mut ide_ineligible = false;
    let mut validation_required = false;
    let mut reason_code = None;
    let mut reason_message = None;
    let mut validation_url = None;

    if !current_is_free && !allowed_has_free && !data.ineligible_tiers.is_empty() {
        let picked = data
            .ineligible_tiers
            .iter()
            .find(|t| t.tier_id.as_deref() == Some("free-tier"))
            .unwrap_or(&data.ineligible_tiers[0]);
        ide_ineligible = true;
        reason_code = picked
            .reason_code
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        reason_message = picked
            .validation_error_message
            .as_deref()
            .or(picked.reason_message.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        validation_url = picked
            .validation_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|u| u.replace("\\u0026", "&"));
        let msg_lower = reason_message
            .as_deref()
            .unwrap_or("")
            .to_ascii_lowercase();
        validation_required = reason_code
            .as_deref()
            .is_some_and(|c| c.eq_ignore_ascii_case("VALIDATION_REQUIRED"))
            || validation_url.is_some()
            || msg_lower.contains("verify your account")
            || msg_lower.contains("validation_required");
    }

    LoadCodeAssistOutcome {
        fetched: true,
        project_id: data.project_id,
        subscription_tier: Some(tier),
        raw_tier: Some(raw_tier),
        ide_ineligible,
        validation_required,
        reason_code,
        reason_message,
        validation_url,
        forbidden_body: None,
        ban_probe_status: None,
        ban_probe_at: None,
    }
}

/// 切号前实时检查账号在 Antigravity 2.37+ IDE / CLI 中的个人层资格（支持账号桥接 / 前置代理 / 直连）。
pub async fn check_ide_eligibility_via_target(
    access_token: &str,
    target: &ProxyTarget,
    hub_user_agent: &str,
) -> Result<LoadCodeAssistOutcome> {
    check_ide_eligibility_via_target_with_probe(access_token, target, hub_user_agent, false).await
}

/// 切号前实时检查账号在 Antigravity 2.37+ IDE / CLI 中的个人层资格（走账号专属桥接）。
pub async fn check_ide_eligibility(
    access_token: &str,
    local_port: u16,
    hub_user_agent: &str,
) -> Result<LoadCodeAssistOutcome> {
    check_ide_eligibility_with_probe(access_token, local_port, hub_user_agent, false).await
}

/// 切号前资格检查（可选附带数据面 `generateContent` 深度验封探针）。
pub async fn check_ide_eligibility_with_probe(
    access_token: &str,
    local_port: u16,
    hub_user_agent: &str,
    run_ban_probe: bool,
) -> Result<LoadCodeAssistOutcome> {
    check_ide_eligibility_via_target_with_probe(
        access_token,
        &ProxyTarget::LocalPort(local_port),
        hub_user_agent,
        run_ban_probe,
    )
    .await
}

/// 切号前资格检查（通用出站目标版本）。
pub async fn check_ide_eligibility_via_target_with_probe(
    access_token: &str,
    target: &ProxyTarget,
    hub_user_agent: &str,
    run_ban_probe: bool,
) -> Result<LoadCodeAssistOutcome> {
    let client = build_http_client_for_target(target, 15)?;
    let now = chrono::Utc::now().timestamp();
    let mut lca = fetch_load_code_assist(&client, access_token, hub_user_agent).await;
    if !lca.fetched {
        return Ok(lca);
    }

    if run_ban_probe && !lca.ide_ineligible {
        if let Ok(probe) = probe_single_account_ban_with_client(
            &client,
            access_token,
            lca.project_id.as_deref(),
            hub_user_agent,
        )
        .await
        {
            match probe {
                BanProbeResult::NotBanned => {
                    lca.ban_probe_status = Some("ok".into());
                    lca.ban_probe_at = Some(now);
                }
                BanProbeResult::Banned(info) => {
                    lca.ide_ineligible = true;
                    lca.validation_required = false;
                    lca.reason_code = Some(info.code);
                    lca.reason_message = Some(info.message);
                    if info.appeal_url.is_some() {
                        lca.validation_url = info.appeal_url;
                    }
                    lca.forbidden_body = Some(info.raw_body);
                    lca.ban_probe_status = Some("banned".into());
                    lca.ban_probe_at = Some(now);
                }
                BanProbeResult::ValidationRequired(url) => {
                    lca.ide_ineligible = true;
                    lca.validation_required = true;
                    if lca.reason_code.is_none() {
                        lca.reason_code = Some("VALIDATION_REQUIRED".into());
                    }
                    if lca.validation_url.is_none() {
                        lca.validation_url = url;
                    }
                    lca.ban_probe_status = Some("validation".into());
                    lca.ban_probe_at = Some(now);
                }
                BanProbeResult::Unknown(_) => {}
            }
        }
    }

    Ok(lca)
}

/// 三段式控制面配额与资格拉取：
/// 1) `loadCodeAssist`（订阅等级、project_id 与 2.37 个人层资格）
/// 2) `fetchAvailableModels`
/// 3) `retrieveUserQuotaSummary`
///
/// 默认不再隐式发送静态 `"hi"` 数据面 `generateContent` 推理探针（显式深度验封请调用 `probe_single_account_ban`）。
/// 强制通过指定本地桥接端口 `local_port` 访问，禁止并发全池自动调用。
/// 通用出站目标的三段式控制面配额与资格拉取。
pub async fn fetch_single_account_quota_via_target(
    access_token: &str,
    cached_project_id: Option<&str>,
    target: &ProxyTarget,
    hub_user_agent: &str,
) -> Result<(QuotaSnapshot, Option<String>)> {
    fetch_single_account_quota_with_options(
        access_token,
        cached_project_id,
        target,
        hub_user_agent,
        false,
    )
    .await
}

/// 通用出站目标的轻量控制面巡检。
pub async fn fetch_single_account_quota_light_via_target(
    access_token: &str,
    cached_project_id: Option<&str>,
    target: &ProxyTarget,
    hub_user_agent: &str,
) -> Result<(QuotaSnapshot, Option<String>)> {
    fetch_single_account_quota_with_options(
        access_token,
        cached_project_id,
        target,
        hub_user_agent,
        false,
    )
    .await
}

pub async fn fetch_single_account_quota(
    access_token: &str,
    cached_project_id: Option<&str>,
    local_port: u16,
    hub_user_agent: &str,
) -> Result<(QuotaSnapshot, Option<String>)> {
    fetch_single_account_quota_with_options(
        access_token,
        cached_project_id,
        &ProxyTarget::LocalPort(local_port),
        hub_user_agent,
        false,
    )
    .await
}

/// 轻量控制面巡检：仅调用 `loadCodeAssist` + `fetchAvailableModels` + `retrieveUserQuotaSummary`，
/// 不触发数据面 `generateContent` 推理探针，适合后台定时错峰巡检订阅等级（掉 Pro/Ultra）、验证态与配额。
pub async fn fetch_single_account_quota_light(
    access_token: &str,
    cached_project_id: Option<&str>,
    local_port: u16,
    hub_user_agent: &str,
) -> Result<(QuotaSnapshot, Option<String>)> {
    fetch_single_account_quota_with_options(
        access_token,
        cached_project_id,
        &ProxyTarget::LocalPort(local_port),
        hub_user_agent,
        false,
    )
    .await
}

/// 完整配额拉取（可选附带单号数据面验封复检；仅在显式复检或对已标封禁账号手动点「刷额度」时开启）。
pub async fn fetch_single_account_quota_with_options(
    access_token: &str,
    cached_project_id: Option<&str>,
    target: &ProxyTarget,
    hub_user_agent: &str,
    run_ban_probe: bool,
) -> Result<(QuotaSnapshot, Option<String>)> {
    let client = build_http_client_for_target(target, 20)?;
    let fetched_at = chrono::Utc::now().timestamp();

    // 1. loadCodeAssist（订阅等级、项目 ID 与 2.37 个人层资格唯一权威来源）
    let mut lca = fetch_load_code_assist(&client, access_token, hub_user_agent).await;
    let project_id = lca
        .project_id
        .clone()
        .or_else(|| cached_project_id.map(str::to_string));

    // 1.5 数据面权威封禁探针（仅手动刷新执行，后台定时巡检跳过以保持零推理负载）
    let mut ban_probe_status: Option<String> = None;
    let mut ban_probe_at: Option<i64> = None;
    if run_ban_probe {
        if let Ok(probe) = probe_single_account_ban_with_client(
            &client,
            access_token,
            project_id.as_deref(),
            hub_user_agent,
        )
        .await
        {
            match probe {
                BanProbeResult::Banned(info) => {
                    let snap = QuotaSnapshot {
                        subscription_tier: lca.subscription_tier,
                        raw_tier: lca.raw_tier,
                        is_forbidden: true,
                        forbidden_reason: Some(info.raw_body),
                        validation_required: false,
                        validation_url: info.appeal_url.or(lca.validation_url),
                        ide_ineligible: true,
                        ineligible_reason_code: Some(info.code),
                        ineligible_reason_message: Some(info.message),
                        models: Vec::new(),
                        quota_groups: Vec::new(),
                        fetched_at,
                        ban_probe_status: Some("banned".into()),
                        ban_probe_at: Some(fetched_at),
                    };
                    return Ok((snap, project_id));
                }
                BanProbeResult::NotBanned => {
                    ban_probe_status = Some("ok".into());
                    ban_probe_at = Some(fetched_at);
                }
                BanProbeResult::ValidationRequired(url) => {
                    ban_probe_status = Some("validation".into());
                    ban_probe_at = Some(fetched_at);
                    lca.validation_required = true;
                    lca.ide_ineligible = true;
                    if lca.reason_code.is_none() {
                        lca.reason_code = Some("VALIDATION_REQUIRED".into());
                    }
                    if lca.validation_url.is_none() {
                        lca.validation_url = url;
                    }
                }
                BanProbeResult::Unknown(_) => {}
            }
        }
    }

    let payload = match project_id.as_deref() {
        Some(pid) if !pid.trim().is_empty() => json!({ "project": pid }),
        _ => json!({}),
    };

    // 2. fetchAvailableModels
    let mut last_err = None;
    let mut models_resp: Option<FetchModelsResp> = None;

    for ep in FETCH_MODELS_ENDPOINTS {
        let resp = match client
            .post(*ep)
            .bearer_auth(access_token)
            .header(reqwest::header::USER_AGENT, hub_user_agent)
            .json(&payload)
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                last_err = Some(anyhow!("请求 {ep} 网络失败: {e}"));
                continue;
            }
        };

        let status = resp.status();
        if status == reqwest::StatusCode::FORBIDDEN {
            let text = resp.text().await.unwrap_or_default();
            let (is_val, r_code, r_msg, v_url) = parse_forbidden_error(&text);
            let mut snap = QuotaSnapshot {
                subscription_tier: lca.subscription_tier.clone(),
                raw_tier: lca.raw_tier.clone(),
                is_forbidden: true,
                forbidden_reason: Some(text),
                validation_required: is_val || lca.validation_required,
                validation_url: v_url.or(lca.validation_url.clone()),
                ide_ineligible: true,
                ineligible_reason_code: lca.reason_code.clone().or(r_code),
                ineligible_reason_message: lca.reason_message.clone().or(r_msg),
                fetched_at,
                ..Default::default()
            };
            if snap.subscription_tier.is_none() {
                snap.subscription_tier = Some("UNKNOWN".into());
            }
            return Ok((snap, project_id));
        }

        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            last_err = Some(anyhow!("{ep} 返回 HTTP {status}: {text}"));
            if status == reqwest::StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
                continue;
            }
            return Err(last_err.unwrap());
        }

        models_resp = Some(resp.json::<FetchModelsResp>().await?);
        break;
    }

    let models_resp = models_resp
        .ok_or_else(|| last_err.unwrap_or_else(|| anyhow!("拉取可用模型失败")))?;

    // 3. retrieveUserQuotaSummary（拉取 5h + weekly + argon 分组桶，并捕获 403 VALIDATION_REQUIRED）
    let qs = fetch_quota_summary(&client, access_token, &payload, hub_user_agent).await;
    let mut quota_groups = qs.groups;

    let mut supported_ids: HashSet<String> = HashSet::new();
    for sort in models_resp
        .agent_model_sorts
        .iter()
        .chain(models_resp.client_model_sorts.iter())
    {
        for g in &sort.groups {
            for id in &g.model_ids {
                supported_ids.insert(id.trim().to_ascii_lowercase());
            }
        }
    }
    for id in &models_resp.image_generation_model_ids {
        supported_ids.insert(id.trim().to_ascii_lowercase());
    }
    if let Some(ref tiered) = models_resp.tiered_model_ids {
        for ids in tiered.values() {
            for id in ids {
                supported_ids.insert(id.trim().to_ascii_lowercase());
            }
        }
    }

    let mut models = Vec::new();
    for (name, info) in models_resp.models {
        let lower = name.trim().to_ascii_lowercase();
        if info.disabled == Some(true)
            || lower.contains("-disabled")
            || lower.ends_with("_disabled")
            || lower.contains("worker")
            || lower.starts_with("tab_")
            || lower.starts_with("chat_")
        {
            continue;
        }
        let is_named_flagship = info
            .display_name
            .as_deref()
            .is_some_and(|d| !d.trim().is_empty())
            && (lower.starts_with("gemini-4")
                || lower.starts_with("gemini-3")
                || lower.contains("carbon")
                || lower.contains("argon")
                || lower.contains("neon")
                || lower.starts_with("claude-")
                || lower.starts_with("gpt-"));
        if !supported_ids.is_empty() && !supported_ids.contains(&lower) && !is_named_flagship {
            continue;
        }

        let (model_pct, model_reset) = match info.quota_info {
            Some(qi) => (
                qi.remaining_fraction.map(|f| (f * 100.0).round() as i32),
                qi.reset_time.filter(|s| !s.is_empty()),
            ),
            None => (None, None),
        };

        let (group_pct, group_reset) = match_group_quota(&lower, &quota_groups);
        let (final_pct, final_reset) = merge_model_and_group_quota(
            model_pct,
            model_reset,
            group_pct,
            group_reset,
        );

        models.push(ModelQuota {
            name,
            percentage: final_pct,
            reset_time: final_reset,
            display_name: info.display_name,
        });
    }

    // 3P 分组隔离：若账号实际可用模型中无 Claude/GPT，剔除占位 3P 分组
    let has_3p = models.iter().any(|m| {
        let n = m.name.to_ascii_lowercase();
        n.starts_with("claude") || n.starts_with("gpt")
    });
    if !has_3p {
        quota_groups.retain(|g| {
            let gn = g.display_name.to_ascii_lowercase();
            !gn.contains("claude") && !gn.contains("gpt") && !gn.contains("3p")
        });
    }

    models.sort_by(|a, b| a.name.cmp(&b.name));

    let validation_required = lca.validation_required || qs.validation_required;
    let ide_ineligible = lca.ide_ineligible || qs.is_forbidden || validation_required;
    let is_forbidden = qs.is_forbidden || lca.forbidden_body.is_some();
    let ineligible_reason_code = lca.reason_code.clone().or(qs.reason_code.clone());
    let ineligible_reason_message = match (&lca.reason_message, &qs.reason_message) {
        (Some(a), Some(b)) if !a.eq_ignore_ascii_case(b) => Some(format!("{a} ({b})")),
        (Some(a), _) => Some(a.clone()),
        (None, Some(b)) => Some(b.clone()),
        (None, None) => None,
    };
    let validation_url = lca.validation_url.or(qs.validation_url);
    let forbidden_reason = qs.raw_error.or(lca.forbidden_body);

    let snapshot = QuotaSnapshot {
        subscription_tier: lca.subscription_tier,
        raw_tier: lca.raw_tier,
        is_forbidden,
        forbidden_reason,
        validation_required,
        validation_url,
        ide_ineligible,
        ineligible_reason_code,
        ineligible_reason_message,
        models,
        quota_groups,
        fetched_at,
        ban_probe_status,
        ban_probe_at,
    };

    Ok((snapshot, project_id))
}

async fn fetch_load_code_assist(
    client: &reqwest::Client,
    access_token: &str,
    hub_user_agent: &str,
) -> LoadCodeAssistOutcome {
    let body = json!({ "metadata": { "ideType": "ANTIGRAVITY" } });
    let mut last_forbidden: Option<LoadCodeAssistOutcome> = None;

    for ep in LOAD_CODE_ASSIST_ENDPOINTS {
        let Ok(resp) = client
            .post(*ep)
            .bearer_auth(access_token)
            .header(reqwest::header::USER_AGENT, hub_user_agent)
            .json(&body)
            .send()
            .await
        else {
            continue;
        };
        let status = resp.status();
        if status == reqwest::StatusCode::FORBIDDEN {
            let text = resp.text().await.unwrap_or_default();
            let (is_val, r_code, r_msg, v_url) = parse_forbidden_error(&text);
            last_forbidden = Some(LoadCodeAssistOutcome {
                fetched: true,
                ide_ineligible: true,
                validation_required: is_val,
                reason_code: r_code,
                reason_message: r_msg,
                validation_url: v_url,
                forbidden_body: Some(text),
                ..Default::default()
            });
            // 收到明确的 403 PERMISSION_DENIED 即停止探测，避免继续跨 daily/sandbox/prod 多环境连刷。
            break;
        }
        if !status.is_success() {
            continue;
        }
        if let Ok(data) = resp.json::<LoadProjectResp>().await {
            return parse_load_code_assist_resp(data);
        }
    }
    last_forbidden.unwrap_or_default()
}

async fn fetch_quota_summary(
    client: &reqwest::Client,
    access_token: &str,
    payload: &Value,
    hub_user_agent: &str,
) -> QuotaSummaryOutcome {
    let mut last_forbidden: Option<QuotaSummaryOutcome> = None;
    for ep in QUOTA_SUMMARY_ENDPOINTS {
        let Ok(resp) = client
            .post(*ep)
            .bearer_auth(access_token)
            .header(reqwest::header::USER_AGENT, hub_user_agent)
            .json(payload)
            .send()
            .await
        else {
            continue;
        };
        let status = resp.status();
        if status == reqwest::StatusCode::FORBIDDEN {
            let text = resp.text().await.unwrap_or_default();
            let (is_val, r_code, r_msg, v_url) = parse_forbidden_error(&text);
            last_forbidden = Some(QuotaSummaryOutcome {
                groups: Vec::new(),
                is_forbidden: true,
                validation_required: is_val,
                reason_code: r_code,
                reason_message: r_msg,
                validation_url: v_url,
                raw_error: Some(text),
            });
            break;
        }
        if !status.is_success() {
            continue;
        }
        if let Ok(parsed) = resp.json::<QuotaSummaryResp>().await {
            let groups = parsed
                .groups
                .into_iter()
                .map(|g| QuotaGroup {
                    display_name: g.display_name.unwrap_or_default(),
                    description: g.description,
                    buckets: g
                        .buckets
                        .into_iter()
                        .filter_map(|b| {
                            let reset_time = b.reset_time.unwrap_or_default();
                            // Google proto3 序列化 0.0 时常省略 remainingFraction 字段；
                            // 若携带有效 resetTime 则按 0.0（已耗尽）保留，避免静默丢弃周限额/5H 桶。
                            let frac = match b.remaining_fraction {
                                Some(f) if f.is_finite() => f.clamp(0.0, 1.0),
                                None if !reset_time.trim().is_empty()
                                    && !reset_time.starts_with("1970-01-01") =>
                                {
                                    0.0
                                }
                                _ => return None,
                            };
                            Some(QuotaBucket {
                                bucket_id: b.bucket_id.unwrap_or_default(),
                                window: b.window.unwrap_or_default(),
                                remaining_fraction: frac,
                                reset_time,
                                display_name: b.display_name,
                            })
                        })
                        .collect(),
                })
                .collect();
            return QuotaSummaryOutcome {
                groups,
                ..Default::default()
            };
        }
    }
    last_forbidden.unwrap_or_default()
}

/// 后台定时巡检发现的重要状态变更（掉级 / 升级 / 新增异常 / 自动恢复健康）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusChangeAlert {
    /// true = 异常/降级告警（红 Toast），false = 恢复/升级喜讯（绿 Toast）
    pub severe: bool,
    pub summary: String,
}

fn has_expired_quota_reset(quota: &QuotaSnapshot, now_secs: i64) -> bool {
    if now_secs.saturating_sub(quota.fetched_at) < 300 {
        return false;
    }
    for g in &quota.quota_groups {
        for b in &g.buckets {
            if b.remaining_fraction >= 0.99 {
                continue;
            }
            let rt = b.reset_time.trim();
            if rt.is_empty() {
                continue;
            }
            if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(rt) {
                if dt.timestamp() <= now_secs {
                    return true;
                }
            }
        }
    }
    false
}

/// 纯函数筛选当前应进入错峰巡检队列的账号 ID 列表（按最久未检查优先 LRU 排序）。
pub fn select_due_accounts_for_refresh(
    accounts: &[AccountRecord],
    proxies: &[ProxyNode],
    settings: &AppSettings,
    now_secs: i64,
    backoff_until: &HashMap<String, i64>,
    force_all: bool,
) -> Vec<String> {
    if !force_all && !settings.quota_auto_refresh_enabled {
        return Vec::new();
    }
    let interval_secs = (settings.quota_auto_refresh_interval_mins.clamp(15, 1440) * 60) as i64;
    let scope = settings.quota_auto_refresh_scope.trim();
    let proxy_map: HashMap<&str, &ProxyNode> =
        proxies.iter().map(|p| (p.id.as_str(), p)).collect();

    let mut candidates: Vec<(i64, u8, String)> = Vec::new();
    for acc in accounts {
        if acc.disabled {
            continue;
        }
        // 已确认 TOS 封禁的账号不纳入后台巡检
        if acc.quota.as_ref().is_some_and(|q| q.is_banned()) {
            continue;
        }
        // 开启账号代理出口时，必须绑定已启用且未送中的隔离出口；关闭代理出口时直接走前置代理/直连，无需绑定节点
        if settings.proxy_egress_enabled {
            let Some(proxy_id) = acc.bound_proxy_id.as_deref() else {
                continue;
            };
            let Some(proxy) = proxy_map.get(proxy_id) else {
                continue;
            };
            if !proxy.enabled || proxy.hk_redirected == Some(true) {
                continue;
            }
        }
        // 失败退避期保护（手动 force_all 可跳过退避）
        if !force_all && backoff_until.get(&acc.id).copied().unwrap_or(0) > now_secs {
            continue;
        }

        let has_issue = acc.quota.as_ref().is_some_and(|q| q.has_ide_issue());
        let tier = acc.tier_label();
        let in_scope = match scope {
            "paid" => !has_issue && matches!(tier, "ULTRA" | "PRO"),
            "healthy" => !has_issue,
            // 默认 "non_banned"：全部已绑非封禁号（含待验证号，便于验完自动恢复）
            _ => true,
        };
        if !in_scope {
            continue;
        }

        let fetched_at = acc.quota.as_ref().map(|q| q.fetched_at).unwrap_or(0);
        let due_by_age = fetched_at <= 0 || now_secs.saturating_sub(fetched_at) >= interval_secs;
        let due_by_reset = !has_issue
            && matches!(tier, "ULTRA" | "PRO")
            && acc
                .quota
                .as_ref()
                .is_some_and(|q| has_expired_quota_reset(q, now_secs));

        if force_all || due_by_age || due_by_reset {
            let tier_rank = match tier {
                "ULTRA" => 0,
                "PRO" => 1,
                _ => 2,
            };
            candidates.push((fetched_at, tier_rank, acc.id.clone()));
        }
    }

    // 最久未检优先（fetched_at 升序），同龄按 Ultra -> Pro -> Free
    candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    candidates.into_iter().map(|(_, _, id)| id).collect()
}

fn tier_strength(tier: &str) -> u8 {
    match tier.trim().to_ascii_uppercase().as_str() {
        "ULTRA" => 4,
        "TEAM" => 3,
        "PRO" => 2,
        "PLUS" => 1,
        _ => 0,
    }
}

/// 当本次 `loadCodeAssist` 网络超时/失败未能返回订阅档位（`subscription_tier == None`）时，
/// 沿用上次已知有效档位（或回落 `UNKNOWN`），避免临时网络抖动触发 `PRO → FREE` 假降级误报。
pub fn preserve_tier_if_lca_missing(snap: &mut QuotaSnapshot, old_quota: Option<&QuotaSnapshot>) {
    if snap.subscription_tier.is_some() {
        return;
    }
    if let Some(old) = old_quota {
        if let Some(ref prev_tier) = old.subscription_tier {
            let trimmed = prev_tier.trim();
            if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("UNKNOWN") {
                snap.subscription_tier = Some(trimmed.to_string());
                if snap.raw_tier.is_none() {
                    snap.raw_tier = old.raw_tier.clone();
                }
                return;
            }
        }
    }
    snap.subscription_tier = Some("UNKNOWN".into());
}

/// 判断分组是否为 Gemini 主配额组（排除独立 Argon / Carbon 组）。
pub fn is_gemini_primary_group(g: &QuotaGroup) -> bool {
    let gn = g.display_name.to_ascii_lowercase();
    (gn.contains("gemini") && !gn.contains("argon") && !gn.contains("carbon"))
        || g.buckets
            .iter()
            .any(|b| b.bucket_id.to_ascii_lowercase().starts_with("gemini"))
}

/// 判断快照是否已包含非空 Gemini 主配额组。
pub fn snapshot_has_gemini_group(snap: &QuotaSnapshot) -> bool {
    snap.quota_groups
        .iter()
        .any(|g| is_gemini_primary_group(g) && !g.buckets.is_empty())
}

/// 当 HTTP `retrieveUserQuotaSummary` 偶发缺失 `Gemini` 分组时，
/// 合并保留旧缓存中的 `Gemini` 分组（保留 `description` 与 `weekly` 桶，避免刷新抹除已有周限额），
/// 并用本次 `fetchAvailableModels` 最新的 Gemini 5H 余量刷新其 5H 桶，已过重置点的周限额自动归位 100%。
pub fn preserve_cached_gemini_group_if_missing(
    snap: &mut QuotaSnapshot,
    old_quota: Option<&QuotaSnapshot>,
) {
    if snapshot_has_gemini_group(snap) {
        return;
    }
    let Some(old) = old_quota else {
        return;
    };
    let Some(old_gemini) = old
        .quota_groups
        .iter()
        .find(|g| is_gemini_primary_group(g) && !g.buckets.is_empty())
    else {
        return;
    };

    let mut preserved = old_gemini.clone();
    let now_secs = snap.fetched_at.max(chrono::Utc::now().timestamp());

    // 1. 从本次 models 中提取最新 Gemini 5H 余量，更新 5h 桶
    let fresh_gemini_5h = snap
        .models
        .iter()
        .filter(|m| {
            let n = m.name.to_ascii_lowercase();
            !n.starts_with("claude") && !n.starts_with("gpt")
        })
        .min_by_key(|m| m.percentage.clamp(0, 100))
        .map(|m| (m.percentage.clamp(0, 100) as f64 / 100.0, m.reset_time.clone()));

    let mut had_5h = false;
    for b in &mut preserved.buckets {
        let w = b.window.to_ascii_lowercase();
        let bid = b.bucket_id.to_ascii_lowercase();
        let is_weekly =
            w.contains("week") || bid.contains("week") || w.contains("7d") || bid.contains("7d");
        if is_weekly {
            // 若旧周限额重置时间已过，按自然重置归位为 100%
            let rt = b.reset_time.trim();
            if !rt.is_empty() {
                if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(rt) {
                    if old.fetched_at < dt.timestamp() && now_secs >= dt.timestamp() {
                        b.remaining_fraction = 1.0;
                        b.reset_time.clear();
                    }
                }
            }
        } else {
            had_5h = true;
            if let Some((pct_frac, ref rt)) = fresh_gemini_5h {
                b.remaining_fraction = pct_frac;
                if !rt.trim().is_empty() {
                    b.reset_time = rt.clone();
                } else if pct_frac >= 0.999 {
                    b.reset_time.clear();
                }
            }
        }
    }
    if !had_5h {
        if let Some((pct_frac, rt)) = fresh_gemini_5h {
            preserved.buckets.push(QuotaBucket {
                bucket_id: "gemini-5h".into(),
                window: "5h".into(),
                remaining_fraction: pct_frac,
                reset_time: rt,
                display_name: Some("Five Hour Limit Remaining".into()),
            });
        }
    }

    snap.quota_groups.insert(0, preserved);
}

/// 对比刷新前后的状态快照，识别掉 Pro/Ultra、升档、新增异常或验证恢复。
pub fn detect_account_status_change(
    email: &str,
    old_quota: Option<&QuotaSnapshot>,
    new_quota: &QuotaSnapshot,
) -> Option<StatusChangeAlert> {
    let old = old_quota?;
    let old_tier = old
        .subscription_tier
        .as_deref()
        .unwrap_or("UNKNOWN")
        .trim()
        .to_ascii_uppercase();
    let new_tier = new_quota
        .subscription_tier
        .as_deref()
        .unwrap_or("UNKNOWN")
        .trim()
        .to_ascii_uppercase();

    let mut notes: Vec<String> = Vec::new();
    let mut severe = false;

    if !old_tier.is_empty()
        && old_tier != "UNKNOWN"
        && !new_tier.is_empty()
        && new_tier != "UNKNOWN"
        && old_tier != new_tier
    {
        if tier_strength(&new_tier) < tier_strength(&old_tier) {
            severe = true;
            notes.push(format!("订阅降级 {old_tier} → {new_tier}"));
        } else {
            notes.push(format!("订阅升级 {old_tier} → {new_tier}"));
        }
    }

    let old_issue = old.has_ide_issue();
    let new_issue = new_quota.has_ide_issue();
    if !old_issue && new_issue {
        severe = true;
        let badge = new_quota.short_issue_badge().unwrap_or("受限");
        notes.push(format!("新增异常（{badge}）"));
    } else if old_issue && !new_issue {
        notes.push("已恢复健康可用".into());
    }

    if notes.is_empty() {
        None
    } else {
        Some(StatusChangeAlert {
            severe,
            summary: format!("{email}：{}", notes.join("，")),
        })
    }
}

fn match_group_quota(model_lower: &str, groups: &[QuotaGroup]) -> (Option<i32>, Option<String>) {
    if groups.is_empty() {
        return (None, None);
    }
    let matched = if model_lower.contains("argon") {
        groups.iter().find(|g| {
            let gn = g.display_name.to_ascii_lowercase();
            gn.contains("argon")
                || g.buckets
                    .iter()
                    .any(|b| b.bucket_id.to_ascii_lowercase().contains("argon"))
        })
    } else if model_lower.contains("carbon") {
        groups.iter().find(|g| {
            let gn = g.display_name.to_ascii_lowercase();
            gn.contains("carbon")
                || g.buckets
                    .iter()
                    .any(|b| b.bucket_id.to_ascii_lowercase().contains("carbon"))
        })
    } else if model_lower.starts_with("claude") || model_lower.starts_with("gpt") {
        groups.iter().find(|g| {
            let gn = g.display_name.to_ascii_lowercase();
            gn.contains("claude") || gn.contains("gpt") || gn.contains("3p")
        })
    } else if model_lower.contains("gemini") {
        groups.iter().find(|g| {
            let gn = g.display_name.to_ascii_lowercase();
            gn.contains("gemini") && !gn.contains("argon") && !gn.contains("carbon")
        })
    } else {
        None
    };

    let Some(group) = matched else {
        return (None, None);
    };
    pick_strictest_bucket(&group.buckets)
}

pub fn pick_strictest_bucket(buckets: &[QuotaBucket]) -> (Option<i32>, Option<String>) {
    let bucket_5h = buckets.iter().find(|b| {
        let w = b.window.to_ascii_lowercase();
        let id = b.bucket_id.to_ascii_lowercase();
        w.contains("5h") || id.contains("5h") || w.contains("hour") || id.contains("hour")
    });
    let bucket_weekly = buckets.iter().find(|b| {
        let w = b.window.to_ascii_lowercase();
        let id = b.bucket_id.to_ascii_lowercase();
        w.contains("week") || id.contains("week") || w.contains("7d") || id.contains("7d")
    });

    let chosen = match (bucket_5h, bucket_weekly) {
        (Some(h), Some(w)) => {
            if w.remaining_fraction <= 0.001 || w.remaining_fraction < h.remaining_fraction {
                Some(w)
            } else if h.remaining_fraction < w.remaining_fraction {
                Some(h)
            } else if !w.reset_time.is_empty() {
                Some(w)
            } else {
                Some(h)
            }
        }
        (Some(h), None) => Some(h),
        (None, Some(w)) => Some(w),
        (None, None) => buckets.first(),
    };

    match chosen {
        Some(b) => (
            Some((b.remaining_fraction * 100.0).round() as i32),
            if b.reset_time.is_empty() {
                None
            } else {
                Some(b.reset_time.clone())
            },
        ),
        None => (None, None),
    }
}

pub fn merge_model_and_group_quota(
    model_pct: Option<i32>,
    model_reset: Option<String>,
    group_pct: Option<i32>,
    group_reset: Option<String>,
) -> (i32, String) {
    match (model_pct, group_pct) {
        (Some(m), Some(g)) => {
            if m <= 0 {
                (0, model_reset.or(group_reset).unwrap_or_default())
            } else if g <= 0 {
                (0, group_reset.or(model_reset).unwrap_or_default())
            } else if g < m {
                (g, group_reset.or(model_reset).unwrap_or_default())
            } else {
                (m, model_reset.or(group_reset).unwrap_or_default())
            }
        }
        (Some(m), None) => (m, model_reset.unwrap_or_default()),
        (None, Some(g)) => (g, group_reset.unwrap_or_default()),
        (None, None) => (100, String::new()),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BanProbeResult {
    NotBanned,
    ValidationRequired(Option<String>),
    Banned(AccountBanInfo),
    Unknown(String),
}

/// 数据面权威封禁探针（走已绑定专属代理的 `reqwest::Client`）。
///
/// 对齐 Antigravity Tools `probe_account_ban`：
/// 控制面接口对被 TOS 封禁账号仍返回 200 OK，只有数据面 `v1internal:generateContent`
/// 会在鉴权层返回 `403 PERMISSION_DENIED` + `TOS_VIOLATION`。
pub async fn probe_single_account_ban_with_client(
    client: &reqwest::Client,
    access_token: &str,
    project_id: Option<&str>,
    hub_user_agent: &str,
) -> Result<BanProbeResult> {
    let req_id = format!("agent-{}", uuid::Uuid::new_v4());
    let payload = json!({
        "project": project_id.unwrap_or(""),
        "model": "gemini-3.5-flash-lite",
        "requestId": req_id,
        "userAgent": "antigravity",
        "request": {
            "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }],
            "systemInstruction": {
                "role": "user",
                "parts": [{ "text": "You are Antigravity, a helpful assistant." }]
            },
            "generationConfig": {
                "maxOutputTokens": 16,
                "thinkingConfig": {
                    "includeThoughts": false,
                    "thinkingLevel": "LOW"
                }
            }
        }
    });

    let mut last_note = String::from("所有端点均返回未知状态");
    for ep in BAN_PROBE_ENDPOINTS {
        let resp = match client
            .post(*ep)
            .bearer_auth(access_token)
            .header(reqwest::header::USER_AGENT, hub_user_agent)
            .json(&payload)
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                last_note = format!("连接失败: {e}");
                continue;
            }
        };
        let status = resp.status().as_u16();
        let body = resp.text().await.unwrap_or_default();
        if (200..300).contains(&status) && body.contains("\"candidates\"") {
            return Ok(BanProbeResult::NotBanned);
        }
        if status == 403 {
            // 严格遵循 Antigravity Tools `banned > validation` 优先级
            if let Some(ban_info) = classify_ban_403(&body) {
                return Ok(BanProbeResult::Banned(ban_info));
            }
            let lower = body.to_ascii_lowercase();
            if lower.contains("validation_required")
                || lower.contains("validation_url")
                || lower.contains("verify your account")
                || lower.contains("further action is required")
            {
                return Ok(BanProbeResult::ValidationRequired(extract_action_url(&body)));
            }
        }
        last_note = format!("HTTP {status}");
    }
    if last_note.is_empty() {
        bail!("探针未获得有效响应");
    }
    Ok(BanProbeResult::Unknown(last_note))
}

/// 单号数据面验封探针（通用出站目标版本）。
pub async fn probe_single_account_ban_via_target(
    access_token: &str,
    project_id: Option<&str>,
    target: &ProxyTarget,
    hub_user_agent: &str,
) -> Result<BanProbeResult> {
    let client = build_http_client_for_target(target, 20)?;
    probe_single_account_ban_with_client(&client, access_token, project_id, hub_user_agent).await
}

/// 单号数据面验封探针（供 CLI `probe-ban`、UI 验封按钮及配额刷新调用）。
pub async fn probe_single_account_ban(
    access_token: &str,
    project_id: Option<&str>,
    local_port: u16,
    hub_user_agent: &str,
) -> Result<BanProbeResult> {
    probe_single_account_ban_via_target(
        access_token,
        project_id,
        &ProxyTarget::LocalPort(local_port),
        hub_user_agent,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bucket_selection_and_argon_gate() {
        let buckets = vec![
            QuotaBucket {
                bucket_id: "gemini-5h".into(),
                window: "5h".into(),
                remaining_fraction: 0.78,
                reset_time: "2026-12-03T10:00:00Z".into(),
                display_name: None,
            },
            QuotaBucket {
                bucket_id: "gemini-weekly".into(),
                window: "weekly".into(),
                remaining_fraction: 0.0,
                reset_time: "2026-12-08T00:00:00Z".into(),
                display_name: None,
            },
        ];
        let (pct, reset) = pick_strictest_bucket(&buckets);
        assert_eq!(pct, Some(0));
        assert_eq!(reset.as_deref(), Some("2026-12-08T00:00:00Z"));

        let (m, _) = merge_model_and_group_quota(Some(78), None, Some(0), Some("t".into()));
        assert_eq!(m, 0);
    }

    #[test]
    fn load_code_assist_detects_validation_required_ineligible_tier() {
        let raw = r#"{
            "currentTier": { "id": "standard-tier", "name": "Antigravity" },
            "allowedTiers": [ { "id": "standard-tier", "isDefault": true } ],
            "cloudaicompanionProject": "aicode-consumers",
            "paidTier": { "id": "g1-pro-tier", "name": "Google AI Pro" },
            "ineligibleTiers": [{
                "reasonCode": "VALIDATION_REQUIRED",
                "reasonMessage": "Your current account is not eligible for Antigravity. Verify your account to continue.",
                "tierId": "free-tier",
                "validationErrorMessage": "Verify your account to continue.",
                "validationUrl": "https://accounts.google.com/v3/signin/continue?plt=abc&scc=1"
            }]
        }"#;
        let parsed: LoadProjectResp = serde_json::from_str(raw).unwrap();
        let out = parse_load_code_assist_resp(parsed);
        assert_eq!(out.subscription_tier.as_deref(), Some("PRO"));
        assert!(out.ide_ineligible);
        assert!(out.validation_required);
        assert_eq!(out.reason_code.as_deref(), Some("VALIDATION_REQUIRED"));
        assert_eq!(
            out.validation_url.as_deref(),
            Some("https://accounts.google.com/v3/signin/continue?plt=abc&scc=1")
        );
    }

    #[test]
    fn load_code_assist_detects_unsupported_location_and_allows_healthy_free_tier() {
        let bad_raw = r#"{
            "currentTier": { "id": "standard-tier" },
            "allowedTiers": [ { "id": "standard-tier", "isDefault": true } ],
            "paidTier": { "id": "g1-pro-tier" },
            "ineligibleTiers": [{
                "reasonCode": "UNSUPPORTED_LOCATION",
                "reasonMessage": "Your current account is not eligible for Antigravity, because it is not currently available in your location.",
                "tierId": "free-tier"
            }]
        }"#;
        let bad = parse_load_code_assist_resp(serde_json::from_str(bad_raw).unwrap());
        assert!(bad.ide_ineligible);
        assert!(!bad.validation_required);
        assert_eq!(bad.reason_code.as_deref(), Some("UNSUPPORTED_LOCATION"));

        let ok_raw = r#"{
            "currentTier": { "id": "free-tier", "name": "Antigravity" },
            "allowedTiers": [
                { "id": "free-tier", "isDefault": true },
                { "id": "standard-tier" }
            ],
            "cloudaicompanionProject": "aicode-consumers",
            "paidTier": { "id": "g1-pro-tier" }
        }"#;
        let ok = parse_load_code_assist_resp(serde_json::from_str(ok_raw).unwrap());
        assert_eq!(ok.subscription_tier.as_deref(), Some("PRO"));
        assert!(!ok.ide_ineligible);
        assert!(!ok.validation_required);
    }

    #[test]
    fn parse_forbidden_error_extracts_validation_required_from_quota_403() {
        let body = r#"{
            "error": {
                "code": 403,
                "message": "Verify your account to continue.",
                "status": "PERMISSION_DENIED",
                "details": [{
                    "@type": "type.googleapis.com/google.rpc.ErrorInfo",
                    "reason": "VALIDATION_REQUIRED",
                    "metadata": {
                        "validation_url": "https://accounts.google.com/v3/signin/continue?a=1&b=2"
                    }
                }]
            }
        }"#;
        let (is_val, code, msg, url) = parse_forbidden_error(body);
        assert!(is_val);
        assert_eq!(code.as_deref(), Some("VALIDATION_REQUIRED"));
        assert_eq!(msg.as_deref(), Some("Verify your account to continue."));
        assert_eq!(
            url.as_deref(),
            Some("https://accounts.google.com/v3/signin/continue?a=1&b=2")
        );
    }

    #[test]
    fn classify_ban_403_detects_tos_violation_and_overrides_validation() {
        let tos_body = r#"{
            "error": {
                "code": 403,
                "message": "This service has been disabled in this account for violation of Terms of Service. Please submit an appeal to continue using this product.",
                "status": "PERMISSION_DENIED",
                "details": [{
                    "@type": "type.googleapis.com/google.rpc.ErrorInfo",
                    "reason": "TOS_VIOLATION",
                    "domain": "cloudcode-pa.googleapis.com",
                    "metadata": {
                        "uiMessage": "true",
                        "appeal_url": "https://antigravity.google.com/appeal",
                        "appeal_url_link_text": "Submit Appeal"
                    }
                }]
            }
        }"#;
        let info = classify_ban_403(tos_body).expect("must classify TOS_VIOLATION");
        assert_eq!(info.code, "TOS_VIOLATION");
        assert!(info.message.contains("violation of Terms of Service"));
        assert_eq!(
            info.appeal_url.as_deref(),
            Some("https://antigravity.google.com/appeal")
        );

        let (is_val, code, msg, url) = parse_forbidden_error(tos_body);
        assert!(!is_val, "TOS ban must take priority over validation");
        assert_eq!(code.as_deref(), Some("TOS_VIOLATION"));
        assert!(msg.unwrap().contains("violation of Terms of Service"));
        assert_eq!(url.as_deref(), Some("https://antigravity.google.com/appeal"));
    }

    fn mock_proxy(id: &str, enabled: bool, hk: Option<bool>) -> ProxyNode {
        ProxyNode {
            id: id.into(),
            name: id.into(),
            local_port: 10910,
            upstream_url: "socks5://127.0.0.1:1080".into(),
            local_hop: None,
            prefer_ipv6_local_dns: false,
            nature: String::new(),
            enabled,
            bridge_mode: crate::core::models::BridgeMode::Managed,
            external_port: None,
            country_code: Some("US".into()),
            isp: None,
            external_relay: None,
            source: "manual".into(),
            last_egress_ip: Some("203.0.113.10".into()),
            last_latency_ms: Some(120),
            hk_redirected: hk,
            last_checked_at: None,
            last_error: None,
            notes: String::new(),
        }
    }

    fn mock_account(
        id: &str,
        tier: &str,
        proxy_id: Option<&str>,
        fetched_at: i64,
        disabled: bool,
        validation_required: bool,
        banned: bool,
    ) -> AccountRecord {
        AccountRecord {
            id: id.into(),
            email: format!("{id}@example.com"),
            name: None,
            token: crate::core::models::OAuthToken::default(),
            bound_proxy_id: proxy_id.map(ToOwned::to_owned),
            browser_profile_dir: None,
            device_profile: crate::core::models::DeviceProfile::generate(),
            quota: Some(QuotaSnapshot {
                subscription_tier: Some(tier.into()),
                validation_required,
                ide_ineligible: validation_required || banned,
                is_forbidden: banned,
                ban_probe_status: if banned { Some("banned".into()) } else { None },
                fetched_at,
                ..Default::default()
            }),
            disabled,
            disabled_reason: None,
            created_at: 1_700_000_000,
            last_used_at: None,
            notes: String::new(),
            cli_alias: String::new(),
            starred: false,
        }
    }

    #[test]
    fn scheduled_refresh_selects_lru_non_banned_and_respects_reset_and_backoff() {
        let now = 1_770_010_000i64;
        let proxies = vec![
            mock_proxy("p-ok", true, Some(false)),
            mock_proxy("p-hk", true, Some(true)),
            mock_proxy("p-off", false, Some(false)),
        ];
        let mut settings = AppSettings::default();
        settings.quota_auto_refresh_enabled = true;
        settings.quota_auto_refresh_interval_mins = 120; // 7200s
        settings.quota_auto_refresh_scope = "non_banned".into();

        // a1: PRO 过期 3 小时（应最先检）
        let a1 = mock_account("a1", "PRO", Some("p-ok"), now - 10_800, false, false, false);
        // a2: 待验证 PRO 过期 2.5 小时（non_banned 应纳入）
        let a2 = mock_account("a2", "PRO", Some("p-ok"), now - 9_000, false, true, false);
        // a3: 刚刷新 10 分钟但 5h reset_time 已过（重置点智能补刷）
        let mut a3 = mock_account("a3", "PRO", Some("p-ok"), now - 600, false, false, false);
        a3.quota.as_mut().unwrap().quota_groups = vec![QuotaGroup {
            display_name: "Gemini".into(),
            description: None,
            buckets: vec![QuotaBucket {
                bucket_id: "g-5h".into(),
                window: "5h".into(),
                remaining_fraction: 0.2,
                reset_time: chrono::DateTime::from_timestamp(now - 60, 0)
                    .unwrap()
                    .to_rfc3339(),
                display_name: None,
            }],
        }];
        // a4: 刚刷新 10 分钟且未到期（跳过）
        let a4 = mock_account("a4", "PRO", Some("p-ok"), now - 600, false, false, false);
        // 各类应跳过：封禁 / 禁用 / 未绑 / 送中 / 代理禁用 / 退避中
        let a_ban = mock_account("a-ban", "PRO", Some("p-ok"), now - 20_000, false, false, true);
        let a_dis = mock_account("a-dis", "PRO", Some("p-ok"), now - 20_000, true, false, false);
        let a_unb = mock_account("a-unb", "PRO", None, now - 20_000, false, false, false);
        let a_hk = mock_account("a-hk", "PRO", Some("p-hk"), now - 20_000, false, false, false);
        let a_off = mock_account("a-off", "PRO", Some("p-off"), now - 20_000, false, false, false);
        let a_bo = mock_account("a-bo", "PRO", Some("p-ok"), now - 20_000, false, false, false);

        let mut backoff = HashMap::new();
        backoff.insert("a-bo".to_string(), now + 1200);

        let accounts = vec![a4, a3, a2, a1, a_ban, a_dis, a_unb, a_hk, a_off, a_bo];
        let due = select_due_accounts_for_refresh(&accounts, &proxies, &settings, now, &backoff, false);
        assert_eq!(due, vec!["a1", "a2", "a3"]);

        // 切换范围到 healthy：不再包含待验证的 a2
        settings.quota_auto_refresh_scope = "healthy".into();
        let due_healthy =
            select_due_accounts_for_refresh(&accounts, &proxies, &settings, now, &backoff, false);
        assert_eq!(due_healthy, vec!["a1", "a3"]);
    }

    #[test]
    fn status_change_detector_catches_pro_drop_and_validation_recovery() {
        let old_pro = QuotaSnapshot {
            subscription_tier: Some("PRO".into()),
            ..Default::default()
        };
        let new_free = QuotaSnapshot {
            subscription_tier: Some("FREE".into()),
            ..Default::default()
        };
        let alert = detect_account_status_change("u@example.com", Some(&old_pro), &new_free)
            .expect("must detect PRO -> FREE");
        assert!(alert.severe);
        assert!(alert.summary.contains("PRO → FREE"));

        let old_val = QuotaSnapshot {
            subscription_tier: Some("PRO".into()),
            validation_required: true,
            ide_ineligible: true,
            ..Default::default()
        };
        let new_ok = QuotaSnapshot {
            subscription_tier: Some("PRO".into()),
            validation_required: false,
            ide_ineligible: false,
            ..Default::default()
        };
        let rec = detect_account_status_change("u@example.com", Some(&old_val), &new_ok)
            .expect("must detect recovery");
        assert!(!rec.severe);
        assert!(rec.summary.contains("恢复健康"));

        // loadCodeAssist 临时超时（subscription_tier=None）时应沿用旧 PRO 档位，绝不误报 PRO -> FREE
        let mut lca_timeout_snap = QuotaSnapshot {
            subscription_tier: None,
            raw_tier: None,
            ..Default::default()
        };
        preserve_tier_if_lca_missing(&mut lca_timeout_snap, Some(&old_pro));
        assert_eq!(lca_timeout_snap.subscription_tier.as_deref(), Some("PRO"));
        assert!(
            detect_account_status_change("u@example.com", Some(&old_pro), &lca_timeout_snap)
                .is_none()
        );
    }

    #[test]
    fn preserve_cached_gemini_group_keeps_weekly_and_updates_5h() {
        let old = QuotaSnapshot {
            subscription_tier: Some("PRO".into()),
            fetched_at: 1_796_000_000,
            quota_groups: vec![QuotaGroup {
                display_name: "Gemini Models".into(),
                description: Some("Models within this group: Gemini 4 Carbon, Gemini 4 Neon".into()),
                buckets: vec![
                    QuotaBucket {
                        bucket_id: "gemini-weekly".into(),
                        window: "weekly".into(),
                        remaining_fraction: 0.31,
                        reset_time: "2099-01-01T00:00:00Z".into(),
                        display_name: None,
                    },
                    QuotaBucket {
                        bucket_id: "gemini-5h".into(),
                        window: "5h".into(),
                        remaining_fraction: 0.15,
                        reset_time: "2099-01-01T00:00:00Z".into(),
                        display_name: None,
                    },
                ],
            }],
            ..Default::default()
        };
        let mut new_http_only_claude = QuotaSnapshot {
            subscription_tier: Some("PRO".into()),
            fetched_at: 1_796_003_600,
            models: vec![
                ModelQuota {
                    name: "gemini-3-flash".into(),
                    percentage: 62,
                    reset_time: "2099-01-01T04:00:00Z".into(),
                    display_name: None,
                },
                ModelQuota {
                    name: "claude-opus-5-5-high".into(),
                    percentage: 100,
                    reset_time: String::new(),
                    display_name: None,
                },
            ],
            quota_groups: vec![QuotaGroup {
                display_name: "Claude and GPT models".into(),
                description: Some("Models within this group: Claude Opus 5.5".into()),
                buckets: vec![QuotaBucket {
                    bucket_id: "3p-weekly".into(),
                    window: "weekly".into(),
                    remaining_fraction: 1.0,
                    reset_time: String::new(),
                    display_name: None,
                }],
            }],
            ..Default::default()
        };

        preserve_cached_gemini_group_if_missing(&mut new_http_only_claude, Some(&old));
        assert_eq!(new_http_only_claude.quota_groups.len(), 2);
        assert_eq!(new_http_only_claude.quota_groups[0].display_name, "Gemini Models");
        let w = new_http_only_claude.quota_groups[0]
            .buckets
            .iter()
            .find(|b| b.window == "weekly")
            .unwrap();
        let h = new_http_only_claude.quota_groups[0]
            .buckets
            .iter()
            .find(|b| b.window == "5h")
            .unwrap();
        assert!((w.remaining_fraction - 0.31).abs() < 1e-6);
        assert!((h.remaining_fraction - 0.62).abs() < 1e-6);
    }
}
