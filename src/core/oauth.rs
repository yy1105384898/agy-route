use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};
use tokio::time::timeout;
use url::Url;

use crate::bridge::probe::{ProxyTarget, build_http_client_for_target};
use crate::core::models::OAuthToken;

// 官方内置个人版客户端（与 Antigravity / agy 一致）
pub const PERSONAL_CLIENT_KEY: &str = "antigravity_enterprise";
const PERSONAL_CLIENT_ID: &str =
    "1071006060591-tmhssin2h21lcre235vtolojh4g403ep.apps.googleusercontent.com";
const PERSONAL_CLIENT_SECRET: &str = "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";

// 官方 GCP / Vertex 企业客户端
pub const GCP_CLIENT_KEY: &str = "antigravity_gcp";
const GCP_CLIENT_ID: &str =
    "884354919052-36trc1jjb3tguiac32ov6cod268c5blh.apps.googleusercontent.com";
const GCP_CLIENT_SECRET: &str = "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";

// 官方 agy CLI 2.x 专用客户端
pub const AGY_CLI_CLIENT_KEY: &str = "antigravity_cli";
const AGY_CLI_CLIENT_ID: &str =
    "1098991175725-mdu1oe5cbbe1ckggsebobh94toiap657.apps.googleusercontent.com";
const AGY_CLI_CLIENT_SECRET: &str = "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";

const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const USERINFO_URL: &str = "https://www.googleapis.com/oauth2/v2/userinfo";
const NATIVE_OAUTH_UA: &str = "vscode/1.X.X (Antigravity/4.3.0)";
const TOKEN_REFRESH_SKEW_SECS: i64 = 900;

pub const OAUTH_SCOPES: &[&str] = &[
    "openid",
    "https://www.googleapis.com/auth/cloud-platform",
    "https://www.googleapis.com/auth/userinfo.email",
    "https://www.googleapis.com/auth/userinfo.profile",
    "https://www.googleapis.com/auth/cclog",
    "https://www.googleapis.com/auth/experimentsandconfigs",
];

#[derive(Clone, Debug)]
pub struct OAuthClientSpec {
    pub key: &'static str,
    pub client_id: &'static str,
    pub client_secret: &'static str,
}

pub fn resolve_client(client_key: Option<&str>) -> OAuthClientSpec {
    let lower = client_key.unwrap_or(PERSONAL_CLIENT_KEY).trim().to_ascii_lowercase();
    if lower == AGY_CLI_CLIENT_KEY || lower.contains("cli") || lower.contains("agy") {
        OAuthClientSpec {
            key: AGY_CLI_CLIENT_KEY,
            client_id: AGY_CLI_CLIENT_ID,
            client_secret: AGY_CLI_CLIENT_SECRET,
        }
    } else if lower == GCP_CLIENT_KEY || lower.contains("gcp") || lower.contains("vertex") {
        OAuthClientSpec {
            key: GCP_CLIENT_KEY,
            client_id: GCP_CLIENT_ID,
            client_secret: GCP_CLIENT_SECRET,
        }
    } else {
        OAuthClientSpec {
            key: PERSONAL_CLIENT_KEY,
            client_id: PERSONAL_CLIENT_ID,
            client_secret: PERSONAL_CLIENT_SECRET,
        }
    }
}

pub fn is_gcp_enterprise_client(client_key: Option<&str>) -> bool {
    let lower = client_key.unwrap_or_default().trim().to_ascii_lowercase();
    lower == GCP_CLIENT_KEY || lower.contains("gcp") || lower.contains("vertex")
}

