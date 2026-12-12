//! ACP 账号零锁隔离 Profile 引擎：
//!
//! 基于 `agy 1.5` 实测机制，彻底绕开系统全局 Keyring（Windows Credential Manager / macOS Keychain），
//! 为每个账号准备独立的 `GEMINI_HOME`（`<data_dir>/acp-profiles/<account_id>/`）：
//! 1. 经账号专属 `:109XX` 代理预刷新 OAuth 令牌并原子写入 3 个文件：
//!    - `antigravity-acp/settings.json`
//!    - `antigravity-acp/cache/acp-auth-state.json`
//!    - `antigravity-acp/antigravity-oauth-token`
//! 2. 注入 `SSH_CONNECTION=127.0.0.1 0 127.0.0.1 0` + `GEMINI_HOME=<profile_dir>` +
//!    `AGY_ACP_FORCE_FILE_STORAGE=1` + `HTTP_PROXY=HTTPS_PROXY=ALL_PROXY=http://127.0.0.1:<port>`，
//!    彻底规避 `python-socks` 报错与系统 Keyring 竞争；
//! 3. Windows 下以 Directory Junction 继承真实 `~/.gemini` 的全局 Skills，并受控同步 `AGENTS.md` /
//!    `GEMINI.md` / `config/skills.json` / `config/mcp_config.json`；
//! 4. 退出或空闲时自动检测 `antigravity-oauth-token` 是否被 `agy` 刷新，若有更新则安全回写 DB。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::{DateTime, FixedOffset, Local, TimeZone, Utc};
use serde::{Deserialize, Serialize};

use crate::bridge::probe::ProxyTarget;
use crate::core::keyring_win::atomic_write;
use crate::core::models::{AccountRecord, AppSettings, OAuthToken, ProxyNode};
use crate::core::oauth::{ensure_fresh_token_via_target, normalize_expiry_secs};
use crate::core::storage::Store;

/// 启动 `agy acp` 前必须从子进程环境中清除的宿主机变量（防止污染 OAuth 认证、代理或 Electron 崩溃日志）。
const SCRUB_ENV_KEYS_UPPER: &[&str] = &[
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "GOOGLE_CLOUD_PROJECT",
    "GOOGLE_CLOUD_LOCATION",
    "GOOGLE_CLOUD_QUOTA_PROJECT",
    "GOOGLE_GENAI_USE_VERTEXAI",
    "GCLOUD_PROJECT",
    "CLOUDSDK_CORE_PROJECT",
    "AGY_ACP_CCPA_PROJECT",
    "AGY_ACP_ENABLE_OAUTH",
    "GEMINI_HOME",
    "AGY_ACP_FORCE_FILE_STORAGE",
    "AGY_CLI_DISABLE_AUTO_UPDATE",
    "PYTHONUNBUFFERED",
    "ELECTRON_RUN_AS_NODE",
    "CHROME_CRASHPAD_PIPE_NAME",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "NODE_USE_ENV_PROXY",
    "ANTIGRAVITY_LS_ADDRESS",
    "ANTIGRAVITY_CSRF_TOKEN",
];

const USER_CONFIG_COPY_FILES: &[&[&str]] = &[
    &["AGENTS.md"],
    &["GEMINI.md"],
    &["config", "skills.json"],
    &["config", "mcp_config.json"],
];

const USER_SKILL_REL_DIRS: &[&[&str]] = &[
    &["config", "skills"],
    &["antigravity-cli", "skills"],
];

/// `antigravity-acp/antigravity-oauth-token` 实测 JSON 结构。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AcpOAuthTokenFile {
    pub token: AcpInnerToken,
    pub auth_method: String,
    pub id_token_email: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AcpInnerToken {
    pub access_token: String,
    pub token_type: String,
    pub refresh_token: String,
    pub expiry: String,
    pub expires_in: i64,
}

#[derive(Clone, Debug)]
pub struct PreparedAcpProfile {
    pub account_id: String,
    pub account_email: String,
    pub account_alias: String,
    pub proxy_name: String,
    pub proxy_port: u16,
    pub gemini_home: PathBuf,
    pub token_file_path: PathBuf,
    pub env_vars: BTreeMap<String, String>,
    pub args: Vec<String>,
}

