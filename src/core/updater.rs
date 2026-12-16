//! 软件联网自动更新引擎：
//! - 双源兼容：支持 GitHub Releases API（默认指向二开仓库）与任意自建静态服务器 `latest.json`；
//! - 双通道联网：自建源优先国内直连失败回退前置代理，GitHub 源优先可用前置/内置代理失败回退直连；
//! - 安全校验：流式下载实时回调进度，内置零依赖纯 Rust FIPS 180-4 SHA-256 强制验签；
//! - 原目录升级：Windows 下自动传 `/SILENT /CLOSEAPPLICATIONS /DIR="<当前目录>"` 覆盖原安装路径。

use std::collections::VecDeque;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;

use crate::bridge::probe::{ProxyTarget, build_http_client_for_target};
use crate::core::models::{
    APP_BUILD_ID, AppSettings, AppUpdateInfo, AppUpdateProgress, BUILTIN_GITHUB_MIRRORS,
    DEFAULT_UPDATE_FEED_URL, GITHUB_MIRROR_MODE_DIRECT,
};

const UPDATE_UA: &str = concat!("agy-route-updater/", env!("CARGO_PKG_VERSION"));
/// 流式下载慢速切镜像参数：预热 6 秒后，若最近窗口平均速率连续 5 秒低于 150 KB/s 且进度 < 85%，自动切换下一镜像。
const SLOW_FALLBACK_WARMUP_SECS: u64 = 6;
const SLOW_FALLBACK_THRESHOLD_BPS: f64 = 150.0 * 1024.0;
const SLOW_FALLBACK_SUSTAIN_SECS: u32 = 5;
const SLOW_FALLBACK_CHUNK_TIMEOUT_SECS: u64 = 12;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadCandidate {
    pub url: String,
    pub target: ProxyTarget,
    pub label: String,
    pub enable_slow_fallback: bool,
}

#[derive(Clone, Debug, Default)]
pub struct StreamDownloadProgress {
    pub stage: String,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub speed_bps: f64,
    pub channel_label: String,
}

#[derive(Clone, Debug)]
pub struct StreamDownloadOutcome {
    pub downloaded_bytes: u64,
    pub sha256_hex: String,
    pub channel_label: String,
}

/// 规范化 GitHub 镜像配置：
/// - `""` / `"auto"` -> `""`（自动：默认直连下载，失败或过慢自动切镜像加速）；
/// - `"direct"` / `"off"` / `"none"` -> `"direct"`（仅官方原站，禁用第三方镜像）；
/// - 其他非空文本 -> 规范为 `https://.../` 镜像前缀。
pub fn normalize_github_mirror_setting(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
        return String::new();
    }
    if trimmed.eq_ignore_ascii_case(GITHUB_MIRROR_MODE_DIRECT)
        || trimmed.eq_ignore_ascii_case("off")
        || trimmed.eq_ignore_ascii_case("none")
    {
        return GITHUB_MIRROR_MODE_DIRECT.to_string();
    }
    let with_scheme = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    };
    if with_scheme.ends_with('/') {
        with_scheme
    } else {
        format!("{with_scheme}/")
    }
}

/// 生成供界面展示的镜像模式短标签。
pub fn github_mirror_display_label(raw: &str) -> String {
    let norm = normalize_github_mirror_setting(raw);
    if norm.is_empty() {
        return "自动（直连优先 · 慢/败切镜像）".to_string();
    }
    if norm == GITHUB_MIRROR_MODE_DIRECT {
        return "仅官方原站".to_string();
    }
    for (name, prefix) in BUILTIN_GITHUB_MIRRORS {
        if norm.eq_ignore_ascii_case(prefix) {
            return format!("镜像 {name}");
        }
    }
    format!("自定义镜像 ({})", short_host_label(&norm))
}

pub fn is_github_download_url(url: &str) -> bool {
    url.trim().to_ascii_lowercase().starts_with("https://github.com/")
}

pub fn format_download_speed(bps: f64) -> String {
    if !bps.is_finite() || bps <= 0.0 {
        return "计算中".to_string();
    }
    if bps >= 1024.0 * 1024.0 {
        format!("{:.1} MB/s", bps / (1024.0 * 1024.0))
    } else if bps >= 1024.0 {
        format!("{:.0} KB/s", bps / 1024.0)
    } else {
        format!("{:.0} B/s", bps)
    }
}