#[derive(Debug, Deserialize)]
struct TokenApiResponse {
    access_token: String,
    expires_in: i64,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    id_token: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct GoogleUserInfo {
    pub email: String,
    pub name: Option<String>,
    pub given_name: Option<String>,
    pub family_name: Option<String>,
}

impl GoogleUserInfo {
    pub fn display_name(&self) -> Option<String> {
        if let Some(n) = &self.name {
            if !n.trim().is_empty() {
                return Some(n.trim().to_string());
            }
        }
        match (&self.given_name, &self.family_name) {
            (Some(g), Some(f)) => Some(format!("{} {}", g.trim(), f.trim())),
            (Some(g), None) => Some(g.trim().to_string()),
            (None, Some(f)) => Some(f.trim().to_string()),
            (None, None) => None,
        }
    }
}

pub struct PreparedOAuthFlow {
    pub auth_url: String,
    pub redirect_uri: String,
    pub state: String,
    pub client_key: &'static str,
    pub cancel_tx: watch::Sender<bool>,
    code_rx: mpsc::Receiver<Result<String>>,
}

impl Drop for PreparedOAuthFlow {
    fn drop(&mut self) {
        let _ = self.cancel_tx.send(true);
    }
}

impl PreparedOAuthFlow {
    /// 阻塞等待浏览器回环回调返回 `authorization_code`（最长 5 分钟，支持取消）。
    pub async fn wait_for_code(mut self) -> Result<String> {
        let res = timeout(Duration::from_secs(300), self.code_rx.recv())
            .await
            .map_err(|_| anyhow!("等待浏览器 OAuth 回调超时 (5 分钟)"))?;
        let _ = self.cancel_tx.send(true);
        match res {
            Some(inner) => inner,
            None => bail!("OAuth 回调监听已取消"),
        }
    }
}

const SUCCESS_HTML: &str = "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nConnection: close\r\n\r\n\
<html><body style='font-family:sans-serif;text-align:center;padding:48px'>\
<h2 style='color:#10b981'>授权成功</h2>\
<p>已收到 Google 授权码，正在通过专属出口代理换取令牌，可关闭此页面返回 agy-route。</p>\
<script>setTimeout(()=>window.close(),1800)</script></body></html>";

const FAIL_HTML: &str = "HTTP/1.1 400 Bad Request\r\nContent-Type: text/html; charset=utf-8\r\nConnection: close\r\n\r\n\
<html><body style='font-family:sans-serif;text-align:center;padding:48px'>\
<h2 style='color:#ef4444'>授权未完成</h2>\
<p>未获取到有效授权码或 state 校验失败，请返回 agy-route 重试。</p></body></html>";

/// 启动双栈（`[::1]` + `127.0.0.1`）临时本地回环监听并生成授权 URL。
pub async fn prepare_oauth_flow(client_key: Option<&str>) -> Result<PreparedOAuthFlow> {
    let spec = resolve_client(client_key);
    let mut ipv6_listener: Option<TcpListener> = None;
    let mut ipv4_listener: Option<TcpListener> = None;
    let port: u16;

    match TcpListener::bind("[::1]:0").await {
        Ok(l6) => {
            port = l6.local_addr()?.port();
            ipv6_listener = Some(l6);
            if let Ok(l4) = TcpListener::bind(format!("127.0.0.1:{port}")).await {
                ipv4_listener = Some(l4);
            }
        }
        Err(_) => {
            let l4 = TcpListener::bind("127.0.0.1:0")
                .await
                .context("绑定本地 OAuth 回调端口失败")?;
            port = l4.local_addr()?.port();
            ipv4_listener = Some(l4);
            if let Ok(l6) = TcpListener::bind(format!("[::1]:{port}")).await {
                ipv6_listener = Some(l6);
            }
        }
    }

    let redirect_uri = match (ipv4_listener.is_some(), ipv6_listener.is_some()) {
        (true, true) => format!("http://localhost:{port}/oauth-callback"),
        (true, false) => format!("http://127.0.0.1:{port}/oauth-callback"),
        (false, true) => format!("http://[::1]:{port}/oauth-callback"),
        (false, false) => bail!("无法绑定任何本地回环监听"),
    };

    let state = uuid::Uuid::new_v4().to_string();
    let scopes = OAUTH_SCOPES.join(" ");
    let auth_url = Url::parse_with_params(
        AUTH_URL,
        &[
            ("client_id", spec.client_id),
            ("redirect_uri", redirect_uri.as_str()),
            ("response_type", "code"),
            ("scope", scopes.as_str()),
            ("access_type", "offline"),
            ("prompt", "consent"),
            ("include_granted_scopes", "true"),
            ("state", state.as_str()),
        ],
    )?
    .to_string();

    let (cancel_tx, cancel_rx) = watch::channel(false);
    let (code_tx, code_rx) = mpsc::channel::<Result<String>>(1);

    for listener in [ipv4_listener, ipv6_listener].into_iter().flatten() {
        let mut crx = cancel_rx.clone();
        let tx = code_tx.clone();
        let expected_state = state.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    res = crx.changed() => {
                        if res.is_err() || *crx.borrow() { break; }
                    }
                    accepted = listener.accept() => {
                        let Ok((mut stream, _)) = accepted else { break; };
                        let mut buf = [0u8; 4096];
                        let n = match timeout(Duration::from_secs(5), stream.read(&mut buf)).await {
                            Ok(Ok(n)) if n > 0 => n,
                            _ => continue,
                        };
                        let req_str = String::from_utf8_lossy(&buf[..n]);
                        let first_line = req_str.lines().next().unwrap_or_default();
                        let path = first_line.split_whitespace().nth(1).unwrap_or_default();
                        if !path.starts_with("/oauth-callback") {
                            let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n").await;
                            continue;
                        }
                        match parse_callback_query(path, &expected_state) {
                            Ok(code) => {
                                let _ = stream.write_all(SUCCESS_HTML.as_bytes()).await;
                                let _ = tx.send(Ok(code)).await;
                                break;
                            }
                            Err(e) => {
                                let _ = stream.write_all(FAIL_HTML.as_bytes()).await;
                                let _ = tx.send(Err(e)).await;
                                break;
                            }
                        }
                    }
                }
            }
        });
    }

    Ok(PreparedOAuthFlow {
        auth_url,
        redirect_uri,
        state,
        client_key: spec.key,
        cancel_tx,
        code_rx,
    })
}