/// 返回指定账号的独立 ACP `GEMINI_HOME` 目录：`<data_dir>/acp-profiles/<safe_id>`。
pub fn acp_profile_dir(data_dir: &Path, account_id: &str) -> PathBuf {
    let safe_id: String = account_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    data_dir.join("acp-profiles").join(if safe_id.is_empty() {
        "default".to_string()
    } else {
        safe_id
    })
}

/// 将 `OAuthToken` + `email` 编码为 `agy acp` 识别的 `antigravity-oauth-token` 文件结构。
pub fn build_acp_token_file(token: &OAuthToken, email: &str) -> AcpOAuthTokenFile {
    let exp_secs = normalize_expiry_secs(token.expiry_timestamp);
    let now_secs = Utc::now().timestamp();
    let effective_exp = if exp_secs > now_secs {
        exp_secs
    } else {
        now_secs + 3599
    };
    let expires_in = (effective_exp - now_secs).clamp(60, 7200);
    let expiry_dt = Local
        .timestamp_opt(effective_exp, 0)
        .single()
        .unwrap_or_else(Local::now);
    AcpOAuthTokenFile {
        token: AcpInnerToken {
            access_token: token.access_token.clone(),
            token_type: "Bearer".to_string(),
            refresh_token: token.refresh_token.clone(),
            expiry: expiry_dt.to_rfc3339(),
            expires_in,
        },
        auth_method: "consumer".to_string(),
        id_token_email: email.to_string(),
    }
}

/// 将 `antigravity-oauth-token` 三个隔离认证文件原子写入 `gemini_home`。
pub fn write_isolated_auth_files(
    gemini_home: &Path,
    token: &OAuthToken,
    email: &str,
) -> Result<PathBuf> {
    let acp_dir = gemini_home.join("antigravity-acp");
    let cache_dir = acp_dir.join("cache");
    std::fs::create_dir_all(&cache_dir)
        .with_context(|| format!("创建 ACP 隔离目录失败: {}", cache_dir.display()))?;

    let settings_path = acp_dir.join("settings.json");
    let settings_bytes = br#"{"auth":{"type":"oauth-personal"}}"#;
    atomic_write(&settings_path, settings_bytes)?;

    let auth_state_path = cache_dir.join("acp-auth-state.json");
    let auth_state_bytes = br#"{"methodId":"oauth-personal"}"#;
    atomic_write(&auth_state_path, auth_state_bytes)?;

    let token_file = build_acp_token_file(token, email);
    let token_bytes = serde_json::to_vec(&token_file).context("序列化 ACP 令牌文件失败")?;
    let token_path = acp_dir.join("antigravity-oauth-token");
    atomic_write(&token_path, &token_bytes)?;

    Ok(token_path)
}

/// 构造启动 `agy.exe acp` 所需的纯净环境变量集合（按大小写去重并注入隔离变量与可选 HTTP 代理）。
pub fn build_acp_spawn_env(
    gemini_home: &Path,
    local_http_port: u16,
    ide_force_http1: bool,
) -> BTreeMap<String, String> {
    let url = format!("http://127.0.0.1:{local_http_port}");
    build_acp_spawn_env_with_proxy(gemini_home, Some(&url), ide_force_http1)
}