/// 根据镜像模式与可用代理构造有序下载候选通道：
/// - `auto`（默认）：原站直连（开启慢速/失败切换） → 内置镜像池依次加速 → 本机代理兜底原站；
/// - `direct`：仅官方原站直连 → 本机代理兜底原站（绝不走第三方镜像）；
/// - 指定镜像前缀：首选所选镜像 → 其余内置镜像 → 本机代理原站 → 原站直连兜底。
pub fn build_github_download_candidates(
    raw_url: &str,
    mirror_setting: &str,
    proxy_targets: &[ProxyTarget],
) -> Vec<DownloadCandidate> {
    let mut proxies: Vec<ProxyTarget> = Vec::new();
    for p in proxy_targets {
        if !matches!(p, ProxyTarget::Direct) && !proxies.iter().any(|x| x == p) {
            proxies.push(p.clone());
        }
    }

    let mut out: Vec<DownloadCandidate> = Vec::new();
    if !is_github_download_url(raw_url) {
        out.push(DownloadCandidate {
            url: raw_url.to_string(),
            target: ProxyTarget::Direct,
            label: "原站直连".to_string(),
            enable_slow_fallback: true,
        });
        for p in proxies {
            let lbl = format!("原站经 {}", p.display_label());
            out.push(DownloadCandidate {
                url: raw_url.to_string(),
                target: p,
                label: lbl,
                enable_slow_fallback: true,
            });
        }
    } else {
        let mode = normalize_github_mirror_setting(mirror_setting);
        if mode == GITHUB_MIRROR_MODE_DIRECT {
            out.push(DownloadCandidate {
                url: raw_url.to_string(),
                target: ProxyTarget::Direct,
                label: "原站直连".to_string(),
                enable_slow_fallback: false,
            });
            for p in proxies {
                let lbl = format!("原站经 {}", p.display_label());
                out.push(DownloadCandidate {
                    url: raw_url.to_string(),
                    target: p,
                    label: lbl,
                    enable_slow_fallback: false,
                });
            }
        } else if mode.is_empty() {
            // 默认自动：先原站直连，失败/超时/过慢自动依次切换内置镜像，最后本机代理兜底
            out.push(DownloadCandidate {
                url: raw_url.to_string(),
                target: ProxyTarget::Direct,
                label: "原站直连".to_string(),
                enable_slow_fallback: true,
            });
            for (name, prefix) in BUILTIN_GITHUB_MIRRORS {
                out.push(DownloadCandidate {
                    url: format!("{prefix}{raw_url}"),
                    target: ProxyTarget::Direct,
                    label: format!("镜像 {name}"),
                    enable_slow_fallback: true,
                });
            }
            for p in proxies {
                let lbl = format!("原站经 {}", p.display_label());
                out.push(DownloadCandidate {
                    url: raw_url.to_string(),
                    target: p,
                    label: lbl,
                    enable_slow_fallback: true,
                });
            }
        } else {
            // 手动指定镜像优先，失败/过慢后依次回退其余内置镜像 → 代理原站 → 原站直连
            let primary_name = BUILTIN_GITHUB_MIRRORS
                .iter()
                .find(|(_, p)| p.eq_ignore_ascii_case(&mode))
                .map(|(n, _)| (*n).to_string())
                .unwrap_or_else(|| short_host_label(&mode));
            out.push(DownloadCandidate {
                url: format!("{mode}{raw_url}"),
                target: ProxyTarget::Direct,
                label: format!("镜像 {primary_name}"),
                enable_slow_fallback: true,
            });
            for (name, prefix) in BUILTIN_GITHUB_MIRRORS {
                if !prefix.eq_ignore_ascii_case(&mode) {
                    out.push(DownloadCandidate {
                        url: format!("{prefix}{raw_url}"),
                        target: ProxyTarget::Direct,
                        label: format!("镜像 {name}"),
                        enable_slow_fallback: true,
                    });
                }
            }
            for p in proxies {
                let lbl = format!("原站经 {}", p.display_label());
                out.push(DownloadCandidate {
                    url: raw_url.to_string(),
                    target: p,
                    label: lbl,
                    enable_slow_fallback: true,
                });
            }
            out.push(DownloadCandidate {
                url: raw_url.to_string(),
                target: ProxyTarget::Direct,
                label: "原站直连".to_string(),
                enable_slow_fallback: false,
            });
        }
    }

    if let Some(last) = out.last_mut() {
        last.enable_slow_fallback = false;
    }
    out
}

fn build_stream_http_client(
    target: &ProxyTarget,
    connect_timeout_secs: u64,
    user_agent: &str,
) -> Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .user_agent(user_agent)
        .connect_timeout(Duration::from_secs(connect_timeout_secs.max(5)));
    if let Some(proxy_url) = target.reqwest_proxy_url() {
        let proxy = reqwest::Proxy::all(&proxy_url)
            .map_err(|e| anyhow!("构造代理 {proxy_url} 失败: {e}"))?;
        builder = builder.no_proxy().proxy(proxy);
    } else {
        builder = builder.no_proxy();
    }
    builder
        .build()
        .map_err(|e| anyhow!("构建流式下载 HTTP Client 失败: {e}"))
}