fn parse_callback_query(path: &str, expected_state: &str) -> Result<String> {
    let full = format!("http://localhost{path}");
    let url = Url::parse(&full)?;
    let mut code = None;
    let mut state = None;
    let mut err = None;
    for (k, v) in url.query_pairs() {
        match k.as_ref() {
            "code" => code = Some(v.into_owned()),
            "state" => state = Some(v.into_owned()),
            "error" => err = Some(v.into_owned()),
            _ => {}
        }
    }
    if let Some(e) = err {
        bail!("Google OAuth 返回错误: {e}");
    }
    if state.as_deref() != Some(expected_state) {
        bail!("OAuth state 校验不匹配");
    }
    code.filter(|c| !c.is_empty())
        .ok_or_else(|| anyhow!("回调参数缺少 code"))
}

fn is_transient_status(status: Option<reqwest::StatusCode>) -> bool {
    match status {
        None => true,
        Some(s) if s.is_server_error() => true,
        Some(s) if s == reqwest::StatusCode::TOO_MANY_REQUESTS => true,
        _ => false,
    }
}

/// 经指定出站目标（账号桥接端口 / 前置代理 / 直连）用 `authorization_code` 换取令牌。
pub async fn exchange_code_via_target(
    code: &str,
    redirect_uri: &str,
    client_key: Option<&str>,
    target: &ProxyTarget,
) -> Result<OAuthToken> {
    let spec = resolve_client(client_key);
    let client = build_http_client_for_target(target, 30)?;
    let target_label = target.display_label();

    let params = [
        ("client_id", spec.client_id),
        ("client_secret", spec.client_secret),
        ("code", code),
        ("redirect_uri", redirect_uri),
        ("grant_type", "authorization_code"),
    ];

    let mut last_err = None;
    for attempt in 0..3 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_millis(800 * attempt as u64)).await;
        }
        let resp = match client
            .post(TOKEN_URL)
            .header(reqwest::header::USER_AGENT, NATIVE_OAUTH_UA)
            .form(&params)
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                last_err = Some(anyhow!("经 {target_label} 换码网络失败: {e}"));
                continue;
            }
        };
        let status = resp.status();
        if status.is_success() {
            let body: TokenApiResponse = resp.json().await.context("解析换码响应失败")?;
            let refresh_token = body
                .refresh_token
                .filter(|s| !s.is_empty())
                .ok_or_else(|| anyhow!("Google 未返回 refresh_token，请撤销旧授权后重试"))?;
            let now = chrono::Utc::now().timestamp();
            return Ok(OAuthToken {
                access_token: body.access_token,
                refresh_token,
                expiry_timestamp: now + body.expires_in.max(60),
                id_token: body.id_token,
                project_id: None,
                oauth_client_key: Some(spec.key.to_string()),
            });
        }
        let text = resp.text().await.unwrap_or_default();
        last_err = Some(anyhow!("换码失败 HTTP {status}: {text}"));
        if !is_transient_status(Some(status)) {
            break;
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow!("换码失败")))
}

/// 强制通过指定本地桥接端口用 `authorization_code` 换取令牌（含瞬态网络/5xx/429 有限重试）。
pub async fn exchange_code_via_bridge(
    code: &str,
    redirect_uri: &str,
    client_key: Option<&str>,
    local_port: u16,
) -> Result<OAuthToken> {
    exchange_code_via_target(
        code,
        redirect_uri,
        client_key,
        &ProxyTarget::LocalPort(local_port),
    )
    .await
}

/// 经指定出站目标拉取 Google 用户邮箱与姓名。
pub async fn fetch_userinfo_via_target(
    access_token: &str,
    target: &ProxyTarget,
) -> Result<GoogleUserInfo> {
    let client = build_http_client_for_target(target, 15)?;
    let target_label = target.display_label();
    let resp = client
        .get(USERINFO_URL)
        .bearer_auth(access_token)
        .send()
        .await
        .with_context(|| format!("经 {target_label} 拉取 userinfo 失败"))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        bail!("拉取 userinfo 失败 HTTP {status}: {text}");
    }
    resp.json::<GoogleUserInfo>()
        .await
        .context("解析 userinfo JSON 失败")
}

