use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::core::models::{AccountRecord, DeviceProfile, OAuthToken};

/// 账号凭证导出格式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportFormat {
    /// 标准完整 JSON 数组（含 OAuth Token 与双层设备指纹，可直接被 agy-route / Antigravity Tools / Cockpit Tools 二次导入）
    Json,
    /// 每行一条 `email----refresh_token` 精简文本
    RefreshTokenText,
}

impl ExportFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::RefreshTokenText => "text",
        }
    }

    pub fn from_str_loose(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "json" | "full" => Ok(Self::Json),
            "text" | "txt" | "rt" | "lines" => Ok(Self::RefreshTokenText),
            other => bail!("不支持的导出格式 '{other}'（支持 json / text）"),
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::RefreshTokenText => "txt",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Json => "完整 JSON（含指纹，支持无损重导）",
            Self::RefreshTokenText => "精简文本（email----refresh_token）",
        }
    }
}

/// 账号导出范围筛选。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportScope {
    /// 全部账号
    All,
    /// 仅健康可用账号（排除禁用、封禁、受限、待验证账号）
    HealthyOnly,
}

impl ExportScope {
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "全部账号",
            Self::HealthyOnly => "仅健康可用",
        }
    }
}

/// 可移植的明文账号凭证导出条目（字段名严格对齐 `importer.rs` 与 Antigravity Tools / Cockpit Tools）。
#[derive(Clone, Debug, Serialize)]
pub struct ExportedAccountRecord {
    pub email: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub token: OAuthToken,
    pub device_profile: DeviceProfile,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub notes: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub cli_alias: String,
    pub disabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disabled_reason: Option<String>,
}

impl From<&AccountRecord> for ExportedAccountRecord {
    fn from(acc: &AccountRecord) -> Self {
        Self {
            email: acc.email.clone(),
            name: acc.name.clone(),
            token: acc.token.clone(),
            device_profile: acc.device_profile.clone(),
            notes: acc.notes.clone(),
            cli_alias: acc.cli_alias.clone(),
            disabled: acc.disabled,
            disabled_reason: acc.disabled_reason.clone(),
        }
    }
}

/// 判断账号是否处于健康可导出态（未禁用、含有效 refresh_token、无封禁/受限/待验证异常）。
pub fn is_account_export_healthy(acc: &AccountRecord) -> bool {
    !acc.disabled
        && !acc.token.refresh_token.trim().is_empty()
        && !acc.quota.as_ref().is_some_and(|q| q.has_ide_issue())
}

/// 按给定范围筛选待导出账号（自动过滤缺少 `refresh_token` 的无效条目）。
pub fn filter_accounts_for_export(
    accounts: &[AccountRecord],
    scope: ExportScope,
) -> Vec<AccountRecord> {
    accounts
        .iter()
        .filter(|acc| !acc.token.refresh_token.trim().is_empty())
        .filter(|acc| match scope {
            ExportScope::All => true,
            ExportScope::HealthyOnly => is_account_export_healthy(acc),
        })
        .cloned()
        .collect()
}

/// 将账号列表序列化为目标导出文本内容。
pub fn serialize_accounts_export(
    accounts: &[AccountRecord],
    format: ExportFormat,
) -> Result<String> {
    let valid: Vec<&AccountRecord> = accounts
        .iter()
        .filter(|acc| !acc.token.refresh_token.trim().is_empty())
        .collect();
    if valid.is_empty() {
        bail!("没有可导出的有效账号凭证（需包含非空 refresh_token）");
    }

    match format {
        ExportFormat::Json => {
            let items: Vec<ExportedAccountRecord> =
                valid.into_iter().map(ExportedAccountRecord::from).collect();
            let mut body = serde_json::to_string_pretty(&items)
                .context("序列化账号凭证 JSON 失败")?;
            body.push('\n');
            Ok(body)
        }
        ExportFormat::RefreshTokenText => {
            let mut lines = Vec::with_capacity(valid.len());
            for acc in valid {
                lines.push(format!(
                    "{}----{}",
                    acc.email.trim(),
                    acc.token.refresh_token.trim()
                ));
            }
            let mut body = lines.join("\n");
            body.push('\n');
            Ok(body)
        }
    }
}