/// 通用流式文件下载器：支持连接超时快速切通道、连续低速自动切换镜像加速、单块读超时防卡死，以及可选 SHA-256 强制验签。
pub async fn download_file_with_mirror_fallback<F>(
    part_path: &Path,
    candidates: &[DownloadCandidate],
    user_agent: &str,
    min_bytes: u64,
    expected_sha256: Option<&str>,
    mut on_progress: F,
) -> Result<StreamDownloadOutcome>
where
    F: FnMut(StreamDownloadProgress),
{
    if candidates.is_empty() {
        bail!("未提供任何可用下载通道");
    }
    let expected_norm = expected_sha256
        .map(str::trim)
        .filter(|s| s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit()));

    let mut errors: Vec<String> = Vec::new();
    let total_cands = candidates.len();

    for (idx, cand) in candidates.iter().enumerate() {
        let has_next = idx + 1 < total_cands;
        let head_timeout = if has_next { 12 } else { 25 };
        let _ = std::fs::remove_file(part_path);

        on_progress(StreamDownloadProgress {
            stage: format!("正在连接 {}…", cand.label),
            downloaded_bytes: 0,
            total_bytes: None,
            speed_bps: 0.0,
            channel_label: cand.label.clone(),
        });

        let client = match build_stream_http_client(&cand.target, head_timeout, user_agent) {
            Ok(c) => c,
            Err(e) => {
                errors.push(format!("{}: {e}", cand.label));
                continue;
            }
        };

        let send_res = tokio::time::timeout(
            Duration::from_secs(head_timeout),
            client.get(&cand.url).send(),
        )
        .await;
        let mut resp = match send_res {
            Ok(Ok(r)) if r.status().is_success() => r,
            Ok(Ok(r)) => {
                let msg = format!("{} 返回 HTTP {}", cand.label, r.status());
                if has_next {
                    on_progress(StreamDownloadProgress {
                        stage: format!("{msg}，正在自动切换下一通道…"),
                        downloaded_bytes: 0,
                        total_bytes: None,
                        speed_bps: 0.0,
                        channel_label: cand.label.clone(),
                    });
                }
                errors.push(msg);
                continue;
            }
            Ok(Err(e)) => {
                let msg = format!("{} 连接失败: {e}", cand.label);
                if has_next {
                    on_progress(StreamDownloadProgress {
                        stage: format!("{} 连接失败，正在自动切换镜像加速…", cand.label),
                        downloaded_bytes: 0,
                        total_bytes: None,
                        speed_bps: 0.0,
                        channel_label: cand.label.clone(),
                    });
                }
                errors.push(msg);
                continue;
            }
            Err(_) => {
                let msg = format!("{} 响应超时（{}s）", cand.label, head_timeout);
                if has_next {
                    on_progress(StreamDownloadProgress {
                        stage: format!("{msg}，正在自动切换镜像加速…"),
                        downloaded_bytes: 0,
                        total_bytes: None,
                        speed_bps: 0.0,
                        channel_label: cand.label.clone(),
                    });
                }
                errors.push(msg);
                continue;
            }
        };

        let total_bytes = resp.content_length();
        if let Some(ct) = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_ascii_lowercase())
        {
            if ct.contains("text/html") && min_bytes >= 64 * 1024 {
                let msg = format!("{} 返回 HTML 错误页而非文件", cand.label);
                errors.push(msg);
                continue;
            }
        }

        let mut file = std::fs::File::create(part_path)
            .with_context(|| format!("创建临时下载文件失败: {}", part_path.display()))?;
        let mut hasher = Sha256::new();
        let mut downloaded: u64 = 0;
        let started = Instant::now();
        let mut last_emit = Instant::now();
        let mut last_speed_check = Instant::now();
        let mut samples: VecDeque<(Instant, u64)> = VecDeque::new();
        samples.push_back((started, 0));
        let mut slow_streak: u32 = 0;
        let mut failed_reason: Option<String> = None;

        let chunk_timeout = Duration::from_secs(if has_next {
            SLOW_FALLBACK_CHUNK_TIMEOUT_SECS
        } else {
            30
        });

        loop {
            match tokio::time::timeout(chunk_timeout, resp.chunk()).await {
                Ok(Ok(Some(chunk))) => {
                    if let Err(e) = file.write_all(&chunk) {
                        failed_reason = Some(format!("写入临时文件失败: {e}"));
                        break;
                    }
                    hasher.update(&chunk);
                    downloaded += chunk.len() as u64;

                    let now = Instant::now();
                    if last_speed_check.elapsed() >= Duration::from_secs(1) {
                        last_speed_check = now;
                        samples.push_back((now, downloaded));
                        while samples.len() > 2
                            && now.duration_since(samples.front().unwrap().0)
                                > Duration::from_secs(6)
                        {
                            samples.pop_front();
                        }
                        if cand.enable_slow_fallback
                            && has_next
                            && started.elapsed() >= Duration::from_secs(SLOW_FALLBACK_WARMUP_SECS)
                        {
                            if let Some(&(t0, b0)) = samples.front() {
                                let dt = now.duration_since(t0).as_secs_f64();
                                if dt >= 3.0 {
                                    let recent_bps = (downloaded.saturating_sub(b0)) as f64 / dt;
                                    let nearly_done = total_bytes
                                        .is_some_and(|t| t > 0 && downloaded.saturating_mul(100) / t >= 85);
                                    if !nearly_done && recent_bps < SLOW_FALLBACK_THRESHOLD_BPS {
                                        slow_streak += 1;
                                        if slow_streak >= SLOW_FALLBACK_SUSTAIN_SECS {
                                            let sp = format_download_speed(recent_bps);
                                            on_progress(StreamDownloadProgress {
                                                stage: format!(
                                                    "{} 下载过慢（{sp}），自动切换镜像加速…",
                                                    cand.label
                                                ),
                                                downloaded_bytes: downloaded,
                                                total_bytes,
                                                speed_bps: recent_bps,
                                                channel_label: cand.label.clone(),
                                            });
                                            failed_reason = Some(format!(
                                                "{} 下载过慢（{sp}）",
                                                cand.label
                                            ));
                                            break;
                                        }
                                    } else {
                                        slow_streak = 0;
                                    }
                                }
                            }
                        }
                    }

                    if last_emit.elapsed() >= Duration::from_millis(200) {
                        last_emit = now;
                        let display_bps = samples
                            .front()
                            .map(|&(t0, b0)| {
                                let dt = now.duration_since(t0).as_secs_f64();
                                if dt >= 0.4 {
                                    (downloaded.saturating_sub(b0)) as f64 / dt
                                } else {
                                    downloaded as f64 / started.elapsed().as_secs_f64().max(0.1)
                                }
                            })
                            .unwrap_or(0.0);
                        on_progress(StreamDownloadProgress {
                            stage: format!(
                                "正在经 {} 下载（{}）…",
                                cand.label,
                                format_download_speed(display_bps)
                            ),
                            downloaded_bytes: downloaded,
                            total_bytes,
                            speed_bps: display_bps,
                            channel_label: cand.label.clone(),
                        });
                    }
                }
                Ok(Ok(None)) => break,
                Ok(Err(e)) => {
                    failed_reason = Some(format!("{} 数据流中断: {e}", cand.label));
                    break;
                }
                Err(_) => {
                    failed_reason = Some(format!(
                        "{} 超过 {} 秒无数据响应",
                        cand.label,
                        chunk_timeout.as_secs()
                    ));
                    break;
                }
            }
        }

        let _ = file.flush();
        drop(file);

        if let Some(reason) = failed_reason {
            let _ = std::fs::remove_file(part_path);
            errors.push(reason);
            continue;
        }
        if downloaded < min_bytes {
            let _ = std::fs::remove_file(part_path);
            errors.push(format!(
                "{} 下载体积过小（仅 {downloaded} 字节）",
                cand.label
            ));
            continue;
        }
        let actual_hex = hasher.finalize_hex();
        if let Some(expected) = expected_norm {
            if !actual_hex.eq_ignore_ascii_case(expected) {
                let _ = std::fs::remove_file(part_path);
                let msg = format!(
                    "{} SHA-256 校验不匹配（期望 {}，实际 {}）",
                    cand.label,
                    &expected[..16],
                    &actual_hex[..16]
                );
                if has_next {
                    on_progress(StreamDownloadProgress {
                        stage: format!("{} 校验异常，自动切换下一通道…", cand.label),
                        downloaded_bytes: 0,
                        total_bytes: None,
                        speed_bps: 0.0,
                        channel_label: cand.label.clone(),
                    });
                }
                errors.push(msg);
                continue;
            }
        }

        return Ok(StreamDownloadOutcome {
            downloaded_bytes: downloaded,
            sha256_hex: actual_hex,
            channel_label: cand.label.clone(),
        });
    }

    let _ = std::fs::remove_file(part_path);
    bail!("所有下载通道均失败：{}", errors.join("；"))
}