/// 强制通过指定本地桥接端口拉取 Google 用户邮箱与姓名（与 Antigravity Tools `get_user_info` 一致）。
pub async fn fetch_userinfo_via_bridge(
    access_token: &str,
    local_port: u16,
) -> Result<GoogleUserInfo> {
    fetch_userinfo_via_target(access_token, &ProxyTarget::LocalPort(local_port)).await
}

/// 经指定出站目标刷新 `access_token`。
pub async fn refresh_access_token_via_target(
    token: &OAuthToken,
    target: &ProxyTarget,
) -> Result<OAuthToken> {
    if token.refresh_token.trim().is_empty() {
        bail!("缺少 refresh_token，无法刷新");
    }
    let client = build_http_client_for_target(target, 25)?;
    let target_label = target.display_label();
    let primary = resolve_client(token.oauth_client_key.as_deref());
    let mut candidates = vec![primary.clone()];
    for k in [PERSONAL_CLIENT_KEY, AGY_CLI_CLIENT_KEY, GCP_CLIENT_KEY] {
        if candidates.iter().all(|c| c.key != k) {
            candidates.push(resolve_client(Some(k)));
        }
    }

    let mut last_err = None;
    for spec in candidates {
        let params = [
            ("client_id", spec.client_id),
            ("client_secret", spec.client_secret),
            ("refresh_token", token.refresh_token.as_str()),
            ("grant_type", "refresh_token"),
        ];
        let resp = match client
            .post(TOKEN_URL)
            .header(reqwest::header::USER_AGENT, NATIVE_OAUTH_UA)
            .form(&params)
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                last_err = Some(anyhow!("经 {target_label} 刷新 Token 网络失败: {e}"));
                continue;
            }
        };
        let status = resp.status();
        if status.is_success() {
            let body: TokenApiResponse = resp.json().await.context("解析刷新响应失败")?;
            let now = chrono::Utc::now().timestamp();
            return Ok(OAuthToken {
                access_token: body.access_token,
                refresh_token: body
                    .refresh_token
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| token.refresh_token.clone()),
                expiry_timestamp: now + body.expires_in.max(60),
                id_token: body.id_token.or_else(|| token.id_token.clone()),
                project_id: token.project_id.clone(),
                oauth_client_key: Some(spec.key.to_string()),
            });
        }
        let text = resp.text().await.unwrap_or_default();
        let lower = text.to_ascii_lowercase();
        last_err = Some(anyhow!(
            "刷新 Token 失败 ({}, HTTP {status}): {text}",
            spec.key
        ));
        // 与 Antigravity Tools `is_client_mismatch_error` 一致：仅在 client 不匹配时才尝试其他 client，
        // 遇到 invalid_grant 立即中止，绝不拿其他 client_id 乱撞。
        if !lower.contains("unauthorized_client") && !lower.contains("invalid_client") {
            break;
        }
    }

    Err(last_err.unwrap_or_else(|| anyhow!("刷新 Token 失败")))
}

/// 强制通过账号专属本地桥接端口刷新 `access_token`。
pub async fn refresh_access_token_via_bridge(
    token: &OAuthToken,
    local_port: u16,
) -> Result<OAuthToken> {
    refresh_access_token_via_target(token, &ProxyTarget::LocalPort(local_port)).await
}

/// 将可能是秒级或毫秒级的过期时间戳统一归一化为 Unix 秒级时间戳。
pub fn normalize_expiry_secs(ts: i64) -> i64 {
    if ts > 10_000_000_000 {
        ts / 1000
    } else {
        ts
    }
}

/// 若令牌为空或距离过期不足 900 秒，经指定出站目标自动续期。返回 `(更新后 token, 是否发生了刷新)`。
pub async fn ensure_fresh_token_via_target(
    token: &OAuthToken,
    target: &ProxyTarget,
) -> Result<(OAuthToken, bool)> {
    let now = chrono::Utc::now().timestamp();
    let exp_secs = normalize_expiry_secs(token.expiry_timestamp);
    if !token.access_token.is_empty() && exp_secs > now + TOKEN_REFRESH_SKEW_SECS {
        return Ok((token.clone(), false));
    }
    let refreshed = refresh_access_token_via_target(token, target).await?;
    Ok((refreshed, true))
}

/// 若令牌为空或距离过期不足 900 秒，经专属代理自动续期。返回 `(更新后 token, 是否发生了刷新)`。
pub async fn ensure_fresh_token_via_bridge(
    token: &OAuthToken,
    local_port: u16,
) -> Result<(OAuthToken, bool)> {
    ensure_fresh_token_via_target(token, &ProxyTarget::LocalPort(local_port)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_expiry_secs_converts_milliseconds_and_keeps_seconds() {
        assert_eq!(normalize_expiry_secs(1_760_000_000), 1_760_000_000);
        assert_eq!(normalize_expiry_secs(1_760_000_000_000), 1_760_000_000);
        assert_eq!(normalize_expiry_secs(0), 0);
    }
}