/// 构造启动 `agy.exe acp` 所需的纯净环境变量集合（`proxy_url = None` 时不注入任何代理变量，走系统网络/直连）。
pub fn build_acp_spawn_env_with_proxy(
    gemini_home: &Path,
    proxy_url: Option<&str>,
    ide_force_http1: bool,
) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    for (k, v) in std::env::vars() {
        let upper = k.to_ascii_uppercase();
        if SCRUB_ENV_KEYS_UPPER.contains(&upper.as_str()) {
            continue;
        }
        if upper.starts_with("ANTIGRAVITY_SIDECAR_")
            || upper.starts_with("AGY_PROXY_")
            || upper.starts_with("AGY_RELAUNCH_")
        {
            continue;
        }
        env.insert(k, v);
    }

    // 关键：agy 1.5 仅在判定处于 SSH 环境时才会跳过系统全局 Keyring 并改走独立文件令牌！
    env.insert(
        "SSH_CONNECTION".to_string(),
        "127.0.0.1 0 127.0.0.1 0".to_string(),
    );
    env.insert(
        "GEMINI_HOME".to_string(),
        gemini_home.to_string_lossy().to_string(),
    );
    env.insert("AGY_ACP_FORCE_FILE_STORAGE".to_string(), "1".to_string());
    env.insert("AGY_CLI_DISABLE_AUTO_UPDATE".to_string(), "true".to_string());
    env.insert("PYTHONUNBUFFERED".to_string(), "1".to_string());

    if let Some(http_proxy) = proxy_url.map(str::trim).filter(|s| !s.is_empty()) {
        let no_proxy = "localhost,127.0.0.1,::1".to_string();
        // 必须使用 http:// 代理，避免 agy 内置 Python 报 python-socks is required 错误
        env.insert("HTTP_PROXY".to_string(), http_proxy.to_string());
        env.insert("HTTPS_PROXY".to_string(), http_proxy.to_string());
        env.insert("ALL_PROXY".to_string(), http_proxy.to_string());
        env.insert("NO_PROXY".to_string(), no_proxy);
        env.insert("NODE_USE_ENV_PROXY".to_string(), "1".to_string());
    }

    if ide_force_http1 {
        env.insert("GODEBUG".to_string(), "http2client=0".to_string());
    }

    env
}

/// 构造 `agy.exe acp` 启动参数列表。
/// 注意：`--app-data-dir` 必须传相对子目录名 `"antigravity-acp"`，否则 agy 1.5 仍会将其拼在 `--gemini-dir` 之下。
pub fn build_acp_spawn_args(
    gemini_home: &Path,
    dangerously_skip_permissions: bool,
    extra_args: &[String],
) -> Vec<String> {
    let mut args = vec![
        "acp".to_string(),
        "--gemini-dir".to_string(),
        gemini_home.to_string_lossy().to_string(),
        "--app-data-dir".to_string(),
        "antigravity-acp".to_string(),
    ];
    if dangerously_skip_permissions {
        args.push("--dangerously-skip-permissions".to_string());
    }
    for arg in extra_args {
        args.push(arg.clone());
    }
    args
}

/// 将真实用户 `~/.gemini` 下的全局 Skills、Rules 与 MCP 配置继承进隔离 `gemini_home`。
/// 失败仅静默忽略，绝不阻断 ACP 启动。
pub fn sync_user_gemini_customizations(gemini_home: &Path, user_home: Option<&Path>) {
    let Some(home) = user_home.map(PathBuf::from).or_else(dirs::home_dir) else {
        return;
    };
    let user_gemini = home.join(".gemini");
    if !user_gemini.is_dir() {
        return;
    }

    // 1. 链接全局 Skills 目录（Windows 下用 Directory Junction，免管理员权限）
    for segments in USER_SKILL_REL_DIRS {
        let mut src = user_gemini.clone();
        let mut dst = gemini_home.to_path_buf();
        for seg in *segments {
            src.push(seg);
            dst.push(seg);
        }
        if !src.is_dir() {
            continue;
        }
        if dst.exists() || dst.symlink_metadata().is_ok() {
            continue;
        }
        if let Some(parent) = dst.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = create_dir_link(&src, &dst);
    }

    // 2. 拷贝全局 Rules / MCP 配置文件（若源文件存在且内容变更则刷新）
    for segments in USER_CONFIG_COPY_FILES {
        let mut src = user_gemini.clone();
        let mut dst = gemini_home.to_path_buf();
        for seg in *segments {
            src.push(seg);
            dst.push(seg);
        }
        let Ok(src_bytes) = std::fs::read(&src) else {
            continue;
        };
        if let Ok(dst_bytes) = std::fs::read(&dst) {
            if dst_bytes == src_bytes {
                continue;
            }
        }
        if let Some(parent) = dst.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = atomic_write(&dst, &src_bytes);
    }
}