/// 面向中小型安装包（1MB-50MB）的通用内存下载器，复用同一套直连优先 + 失败/过慢自动切镜像引擎。
pub async fn download_bytes_with_mirror_fallback(
    raw_url: &str,
    mirror_setting: &str,
    proxy_targets: &[ProxyTarget],
    user_agent: &str,
    min_bytes: u64,
) -> Result<(Vec<u8>, String)> {
    let candidates = build_github_download_candidates(raw_url, mirror_setting, proxy_targets);
    let tmp_path = std::env::temp_dir().join(format!("agy-dl-{}.part", uuid::Uuid::new_v4()));
    let res = download_file_with_mirror_fallback(
        &tmp_path,
        &candidates,
        user_agent,
        min_bytes,
        None,
        |_| {},
    )
    .await;
    match res {
        Ok(outcome) => {
            let bytes = std::fs::read(&tmp_path)
                .with_context(|| format!("读取下载缓存 {} 失败", tmp_path.display()))?;
            let _ = std::fs::remove_file(&tmp_path);
            Ok((bytes, outcome.channel_label))
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp_path);
            Err(e)
        }
    }
}

pub fn current_app_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// 判断给定更新源是否为 GitHub Releases API 地址。
pub fn is_github_releases_feed(url: &str) -> bool {
    let low = url.trim().to_ascii_lowercase();
    low.contains("api.github.com/repos/") && low.contains("/releases")
}

/// 根据更新源类型构造智能下载/请求通道顺序：
/// - GitHub 源：优先当前前置代理 / 已启用节点代理，失败回退直连；
/// - 自建静态服务器：优先本机直连（国内秒下），失败回退前置代理。
pub fn build_update_targets(
    feed_url: &str,
    settings: &AppSettings,
    fallback_proxy_ports: &[u16],
) -> Vec<ProxyTarget> {
    let mut proxy_candidates: Vec<ProxyTarget> = Vec::new();
    let hop = ProxyTarget::from_hop_setting(&settings.default_local_hop);
    if !matches!(hop, ProxyTarget::Direct) {
        proxy_candidates.push(hop);
    }
    for &p in fallback_proxy_ports {
        if p > 0 {
            let t = ProxyTarget::LocalPort(p);
            if !proxy_candidates.iter().any(|x| x == &t) {
                proxy_candidates.push(t);
            }
        }
    }

    let mut targets = Vec::new();
    if is_github_releases_feed(feed_url) || feed_url.to_ascii_lowercase().contains("github.com/") {
        targets.extend(proxy_candidates);
        targets.push(ProxyTarget::Direct);
    } else {
        targets.push(ProxyTarget::Direct);
        targets.extend(proxy_candidates);
    }
    targets
}