/// 生成友好的默认导出文件名（如 `agy-route-accounts-20261212.json`）。
pub fn default_export_filename(format: ExportFormat, single_email: Option<&str>) -> String {
    let date = chrono::Local::now().format("%Y%m%d");
    let ext = format.extension();
    if let Some(email) = single_email.map(str::trim).filter(|s| !s.is_empty()) {
        let safe: String = email
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        format!("agy-route-{safe}-{date}.{ext}")
    } else {
        format!("agy-route-accounts-{date}.{ext}")
    }
}

/// 将导出内容原子落盘到目标路径（Unix 平台限制为 0600 仅当前用户可读）。
pub fn write_accounts_export_file(path: &Path, content: &str) -> Result<()> {
    let path_buf = path.to_path_buf();
    crate::core::keyring_win::atomic_write(&path_buf, content.as_bytes())
        .with_context(|| format!("写入导出文件失败: {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::importer::{parse_accounts_from_json_str, parse_accounts_from_text_report};
    use crate::core::models::QuotaSnapshot;

    fn sample_account(email: &str, rt: &str, disabled: bool, banned: bool) -> AccountRecord {
        let quota = if banned {
            Some(QuotaSnapshot {
                is_forbidden: true,
                ide_ineligible: true,
                ineligible_reason_code: Some("TOS_VIOLATION".into()),
                ..Default::default()
            })
        } else {
            None
        };
        AccountRecord {
            id: uuid::Uuid::new_v4().to_string(),
            email: email.into(),
            name: Some("Tester".into()),
            token: OAuthToken {
                access_token: "ya29.access".into(),
                refresh_token: rt.into(),
                expiry_timestamp: 1_800_000_000,
                id_token: Some("eyJhbGciOiJub25lIn0.eyJlbWFpbCI6InRlc3RAZXhhbXBsZS5jb20ifQ.".into()),
                project_id: Some("proj-1".into()),
                oauth_client_key: Some("antigravity_enterprise".into()),
            },
            bound_proxy_id: Some("p-1".into()),
            browser_profile_dir: None,
            device_profile: DeviceProfile::generate(),
            quota,
            disabled,
            disabled_reason: disabled.then(|| "manual".into()),
            created_at: 1_700_000_000,
            last_used_at: None,
            notes: "主力号".into(),
            cli_alias: "main".into(),
            starred: false,
        }
    }

    #[test]
    fn json_export_roundtrips_cleanly_with_importer() {
        let acc = sample_account("alice@example.com", "1//0g_test_refresh_token_1234567890", false, false);
        let original_mid = acc.device_profile.machine_id.clone();

        let json_text = serialize_accounts_export(&[acc], ExportFormat::Json).unwrap();
        let parsed = parse_accounts_from_json_str(&json_text).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].email, "alice@example.com");
        assert_eq!(parsed[0].token.refresh_token, "1//0g_test_refresh_token_1234567890");
        assert_eq!(parsed[0].token.project_id.as_deref(), Some("proj-1"));
        assert_eq!(
            parsed[0].device_profile.as_ref().map(|d| d.machine_id.as_str()),
            Some(original_mid.as_str())
        );
        assert_eq!(parsed[0].notes.as_deref(), Some("主力号"));
    }

    #[test]
    fn text_export_roundtrips_and_healthy_scope_filters_issues() {
        let ok_acc = sample_account("ok@example.com", "1//0g_valid_rt_1234567890abcdef", false, false);
        let dis_acc = sample_account("dis@example.com", "1//0g_disabled_rt_1234567890abcd", true, false);
        let ban_acc = sample_account("ban@example.com", "1//0g_banned_rt_1234567890abcdef", false, true);

        let all = vec![ok_acc, dis_acc, ban_acc];
        let healthy = filter_accounts_for_export(&all, ExportScope::HealthyOnly);
        assert_eq!(healthy.len(), 1);
        assert_eq!(healthy[0].email, "ok@example.com");

        let txt = serialize_accounts_export(&healthy, ExportFormat::RefreshTokenText).unwrap();
        assert_eq!(txt.trim(), "ok@example.com----1//0g_valid_rt_1234567890abcdef");
        let rep = parse_accounts_from_text_report(&txt, None).unwrap();
        assert_eq!(rep.accounts.len(), 1);
        assert_eq!(rep.accounts[0].email, "ok@example.com");
    }
}