#[cfg(windows)]
fn create_dir_link(target: &Path, link: &Path) -> Result<()> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let status = std::process::Command::new("cmd")
        .args([
            "/C",
            "mklink",
            "/J",
            &link.to_string_lossy(),
            &target.to_string_lossy(),
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()?;
    if !status.success() {
        anyhow::bail!("mklink /J 返回非零退出码");
    }
    Ok(())
}

#[cfg(not(windows))]
fn create_dir_link(target: &Path, link: &Path) -> Result<()> {
    std::os::unix::fs::symlink(target, link)?;
    Ok(())
}

/// 完整准备一个账号的独立 ACP 运行环境（通用出站目标版本，支持代理出口关闭后走前置代理 / 直连）。
#[allow(clippy::too_many_arguments)]
pub async fn prepare_acp_profile_for_target(
    store: &Store,
    account: &AccountRecord,
    proxy_name: String,
    proxy_port: u16,
    http_target: &ProxyTarget,
    spawn_proxy_url: Option<&str>,
    settings: &AppSettings,
    dangerously_skip_permissions: bool,
    extra_args: &[String],
) -> Result<PreparedAcpProfile> {
    let (fresh_token, refreshed) =
        ensure_fresh_token_via_target(&account.token, http_target).await?;
    if refreshed {
        let _ = store.update_account_token_only(&account.id, &fresh_token);
    }

    let gemini_home = acp_profile_dir(store.data_dir(), &account.id);
    let token_file_path = write_isolated_auth_files(&gemini_home, &fresh_token, &account.email)?;
    sync_user_gemini_customizations(&gemini_home, None);

    let env_vars =
        build_acp_spawn_env_with_proxy(&gemini_home, spawn_proxy_url, settings.ide_force_http1);
    let args = build_acp_spawn_args(&gemini_home, dangerously_skip_permissions, extra_args);

    Ok(PreparedAcpProfile {
        account_id: account.id.clone(),
        account_email: account.email.clone(),
        account_alias: account.cli_alias.clone(),
        proxy_name,
        proxy_port,
        gemini_home,
        token_file_path,
        env_vars,
        args,
    })
}

/// 完整准备一个账号的独立 ACP 运行环境：
/// 1. 经账号专属 `:109XX` HTTP 代理预刷新即将过期的 OAuth 令牌并回写 DB；
/// 2. 原子写入 3 个隔离认证文件；
/// 3. 继承全局 Skills / Rules / MCP 配置；
/// 4. 生成纯净子进程环境变量与启动参数。
pub async fn prepare_acp_profile(
    store: &Store,
    account: &AccountRecord,
    proxy: &ProxyNode,
    settings: &AppSettings,
    dangerously_skip_permissions: bool,
    extra_args: &[String],
) -> Result<PreparedAcpProfile> {
    let proxy_port = proxy.effective_port();
    let url = format!("http://127.0.0.1:{proxy_port}");
    prepare_acp_profile_for_target(
        store,
        account,
        proxy.name.clone(),
        proxy_port,
        &ProxyTarget::LocalPort(proxy_port),
        Some(&url),
        settings,
        dangerously_skip_permissions,
        extra_args,
    )
    .await
}

/// 若 `agy acp` 在长会话中自动刷新了隔离目录里的 `antigravity-oauth-token`，
/// 将更新后的 `access_token` / `expiry` 安全回写到 `Store`（仅更新 token 列，绝不覆盖备注/配额）。
pub fn sync_refreshed_token_back(store: &Store, account_id: &str, token_file_path: &Path) -> bool {
    let Ok(raw) = std::fs::read_to_string(token_file_path) else {
        return false;
    };
    let Ok(parsed) = serde_json::from_str::<AcpOAuthTokenFile>(&raw) else {
        return false;
    };
    if parsed.token.access_token.trim().is_empty() {
        return false;
    }
    let Ok(Some(acc)) = store.get_account(account_id) else {
        return false;
    };
    if acc.token.access_token == parsed.token.access_token {
        return false;
    }

    let parsed_exp = DateTime::<FixedOffset>::parse_from_rfc3339(parsed.token.expiry.trim())
        .map(|dt| dt.timestamp())
        .unwrap_or_else(|_| Utc::now().timestamp() + parsed.token.expires_in.max(60));
    let mut next = acc.token.clone();
    next.access_token = parsed.token.access_token;
    if !parsed.token.refresh_token.trim().is_empty() {
        next.refresh_token = parsed.token.refresh_token;
    }
    next.expiry_timestamp = parsed_exp;
    store.update_account_token_only(account_id, &next).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn sample_token() -> OAuthToken {
        OAuthToken {
            access_token: "ya29.test_access_token".to_string(),
            refresh_token: "1//test_refresh_token".to_string(),
            expiry_timestamp: Utc::now().timestamp() + 3000,
            id_token: None,
            project_id: None,
            oauth_client_key: None,
        }
    }

    #[test]
    fn write_isolated_auth_files_produces_exact_agy_schema() {
        let tmp = std::env::temp_dir().join(format!("agy_acp_prof_test_{}", Uuid::new_v4()));
        let token = sample_token();
        let token_path = write_isolated_auth_files(&tmp, &token, "demo@example.com").unwrap();

        assert!(tmp.join("antigravity-acp").join("settings.json").is_file());
        assert!(
            tmp.join("antigravity-acp")
                .join("cache")
                .join("acp-auth-state.json")
                .is_file()
        );
        assert!(token_path.is_file());

        let parsed: AcpOAuthTokenFile =
            serde_json::from_str(&std::fs::read_to_string(&token_path).unwrap()).unwrap();
        assert_eq!(parsed.token.access_token, "ya29.test_access_token");
        assert_eq!(parsed.token.refresh_token, "1//test_refresh_token");
        assert_eq!(parsed.token.token_type, "Bearer");
        assert_eq!(parsed.auth_method, "consumer");
        assert_eq!(parsed.id_token_email, "demo@example.com");
        assert!(DateTime::parse_from_rfc3339(&parsed.token.expiry).is_ok());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn build_acp_spawn_env_sets_ssh_file_storage_and_http_proxy() {
        let dir = PathBuf::from(r"C:\tmp\acp-prof-1");
        let env = build_acp_spawn_env(&dir, 10905, true);
        assert_eq!(
            env.get("SSH_CONNECTION").map(String::as_str),
            Some("127.0.0.1 0 127.0.0.1 0")
        );
        assert_eq!(
            env.get("AGY_ACP_FORCE_FILE_STORAGE").map(String::as_str),
            Some("1")
        );
        assert_eq!(
            env.get("GEMINI_HOME").map(String::as_str),
            Some(r"C:\tmp\acp-prof-1")
        );
        assert_eq!(
            env.get("HTTP_PROXY").map(String::as_str),
            Some("http://127.0.0.1:10905")
        );
        assert_eq!(
            env.get("HTTPS_PROXY").map(String::as_str),
            Some("http://127.0.0.1:10905")
        );
        assert_eq!(
            env.get("ALL_PROXY").map(String::as_str),
            Some("http://127.0.0.1:10905")
        );
        assert_eq!(env.get("GODEBUG").map(String::as_str), Some("http2client=0"));
        assert!(!env.contains_key("GEMINI_API_KEY"));
        assert!(!env.contains_key("GOOGLE_API_KEY"));
    }

    #[test]
    fn sync_user_gemini_customizations_copies_rules_and_mcp() {
        let tmp = std::env::temp_dir().join(format!("agy_acp_sync_test_{}", Uuid::new_v4()));
        let fake_home = tmp.join("home");
        let profile = tmp.join("profile");
        std::fs::create_dir_all(fake_home.join(".gemini").join("config")).unwrap();
        std::fs::write(fake_home.join(".gemini").join("GEMINI.md"), "# User Rule").unwrap();
        std::fs::write(
            fake_home.join(".gemini").join("config").join("mcp_config.json"),
            r#"{"mcpServers":{}}"#,
        )
        .unwrap();

        sync_user_gemini_customizations(&profile, Some(&fake_home));

        assert_eq!(
            std::fs::read_to_string(profile.join("GEMINI.md")).unwrap(),
            "# User Rule"
        );
        assert_eq!(
            std::fs::read_to_string(profile.join("config").join("mcp_config.json")).unwrap(),
            r#"{"mcpServers":{}}"#
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