/// 联网检查是否有新版本（自动识别 GitHub Releases API 或自建 `latest.json`）。
pub async fn check_for_update(
    settings: &AppSettings,
    fallback_proxy_ports: &[u16],
) -> Result<AppUpdateInfo> {
    let feed_url = {
        let raw = settings.update_feed_url.trim();
        if raw.is_empty() {
            DEFAULT_UPDATE_FEED_URL.to_string()
        } else {
            raw.to_string()
        }
    };
    if !feed_url.starts_with("http://") && !feed_url.starts_with("https://") {
        bail!("更新源地址必须以 http:// 或 https:// 开头");
    }

    let targets = build_update_targets(&feed_url, settings, fallback_proxy_ports);
    let (json_val, used_target) = fetch_json_with_fallback(&feed_url, &targets).await?;

    let mut info = if is_github_releases_feed(&feed_url) || json_val.get("tag_name").is_some() {
        parse_github_release_json(&json_val, &feed_url)?
    } else {
        parse_custom_manifest_json(&json_val, &feed_url)?
    };

    // 如果是 GitHub Release 且包含校验清单但尚未拿到哈希，按优先级依次拉取直至命中目标安装包
    if info.expected_sha256.is_none() {
        if let Some(ref asset_name) = info.asset_name {
            for sums_url in find_sha256sums_urls(&json_val) {
                if let Ok(text) = fetch_text_once(&sums_url, &used_target).await {
                    if let Some(hash) = parse_sha256_for_asset(&text, asset_name) {
                        info.expected_sha256 = Some(hash);
                        break;
                    }
                }
            }
        }
    }

    info.current_version = current_app_version().to_string();
    info.current_build_id = APP_BUILD_ID.to_string();
    info.has_update = is_remote_newer(
        &info.current_version,
        &info.current_build_id,
        &info.latest_version,
        info.latest_build_id.as_deref(),
        &info.latest_tag,
    );
    info.checked_at = chrono::Utc::now().timestamp();
    Ok(info)
}

/// 下载更新安装包至 `<data_dir>/updates/`，实时回调进度并强制校验 SHA-256（若清单提供）。
pub async fn download_update_installer<F>(
    data_dir: &Path,
    info: &AppUpdateInfo,
    settings: &AppSettings,
    fallback_proxy_ports: &[u16],
    mut on_progress: F,
) -> Result<PathBuf>
where
    F: FnMut(AppUpdateProgress),
{
    let Some(download_url) = info
        .download_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        bail!("当前更新清单未提供可下载的安装包链接");
    };

    let updates_dir = data_dir.join("updates");
    std::fs::create_dir_all(&updates_dir)
        .with_context(|| format!("创建更新缓存目录失败: {}", updates_dir.display()))?;

    let raw_name = info
        .asset_name
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| download_url.rsplit('/').next().map(|s| s.split('?').next().unwrap_or(s)))
        .unwrap_or("agy-route-update-setup.exe");
    let safe_name: String = raw_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let final_path = updates_dir.join(&safe_name);
    let part_path = updates_dir.join(format!("{safe_name}.part"));

    // 若本地已存在同文件且通过 SHA-256 验签，直接秒级复用免重复下载
    if final_path.is_file() {
        if let Some(expected) = info.expected_sha256.as_deref().map(str::trim).filter(|s| s.len() == 64) {
            if let Ok(actual) = compute_file_sha256(&final_path) {
                if actual.eq_ignore_ascii_case(expected) {
                    on_progress(AppUpdateProgress {
                        active: false,
                        stage: "已命中本地已验签安装包".into(),
                        downloaded_bytes: std::fs::metadata(&final_path).map(|m| m.len()).unwrap_or(0),
                        total_bytes: std::fs::metadata(&final_path).ok().map(|m| m.len()),
                        ready_installer_path: Some(final_path.display().to_string()),
                        error: None,
                    });
                    return Ok(final_path);
                }
            }
        }
    }

    let mut proxy_candidates: Vec<ProxyTarget> = Vec::new();
    let hop = ProxyTarget::from_hop_setting(&settings.default_local_hop);
    if !matches!(hop, ProxyTarget::Direct) {
        proxy_candidates.push(hop);
    }
    for &p in fallback_proxy_ports {
        if p > 0 {
            let t = ProxyTarget::LocalPort(p);
            if !proxy_candidates.iter().any(|x| x == &t) {
                proxy_candidates.push(t);
            }
        }
    }

    let candidates = build_github_download_candidates(
        download_url,
        &settings.github_download_mirror,
        &proxy_candidates,
    );
    let outcome = download_file_with_mirror_fallback(
        &part_path,
        &candidates,
        UPDATE_UA,
        1024 * 100,
        info.expected_sha256.as_deref(),
        |p| {
            on_progress(AppUpdateProgress {
                active: true,
                stage: p.stage,
                downloaded_bytes: p.downloaded_bytes,
                total_bytes: p.total_bytes,
                ready_installer_path: None,
                error: None,
            });
        },
    )
    .await?;

    if final_path.exists() {
        let _ = std::fs::remove_file(&final_path);
    }
    std::fs::rename(&part_path, &final_path)
        .with_context(|| format!("落盘安装包失败: {}", final_path.display()))?;

    on_progress(AppUpdateProgress {
        active: false,
        stage: format!("经 {} 下载并校验通过，准备原地升级…", outcome.channel_label),
        downloaded_bytes: outcome.downloaded_bytes,
        total_bytes: Some(outcome.downloaded_bytes),
        ready_installer_path: Some(final_path.display().to_string()),
        error: None,
    });

    Ok(final_path)
}

/// 启动已验签的安装包进行原目录覆盖升级（Windows Inno Setup 静默覆盖原安装目录并在完成后自动拉起新版）。
pub fn launch_installer_for_self_update(installer_path: &Path) -> Result<()> {
    if !installer_path.is_file() {
        bail!("安装包文件不存在: {}", installer_path.display());
    }
    #[cfg(windows)]
    {
        let current_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf));
        let mut cmd = std::process::Command::new(installer_path);
        cmd.arg("/SILENT").arg("/CLOSEAPPLICATIONS");
        if let Some(dir) = current_dir {
            cmd.arg(format!("/DIR={}", dir.display()));
        }
        cmd.spawn()
            .with_context(|| format!("启动安装程序失败: {}", installer_path.display()))?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = installer_path;
        bail!("当前平台暂不支持自动静默覆盖，请前往发布页手动下载更新");
    }
}

async fn fetch_json_with_fallback(url: &str, targets: &[ProxyTarget]) -> Result<(Value, ProxyTarget)> {
    let mut last_err: Option<anyhow::Error> = None;
    for target in targets {
        let client = match build_http_client_for_target(target, 15) {
            Ok(c) => c,
            Err(e) => {
                last_err = Some(e);
                continue;
            }
        };
        let req = client
            .get(url)
            .header(reqwest::header::USER_AGENT, UPDATE_UA)
            .header(reqwest::header::ACCEPT, "application/vnd.github+json, application/json");
        match req.send().await {
            Ok(resp) if resp.status().is_success() => {
                let val: Value = resp.json().await.context("解析更新清单 JSON 失败")?;
                return Ok((val, target.clone()));
            }
            Ok(resp) => {
                last_err = Some(anyhow!("更新源返回 HTTP {}", resp.status()));
            }
            Err(e) => {
                last_err = Some(anyhow!("经 {} 请求更新源失败: {e}", target.display_label()));
            }
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow!("无法连接更新服务器")))
}

async fn fetch_text_once(url: &str, target: &ProxyTarget) -> Result<String> {
    let client = build_http_client_for_target(target, 12)?;
    let resp = client
        .get(url)
        .header(reqwest::header::USER_AGENT, UPDATE_UA)
        .send()
        .await?;
    if !resp.status().is_success() {
        bail!("HTTP {}", resp.status());
    }
    Ok(resp.text().await?)
}

fn parse_github_release_json(v: &Value, feed_url: &str) -> Result<AppUpdateInfo> {
    let tag = v
        .get("tag_name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if tag.is_empty() {
        bail!("GitHub Release 响应中缺少 tag_name");
    }
    let latest_version = extract_semver_string(&tag).unwrap_or_else(|| tag.trim_start_matches('v').to_string());
    let latest_build_id = extract_build_id_from_tag(&tag);
    let release_notes = v
        .get("body")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let published_at = v
        .get("published_at")
        .and_then(Value::as_str)
        .map(str::to_string);
    let release_page_url = v
        .get("html_url")
        .and_then(Value::as_str)
        .map(str::to_string);

    let (asset_name, download_url) = pick_github_windows_setup_asset(v);

    Ok(AppUpdateInfo {
        latest_version,
        latest_tag: tag,
        latest_build_id,
        release_notes,
        published_at,
        download_url,
        asset_name,
        expected_sha256: None,
        release_page_url,
        source_label: format!("GitHub Release ({})", short_host_label(feed_url)),
        ..Default::default()
    })
}

fn pick_github_windows_setup_asset(v: &Value) -> (Option<String>, Option<String>) {
    let Some(assets) = v.get("assets").and_then(Value::as_array) else {
        return (None, None);
    };
    let mut best: Option<(u8, String, String)> = None;
    for a in assets {
        let Some(name) = a.get("name").and_then(Value::as_str) else {
            continue;
        };
        let Some(url) = a.get("browser_download_url").and_then(Value::as_str) else {
            continue;
        };
        let low = name.to_ascii_lowercase();
        let rank = if low.ends_with(".exe") && low.contains("setup") && low.contains("x86_64") {
            1
        } else if low.ends_with(".exe") && low.contains("setup") {
            2
        } else if low.ends_with(".exe") {
            3
        } else {
            continue;
        };
        if best.as_ref().map(|(r, _, _)| rank < *r).unwrap_or(true) {
            best = Some((rank, name.to_string(), url.to_string()));
        }
    }
    match best {
        Some((_, n, u)) => (Some(n), Some(u)),
        None => (None, None),
    }
}

fn find_sha256sums_urls(v: &Value) -> Vec<String> {
    let Some(assets) = v.get("assets").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut ranked: Vec<(u8, String)> = Vec::new();
    for a in assets {
        let Some(name) = a.get("name").and_then(Value::as_str) else {
            continue;
        };
        let Some(url) = a.get("browser_download_url").and_then(Value::as_str) else {
            continue;
        };
        let low = name.to_ascii_lowercase();
        let rank = if name.eq_ignore_ascii_case("SHA256SUMS.txt") {
            0
        } else if (low.contains("windows") || low.contains("win"))
            && (low.contains("sha256") || low.contains("checksum"))
        {
            1
        } else if low.contains("sha256") || low.contains("checksum") {
            2
        } else {
            continue;
        };
        ranked.push((rank, url.to_string()));
    }
    ranked.sort_by_key(|(rank, _)| *rank);
    ranked.into_iter().map(|(_, u)| u).collect()
}

pub fn parse_sha256_for_asset(sums_text: &str, asset_name: &str) -> Option<String> {
    for line in sums_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let hash = parts.next()?;
        let fname = parts.next()?.trim_start_matches('*');
        if hash.len() == 64
            && hash.chars().all(|c| c.is_ascii_hexdigit())
            && fname.eq_ignore_ascii_case(asset_name)
        {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

/// 解析自建静态服务器 `latest.json` 清单。
pub fn parse_custom_manifest_json(v: &Value, feed_url: &str) -> Result<AppUpdateInfo> {
    let raw_ver = v
        .get("version")
        .and_then(Value::as_str)
        .or_else(|| v.get("tag").and_then(Value::as_str))
        .unwrap_or("")
        .trim();
    if raw_ver.is_empty() {
        bail!("自建更新清单缺少 version 字段");
    }
    let latest_version = extract_semver_string(raw_ver)
        .unwrap_or_else(|| raw_ver.trim_start_matches('v').to_string());
    let latest_tag = v
        .get("tag")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| format!("v{latest_version}"));
    let latest_build_id = v
        .get("build_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| extract_build_id_from_tag(&latest_tag));
    let release_notes = v
        .get("notes")
        .or_else(|| v.get("changelog"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let published_at = v
        .get("published_at")
        .and_then(Value::as_str)
        .map(str::to_string);
    let release_page_url = v
        .get("release_page_url")
        .or_else(|| v.get("homepage"))
        .and_then(Value::as_str)
        .map(str::to_string);

    let win_obj = v.get("windows_x64").or_else(|| v.get("windows"));
    let download_url = win_obj
        .and_then(|o| o.get("setup_url").or_else(|| o.get("url")))
        .and_then(Value::as_str)
        .or_else(|| v.get("setup_url").and_then(Value::as_str))
        .or_else(|| v.get("download_url").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let expected_sha256 = win_obj
        .and_then(|o| o.get("sha256"))
        .and_then(Value::as_str)
        .or_else(|| v.get("sha256").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit()))
        .map(|s| s.to_ascii_lowercase());
    let asset_name = win_obj
        .and_then(|o| o.get("asset_name"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            download_url
                .as_deref()
                .and_then(|u| u.rsplit('/').next())
                .map(|s| s.split('?').next().unwrap_or(s).to_string())
        });

    Ok(AppUpdateInfo {
        latest_version,
        latest_tag,
        latest_build_id,
        release_notes,
        published_at,
        download_url,
        asset_name,
        expected_sha256,
        release_page_url,
        source_label: format!("自建服务器 ({})", short_host_label(feed_url)),
        ..Default::default()
    })
}

fn short_host_label(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_else(|| "自定义源".into())
}

fn extract_semver_string(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_start_matches('v').trim_start_matches('V');
    let head = trimmed.split('-').next()?;
    let nums: Vec<&str> = head.split('.').collect();
    if nums.len() >= 2 && nums.iter().all(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()))
    {
        Some(head.to_string())
    } else {
        None
    }
}

fn parse_semver_tuple(ver: &str) -> (u32, u32, u32) {
    let clean = ver.trim().trim_start_matches('v').trim_start_matches('V');
    let head = clean.split('-').next().unwrap_or(clean);
    let mut it = head.split('.').map(|s| s.parse::<u32>().unwrap_or(0));
    (
        it.next().unwrap_or(0),
        it.next().unwrap_or(0),
        it.next().unwrap_or(0),
    )
}

/// 从 tag（如 `v1.1.0-mihomo-20261214` 或 `v1.1.0-mihomo-20261214-02`）中提取构建号 `(YYYYMMDD, seq)`。
fn extract_build_id_from_tag(tag: &str) -> Option<String> {
    let parts: Vec<&str> = tag.split('-').collect();
    for (idx, part) in parts.iter().enumerate() {
        if part.len() == 8 && part.chars().all(|c| c.is_ascii_digit()) {
            if let Some(next) = parts.get(idx + 1) {
                if !next.is_empty()
                    && next.len() <= 3
                    && next.chars().all(|c| c.is_ascii_digit())
                {
                    return Some(format!("{part}-{next}"));
                }
            }
            return Some((*part).to_string());
        }
    }
    None
}

fn parse_build_id_tuple(bid: &str) -> Option<(u32, u32)> {
    let trimmed = bid.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some((d, seq)) = trimmed.split_once('-') {
        let day = d.parse::<u32>().ok()?;
        let s = seq.parse::<u32>().ok()?;
        return Some((day, s));
    }
    let day = trimmed.parse::<u32>().ok()?;
    Some((day, 1))
}

/// 判断远端版本是否严格高于当前版本（先比 semver，同 semver 再比 build_id）。
pub fn is_remote_newer(
    cur_ver: &str,
    cur_build_id: &str,
    remote_ver: &str,
    remote_build_id: Option<&str>,
    remote_tag: &str,
) -> bool {
    let cv = parse_semver_tuple(cur_ver);
    let rv = parse_semver_tuple(remote_ver);
    if rv != cv {
        return rv > cv;
    }
    let cur_bid = parse_build_id_tuple(cur_build_id);
    let rem_bid = remote_build_id
        .and_then(parse_build_id_tuple)
        .or_else(|| extract_build_id_from_tag(remote_tag).and_then(|s| parse_build_id_tuple(&s)));
    match (cur_bid, rem_bid) {
        (Some(cb), Some(rb)) => rb > cb,
        _ => false,
    }
}

/// 计算本地文件 SHA-256（小写 hex），纯 Rust 零外部依赖。
pub fn compute_file_sha256(path: &Path) -> Result<String> {
    use std::io::Read;
    let mut f = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize_hex())
}

/// 纯 Rust FIPS 180-4 SHA-256 流式实现（零额外依赖）。
pub struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_bits: u64,
}

impl Sha256 {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    pub fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c,
                0x1f83d9ab, 0x5be0cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_bits: 0,
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total_bits = self.total_bits.wrapping_add((data.len() as u64) * 8);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            self.compress(&block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    pub fn finalize_hex(mut self) -> String {
        let bits = self.total_bits;
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            for b in &mut self.buf[self.buf_len..64] {
                *b = 0;
            }
            let block = self.buf;
            self.compress(&block);
            self.buf_len = 0;
        }
        for b in &mut self.buf[self.buf_len..56] {
            *b = 0;
        }
        self.buf[56..64].copy_from_slice(&bits.to_be_bytes());
        let block = self.buf;
        self.compress(&block);

        let mut out = String::with_capacity(64);
        for word in self.state {
            out.push_str(&format!("{word:08x}"));
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(Self::K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        let vals = [a, b, c, d, e, f, g, h];
        for i in 0..8 {
            self.state[i] = self.state[i].wrapping_add(vals[i]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_nist_standard_vectors() {
        let h_empty = Sha256::new().finalize_hex();
        assert_eq!(
            h_empty,
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        let mut h = Sha256::new();
        h.update(b"abc");
        assert_eq!(
            h.finalize_hex(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn version_and_build_id_comparison_handles_semver_and_custom_builds() {
        assert!(is_remote_newer("1.1.0", "20261214-01", "1.1.1", None, "v1.1.1"));
        assert!(!is_remote_newer("1.1.0", "20261214-02", "1.1.0", None, "v1.1.0-mihomo-20261214"));
        assert!(is_remote_newer(
            "1.1.0",
            "20261214-02",
            "1.1.0",
            Some("20261214-03"),
            "v1.1.0-mihomo-20261214-03"
        ));
        assert!(is_remote_newer(
            "1.1.0",
            "20261214-02",
            "1.1.0",
            None,
            "v1.1.0-mihomo-20261215"
        ));
        assert!(!is_remote_newer("1.2.0", "20261214-01", "1.1.9", None, "v1.1.9"));
    }

    #[test]
    fn parses_custom_server_manifest_and_sha256sums() {
        let manifest = serde_json::json!({
            "version": "1.1.2",
            "build_id": "20261220-01",
            "notes": "支持国内服务器更新",
            "windows_x64": {
                "setup_url": "https://dl.example.com/agy-route/agy-route-v1.1.2-setup.exe",
                "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            }
        });
        let info =
            parse_custom_manifest_json(&manifest, "https://dl.example.com/agy-route/latest.json")
                .expect("parse custom manifest");
        assert_eq!(info.latest_version, "1.1.2");
        assert_eq!(info.latest_build_id.as_deref(), Some("20261220-01"));
        assert_eq!(
            info.asset_name.as_deref(),
            Some("agy-route-v1.1.2-setup.exe")
        );
        assert_eq!(
            info.expected_sha256.as_deref(),
            Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
        );

        let sums = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb  agy-route-v1.1.2-setup.exe\n";
        assert_eq!(
            parse_sha256_for_asset(sums, "agy-route-v1.1.2-setup.exe").as_deref(),
            Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")
        );
    }

    #[test]
    fn find_sha256sums_urls_prioritizes_exact_sha256sums_txt() {
        let rel = serde_json::json!({
            "assets": [
                { "name": "SHA256SUMS-linux-arm64.txt", "browser_download_url": "https://example.com/linux-arm64.txt" },
                { "name": "SHA256SUMS-linux-x86_64.txt", "browser_download_url": "https://example.com/linux-x86_64.txt" },
                { "name": "SHA256SUMS.txt", "browser_download_url": "https://example.com/SHA256SUMS.txt" }
            ]
        });
        let urls = find_sha256sums_urls(&rel);
        assert_eq!(
            urls.first().map(String::as_str),
            Some("https://example.com/SHA256SUMS.txt")
        );
        assert_eq!(urls.len(), 3);
    }

    #[test]
    fn github_mirror_candidates_respect_auto_direct_and_manual_modes() {
        let raw = "https://github.com/yy1105384898/agy-route/releases/download/v1.3.4/setup.exe";
        let proxies = vec![ProxyTarget::LocalPort(11899)];

        // 1. 默认自动模式：原站直连优先（开启慢速回退），随后依次切内置镜像，最后本机代理兜底
        let auto_cands = build_github_download_candidates(raw, "", &proxies);
        assert_eq!(auto_cands[0].url, raw);
        assert_eq!(auto_cands[0].target, ProxyTarget::Direct);
        assert!(auto_cands[0].enable_slow_fallback);
        assert!(auto_cands[1].url.starts_with("https://ghfast.top/https://github.com/"));
        assert!(auto_cands[2].url.starts_with("https://gh-proxy.com/https://github.com/"));
        assert!(auto_cands[3].url.starts_with("https://hk.gh-proxy.com/https://github.com/"));
        assert_eq!(auto_cands.last().unwrap().target, ProxyTarget::LocalPort(11899));
        assert!(!auto_cands.last().unwrap().enable_slow_fallback);

        // 2. 仅原站模式：绝不包含第三方镜像
        let direct_cands = build_github_download_candidates(raw, "direct", &proxies);
        assert_eq!(direct_cands.len(), 2);
        assert!(direct_cands.iter().all(|c| c.url == raw && !c.enable_slow_fallback));

        // 3. 手动指定自定义镜像：首选该镜像，其余内置镜像回退，最后原站兜底
        let custom_cands = build_github_download_candidates(raw, "gh.my-domain.com", &proxies);
        assert_eq!(
            custom_cands[0].url,
            format!("https://gh.my-domain.com/{raw}")
        );
        assert!(custom_cands[1].url.starts_with("https://ghfast.top/"));
        assert_eq!(custom_cands.last().unwrap().url, raw);
        assert_eq!(custom_cands.last().unwrap().target, ProxyTarget::Direct);
    }
}
