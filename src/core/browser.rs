use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use rand::Rng;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

use crate::bridge::probe::ProxyTarget;
use crate::core::models::{AccountRecord, AppSettings, CamoufoxStatus, ProxyNode};
use crate::core::storage::Store;

/// Antigravity 账号申诉入口（与官方保持一致）。
pub const APPEAL_URL: &str = "https://antigravity.google.com/appeal";
/// Google 账号地区关联修改表单（不带 `/u/N/` 多账号槽位，自动匹配隔离浏览器内已登录单账号）。
pub const COUNTRY_ASSOCIATION_URL: &str =
    "https://policies.google.com/country-association-form?pageId=none&source=policies-site";
const CAMOUFOX_LATEST_RELEASE_API: &str =
    "https://api.github.com/repos/daijro/camoufox/releases/latest";

const DEFAULT_FIREFOX_MAJOR: u32 = 135;
const CAMOU_ENV_CHUNK_BYTES: usize = 2000;

#[cfg(not(target_os = "macos"))]
const WINDOWS_FONT_SUBSET: &[&str] = &[
    "Arial",
    "Calibri",
    "Cambria",
    "Cambria Math",
    "Candara",
    "Comic Sans MS",
    "Consolas",
    "Constantia",
    "Corbel",
    "Courier New",
    "Ebrima",
    "Franklin Gothic Medium",
    "Gabriola",
    "Gadugi",
    "Georgia",
    "Impact",
    "Javanese Text",
    "Leelawadee UI",
    "Lucida Console",
    "Lucida Sans Unicode",
    "Malgun Gothic",
    "Marlett",
    "Microsoft Himalaya",
    "Microsoft JhengHei",
    "Microsoft New Tai Lue",
    "Microsoft PhagsPa",
    "Microsoft Sans Serif",
    "Microsoft Tai Le",
    "Microsoft YaHei",
    "Microsoft Yi Baiti",
    "MingLiU-ExtB",
    "Mongolian Baiti",
    "MS Gothic",
    "MV Boli",
    "Myanmar Text",
    "Nirmala UI",
    "Palatino Linotype",
    "Segoe Print",
    "Segoe Script",
    "Segoe UI",
    "Segoe UI Emoji",
    "Segoe UI Historic",
    "Segoe UI Symbol",
    "SimSun",
    "Sitka",
    "Sylfaen",
    "Symbol",
    "Tahoma",
    "Times New Roman",
    "Trebuchet MS",
    "Verdana",
    "Webdings",
    "Wingdings",
    "Yu Gothic",
];

#[cfg(target_os = "macos")]
const MACOS_FONT_SUBSET: &[&str] = &[
    "American Typewriter",
    "Andale Mono",
    "Apple Chancery",
    "Apple Color Emoji",
    "Arial",
    "Arial Black",
    "Avenir",
    "Avenir Next",
    "Baskerville",
    "Big Caslon",
    "Brush Script MT",
    "Chalkboard SE",
    "Cochin",
    "Comic Sans MS",
    "Copperplate",
    "Courier",
    "Courier New",
    "Didot",
    "Futura",
    "Geneva",
    "Georgia",
    "Gill Sans",
    "Helvetica",
    "Helvetica Neue",
    "Herculanum",
    "Hiragino Sans",
    "Hoefler Text",
    "Impact",
    "Lucida Grande",
    "Marker Felt",
    "Menlo",
    "Monaco",
    "Noteworthy",
    "Optima",
    "Palatino",
    "Papyrus",
    "Phosphate",
    "PingFang HK",
    "PingFang SC",
    "PingFang TC",
    "PT Mono",
    "PT Sans",
    "PT Serif",
    "Savoye LET",
    "SignPainter",
    "Skia",
    "Snell Roundhand",
    "STHeiti",
    "Tahoma",
    "Times",
    "Times New Roman",
    "Trebuchet MS",
    "Verdana",
    "Zapfino",
];

#[derive(Clone, Debug)]
pub struct BrowserLaunchOutcome {
    pub profile_dir: PathBuf,
    pub local_port: u16,
    pub reused_running: bool,
    pub created_profile: bool,
    pub target_url: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct ProfileSyncReport {
    pub matched_updated: usize,
    pub already_bound: usize,
    pub total_camoufox_in_registry: usize,
}

#[derive(Deserialize)]
struct CamoufoxVersionJson {
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    release: Option<String>,
}

/// 解析默认新建 Profile 的父目录：优先使用用户设置，否则落盘在 `<data_dir>/browser-profiles`。
pub fn resolve_profiles_root(settings: &AppSettings, data_dir: &Path) -> PathBuf {
    let configured = settings.browser_profiles_dir.trim();
    if !configured.is_empty() {
        return PathBuf::from(configured);
    }
    data_dir.join("browser-profiles")
}

/// 按优先级探测本机 Camoufox 可执行文件及版本信息。
pub fn detect_camoufox(settings: &AppSettings, data_dir: &Path) -> CamoufoxStatus {
    let profiles_dir = resolve_profiles_root(settings, data_dir)
        .display()
        .to_string();

    let mut candidates: Vec<PathBuf> = Vec::new();
    let configured = settings.camoufox_executable.trim();
    if !configured.is_empty() {
        let cfg_path = PathBuf::from(configured);
        if let Some(resolved) = crate::core::discovery::resolve_bundle_or_executable(&cfg_path) {
            candidates.push(resolved);
        } else {
            candidates.push(cfg_path);
        }
    }

    if let Some(local_data) = dirs::data_local_dir() {
        for app_dir in ["camoucat", "camoufox"] {
            for bin in camoufox_bin_names() {
                candidates.push(
                    local_data
                        .join(app_dir)
                        .join(app_dir)
                        .join("Cache")
                        .join(bin),
                );
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        for (bundle_name, bin_name) in [("Camoucat.app", "camoucat"), ("Camoufox.app", "camoufox")] {
            candidates.push(
                data_dir
                    .join("camoufox")
                    .join(bundle_name)
                    .join("Contents")
                    .join("MacOS")
                    .join(bin_name),
            );
            if let Some(cache_dir) = dirs::cache_dir() {
                for app_dir in ["camoucat", "camoufox"] {
                    candidates.push(
                        cache_dir
                            .join(app_dir)
                            .join(bundle_name)
                            .join("Contents")
                            .join("MacOS")
                            .join(bin_name),
                    );
                }
            }
            candidates.push(
                PathBuf::from("/Applications")
                    .join(bundle_name)
                    .join("Contents")
                    .join("MacOS")
                    .join(bin_name),
            );
            if let Some(home) = dirs::home_dir() {
                candidates.push(
                    home.join("Applications")
                        .join(bundle_name)
                        .join("Contents")
                        .join("MacOS")
                        .join(bin_name),
                );
            }
        }
    }
    for bin in camoufox_bin_names() {
        candidates.push(data_dir.join("camoufox").join(bin));
    }

    if let Ok(path_env) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_env) {
            for bin in camoufox_bin_names() {
                candidates.push(dir.join(bin));
            }
        }
    }

    for exe in candidates {
        if exe.is_file() {
            let version = read_camoufox_version(&exe);
            return CamoufoxStatus {
                available: true,
                executable: Some(exe.display().to_string()),
                version,
                profiles_dir,
            };
        }
    }

    CamoufoxStatus {
        available: false,
        executable: None,
        version: None,
        profiles_dir,
    }
}

/// 同时兼容上游新名 `camoucat`（v159+）与旧名 `camoufox`。
fn camoufox_bin_names() -> &'static [&'static str] {
    #[cfg(windows)]
    {
        &["camoucat.exe", "camoufox.exe"]
    }
    #[cfg(not(windows))]
    {
        &["camoucat", "camoufox"]
    }
}

fn camoufox_bin_name() -> &'static str {
    camoufox_bin_names()[0]
}

fn read_camoufox_version(exe: &Path) -> Option<String> {
    let parent = exe.parent()?;
    let mut ver_candidates = vec![parent.join("version.json")];
    if let Some(contents) = parent.parent() {
        ver_candidates.push(contents.join("Resources").join("version.json"));
        ver_candidates.push(contents.join("version.json"));
        if let Some(app_dir) = contents.parent() {
            ver_candidates.push(app_dir.join("version.json"));
            if let Some(outer) = app_dir.parent() {
                ver_candidates.push(outer.join("version.json"));
            }
        }
    }
    for ver_path in ver_candidates {
        if let Ok(raw) = std::fs::read_to_string(&ver_path)
            && let Ok(parsed) = serde_json::from_str::<CamoufoxVersionJson>(&raw)
        {
            match (parsed.version, parsed.release) {
                (Some(v), Some(r)) if !v.trim().is_empty() && !r.trim().is_empty() => {
                    return Some(format!("{} ({})", v.trim(), r.trim()));
                }
                (Some(v), _) if !v.trim().is_empty() => return Some(v.trim().to_string()),
                _ => {}
            }
        }
    }
    crate::core::discovery::read_pe_file_version(exe).map(|(_, s)| s)
}

fn parse_firefox_major(version_str: Option<&str>) -> u32 {
    version_str
        .and_then(|s| s.split(['.', ' ']).next())
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|&v| (100..=250).contains(&v))
        .unwrap_or(DEFAULT_FIREFOX_MAJOR)
}

fn country_defaults(country_code: Option<&str>) -> (&'static str, &'static str) {
    let cc = country_code.unwrap_or("US").trim().to_ascii_uppercase();
    match cc.as_str() {
        "GB" | "UK" => ("en-GB", "Europe/London"),
        "DE" => ("de-DE", "Europe/Berlin"),
        "AT" => ("de-AT", "Europe/Vienna"),
        "BE" => ("nl-BE", "Europe/Brussels"),
        "NL" => ("nl-NL", "Europe/Amsterdam"),
        "ES" => ("es-ES", "Europe/Madrid"),
        "FR" => ("fr-FR", "Europe/Paris"),
        "IT" => ("it-IT", "Europe/Rome"),
        "CH" => ("de-CH", "Europe/Zurich"),
        "SE" => ("sv-SE", "Europe/Stockholm"),
        "NO" => ("nb-NO", "Europe/Oslo"),
        "DK" => ("da-DK", "Europe/Copenhagen"),
        "FI" => ("fi-FI", "Europe/Helsinki"),
        "IE" => ("en-IE", "Europe/Dublin"),
        "PT" => ("pt-PT", "Europe/Lisbon"),
        "PL" => ("pl-PL", "Europe/Warsaw"),
        "CZ" => ("cs-CZ", "Europe/Prague"),
        "RO" => ("ro-RO", "Europe/Bucharest"),
        "HU" => ("hu-HU", "Europe/Budapest"),
        "GR" => ("el-GR", "Europe/Athens"),
        "UA" => ("uk-UA", "Europe/Kyiv"),
        "JP" => ("ja-JP", "Asia/Tokyo"),
        "KR" => ("ko-KR", "Asia/Seoul"),
        "SG" => ("en-SG", "Asia/Singapore"),
        "TW" => ("zh-TW", "Asia/Taipei"),
        "HK" => ("zh-HK", "Asia/Hong_Kong"),
        "MY" => ("en-MY", "Asia/Kuala_Lumpur"),
        "TH" => ("th-TH", "Asia/Bangkok"),
        "VN" => ("vi-VN", "Asia/Ho_Chi_Minh"),
        "PH" => ("en-PH", "Asia/Manila"),
        "ID" => ("id-ID", "Asia/Jakarta"),
        "CA" => ("en-CA", "America/Toronto"),
        "MX" => ("es-MX", "America/Mexico_City"),
        "AU" => ("en-AU", "Australia/Sydney"),
        "NZ" => ("en-NZ", "Pacific/Auckland"),
        "IN" => ("en-IN", "Asia/Kolkata"),
        "AE" => ("en-AE", "Asia/Dubai"),
        "IL" => ("he-IL", "Asia/Jerusalem"),
        "BR" => ("pt-BR", "America/Sao_Paulo"),
        "AR" => ("es-AR", "America/Argentina/Buenos_Aires"),
        "CL" => ("es-CL", "America/Santiago"),
        "ZA" => ("en-ZA", "Africa/Johannesburg"),
        _ => ("en-US", "America/New_York"),
    }
}

fn normalize_country_code(country_code: Option<&str>) -> Option<String> {
    let clean = country_code?.trim().to_ascii_uppercase();
    if clean.is_empty() {
        None
    } else if clean == "UK" {
        Some("GB".to_string())
    } else {
        Some(clean)
    }
}

fn apply_region_to_fingerprint(fp: &mut Value, country_code: Option<&str>) -> bool {
    let Some(cc) = normalize_country_code(country_code) else {
        return false;
    };
    let (locale, timezone) = country_defaults(Some(&cc));
    let mut parts = locale.split('-');
    let lang = parts.next().unwrap_or("en").to_ascii_lowercase();
    let region = parts.next().map(|r| r.to_ascii_uppercase());
    let locales = match &region {
        Some(_) => vec![locale.to_string(), lang.clone()],
        None => vec![locale.to_string()],
    };
    let accept_lang = match &region {
        Some(_) => format!("{locale},{lang};q=0.9"),
        None => locale.to_string(),
    };

    let same_cc = fp
        .get("country_code")
        .and_then(|v| v.as_str())
        .is_some_and(|old| old.eq_ignore_ascii_case(&cc));
    let same_tz = fp
        .get("timezone")
        .and_then(|v| v.as_str())
        .is_some_and(|old| old == timezone);
    let same_locale = fp
        .get("locale")
        .and_then(|v| v.as_str())
        .is_some_and(|old| old == locale);
    if same_cc && same_tz && same_locale {
        return false;
    }

    if let Some(root) = fp.as_object_mut() {
        root.insert("country_code".into(), json!(cc));
        root.insert("locale".into(), json!(locale));
        root.insert("timezone".into(), json!(timezone));
        if let Some(cfg) = root.get_mut("config").and_then(|v| v.as_object_mut()) {
            cfg.insert("navigator.language".into(), json!(locale));
            cfg.insert("navigator.languages".into(), json!(locales));
            cfg.insert("headers.Accept-Language".into(), json!(accept_lang));
            cfg.insert("locale:language".into(), json!(lang));
            if let Some(reg) = region {
                cfg.insert("locale:region".into(), json!(reg));
            } else {
                cfg.remove("locale:region");
            }
            cfg.insert("locale:all".into(), json!(locales.join(", ")));
            cfg.insert("timezone".into(), json!(timezone));
        }
    }
    true
}

/// 生成标准兼容的 `camoufox-fingerprint.json` 指纹配置对象。
pub fn generate_camoufox_fingerprint(country_code: Option<&str>, ff_major: u32) -> Value {
    let norm_cc = normalize_country_code(country_code).unwrap_or_else(|| "US".to_string());
    let (locale, timezone) = country_defaults(Some(&norm_cc));
    let mut parts = locale.split('-');
    let lang = parts.next().unwrap_or("en").to_ascii_lowercase();
    let region = parts.next().map(|r| r.to_ascii_uppercase());

    let locales = match &region {
        Some(_) => vec![locale.to_string(), lang.clone()],
        None => vec![locale.to_string()],
    };
    let accept_lang = match &region {
        Some(_) => format!("{locale},{lang};q=0.9"),
        None => locale.to_string(),
    };
    #[cfg(target_os = "macos")]
    let (ua, app_version, oscpu, platform_nav, fonts_list) = (
        format!(
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10.15; rv:{ff_major}.0) Gecko/20100101 Firefox/{ff_major}.0"
        ),
        "5.0 (Macintosh)",
        "Intel Mac OS X 10.15",
        "MacIntel",
        MACOS_FONT_SUBSET,
    );
    #[cfg(not(target_os = "macos"))]
    let (ua, app_version, oscpu, platform_nav, fonts_list) = (
        format!(
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:{ff_major}.0) Gecko/20100101 Firefox/{ff_major}.0"
        ),
        "5.0 (Windows)",
        "Windows NT 10.0; Win64; x64",
        "Win32",
        WINDOWS_FONT_SUBSET,
    );

    let mut rng = rand::thread_rng();
    let cores = [8u32, 12, 16][rng.gen_range(0..3)];
    let (scr_w, scr_h) = [(1920u32, 1080u32), (2560, 1440), (1536, 864), (1680, 1050)]
        [rng.gen_range(0..4)];
    let spacing_seed: u32 = rng.gen_range(1..0x7fff_ffff);

    let mut cfg = Map::new();
    cfg.insert("navigator.userAgent".into(), json!(ua));
    cfg.insert("navigator.appCodeName".into(), json!("Mozilla"));
    cfg.insert("navigator.appName".into(), json!("Netscape"));
    cfg.insert("navigator.appVersion".into(), json!(app_version));
    cfg.insert("navigator.oscpu".into(), json!(oscpu));
    cfg.insert("navigator.platform".into(), json!(platform_nav));
    cfg.insert("navigator.hardwareConcurrency".into(), json!(cores));
    cfg.insert("navigator.product".into(), json!("Gecko"));
    cfg.insert("navigator.maxTouchPoints".into(), json!(0));
    cfg.insert("navigator.doNotTrack".into(), json!("unspecified"));
    cfg.insert("navigator.globalPrivacyControl".into(), json!(false));
    cfg.insert("navigator.language".into(), json!(locale));
    cfg.insert("navigator.languages".into(), json!(locales));
    cfg.insert("screen.width".into(), json!(scr_w));
    cfg.insert("screen.height".into(), json!(scr_h));
    cfg.insert("screen.availWidth".into(), json!(scr_w));
    cfg.insert("screen.availHeight".into(), json!(scr_h.saturating_sub(40)));
    cfg.insert("screen.colorDepth".into(), json!(24));
    cfg.insert("screen.pixelDepth".into(), json!(24));
    cfg.insert("headers.User-Agent".into(), json!(ua));
    cfg.insert("headers.Accept-Language".into(), json!(accept_lang));
    cfg.insert("headers.Accept-Encoding".into(), json!("gzip, deflate, br, zstd"));
    cfg.insert("locale:language".into(), json!(lang));
    if let Some(reg) = region {
        cfg.insert("locale:region".into(), json!(reg));
    }
    cfg.insert("locale:all".into(), json!(locales.join(", ")));
    cfg.insert("timezone".into(), json!(timezone));
    cfg.insert("allowMainWorld".into(), json!(true));
    cfg.insert("fonts".into(), json!(fonts_list));
    cfg.insert("fonts:spacing_seed".into(), json!(spacing_seed));

    json!({
        "firefox_version": ff_major,
        "country_code": norm_cc,
        "locale": locale,
        "timezone": timezone,
        "config": Value::Object(cfg),
    })
}

/// 若 Profile 目录内已有 `camoufox-fingerprint.json` 则复用硬件指纹并在代理国家变更时自动联动刷新时区/语言；
/// 否则按出口国家生成并持久化。
pub fn ensure_fingerprint_file(
    profile_dir: &Path,
    country_code: Option<&str>,
    ff_major: u32,
) -> Result<Value> {
    std::fs::create_dir_all(profile_dir)
        .with_context(|| format!("创建 Profile 目录失败: {}", profile_dir.display()))?;
    let fp_path = profile_dir.join("camoufox-fingerprint.json");
    if fp_path.is_file() {
        let raw = std::fs::read_to_string(&fp_path)
            .with_context(|| format!("读取指纹文件失败: {}", fp_path.display()))?;
        if let Ok(mut parsed) = serde_json::from_str::<Value>(&raw) {
            if apply_region_to_fingerprint(&mut parsed, country_code) {
                let body = serde_json::to_string_pretty(&parsed)?;
                let _ = std::fs::write(&fp_path, body);
            }
            return Ok(parsed);
        }
    }
    let fp = generate_camoufox_fingerprint(country_code, ff_major);
    let body = serde_json::to_string_pretty(&fp)?;
    std::fs::write(&fp_path, body)
        .with_context(|| format!("写入指纹文件失败: {}", fp_path.display()))?;
    Ok(fp)
}

/// 写入 Camoufox `user.js`：强制走账号绑定端口的 SOCKS5 + 远程 DNS，并显式放行 localhost 以保障 OAuth 回调。
pub fn write_camoufox_user_js(profile_dir: &Path, socks_port: u16) -> Result<()> {
    write_camoufox_user_js_for_target(profile_dir, &ProxyTarget::LocalPort(socks_port))
}

/// 写入 Camoufox `user.js`（支持本地桥接端口 / 前置代理 / 直连跟随系统代理）。
pub fn write_camoufox_user_js_for_target(
    profile_dir: &Path,
    target: &ProxyTarget,
) -> Result<()> {
    std::fs::create_dir_all(profile_dir)
        .with_context(|| format!("创建 Profile 目录失败: {}", profile_dir.display()))?;

    let mut proxy_lines: Vec<String> = Vec::new();
    match target {
        ProxyTarget::LocalPort(socks_port) => {
            proxy_lines.push("user_pref(\"network.proxy.type\", 1);".into());
            proxy_lines.push("user_pref(\"network.proxy.http\", \"\");".into());
            proxy_lines.push("user_pref(\"network.proxy.http_port\", 0);".into());
            proxy_lines.push("user_pref(\"network.proxy.ssl\", \"\");".into());
            proxy_lines.push("user_pref(\"network.proxy.ssl_port\", 0);".into());
            proxy_lines.push("user_pref(\"network.proxy.socks\", \"127.0.0.1\");".into());
            proxy_lines.push(format!("user_pref(\"network.proxy.socks_port\", {socks_port});"));
            proxy_lines.push("user_pref(\"network.proxy.socks_version\", 5);".into());
            proxy_lines.push("user_pref(\"network.proxy.socks_remote_dns\", true);".into());
        }
        ProxyTarget::LocalHop(raw_hop) => {
            let trimmed = raw_hop.trim();
            let (is_http, host, port) = if trimmed.contains("://") {
                match url::Url::parse(trimmed) {
                    Ok(u) => {
                        let scheme = u.scheme().to_ascii_lowercase();
                        let h = u
                            .host_str()
                            .unwrap_or("127.0.0.1")
                            .trim_matches(['[', ']'])
                            .to_string();
                        let p = u.port().unwrap_or(7890);
                        (scheme == "http" || scheme == "https", h, p)
                    }
                    Err(_) => (false, "127.0.0.1".to_string(), 7890),
                }
            } else if let Some((h, p)) = trimmed.rsplit_once(':') {
                (
                    false,
                    h.trim().trim_matches(['[', ']']).to_string(),
                    p.trim().parse::<u16>().unwrap_or(7890),
                )
            } else {
                (false, "127.0.0.1".to_string(), 7890)
            };
            proxy_lines.push("user_pref(\"network.proxy.type\", 1);".into());
            if is_http {
                proxy_lines.push(format!("user_pref(\"network.proxy.http\", \"{host}\");"));
                proxy_lines.push(format!("user_pref(\"network.proxy.http_port\", {port});"));
                proxy_lines.push(format!("user_pref(\"network.proxy.ssl\", \"{host}\");"));
                proxy_lines.push(format!("user_pref(\"network.proxy.ssl_port\", {port});"));
                proxy_lines.push("user_pref(\"network.proxy.socks\", \"\");".into());
                proxy_lines.push("user_pref(\"network.proxy.socks_port\", 0);".into());
                proxy_lines.push("user_pref(\"network.proxy.socks_remote_dns\", false);".into());
            } else {
                proxy_lines.push("user_pref(\"network.proxy.http\", \"\");".into());
                proxy_lines.push("user_pref(\"network.proxy.http_port\", 0);".into());
                proxy_lines.push("user_pref(\"network.proxy.ssl\", \"\");".into());
                proxy_lines.push("user_pref(\"network.proxy.ssl_port\", 0);".into());
                proxy_lines.push(format!("user_pref(\"network.proxy.socks\", \"{host}\");"));
                proxy_lines.push(format!("user_pref(\"network.proxy.socks_port\", {port});"));
                proxy_lines.push("user_pref(\"network.proxy.socks_version\", 5);".into());
                proxy_lines.push("user_pref(\"network.proxy.socks_remote_dns\", true);".into());
            }
        }
        ProxyTarget::Direct => {
            // 代理出口已关闭且未配置前置跳板：使用系统代理设置（兼容 Clash 系统代理 / TUN），清空旧 socks 配置
            proxy_lines.push("user_pref(\"network.proxy.type\", 5);".into());
            proxy_lines.push("user_pref(\"network.proxy.http\", \"\");".into());
            proxy_lines.push("user_pref(\"network.proxy.http_port\", 0);".into());
            proxy_lines.push("user_pref(\"network.proxy.ssl\", \"\");".into());
            proxy_lines.push("user_pref(\"network.proxy.ssl_port\", 0);".into());
            proxy_lines.push("user_pref(\"network.proxy.socks\", \"\");".into());
            proxy_lines.push("user_pref(\"network.proxy.socks_port\", 0);".into());
            proxy_lines.push("user_pref(\"network.proxy.socks_remote_dns\", false);".into());
        }
    }

    let mut lines: Vec<String> = vec![
        "// agy-route managed Camoufox preferences".into(),
        "user_pref(\"remote.active-protocols\", 1);".into(),
        "user_pref(\"devtools.chrome.enabled\", true);".into(),
        "user_pref(\"devtools.debugger.remote-enabled\", true);".into(),
        "user_pref(\"browser.shell.checkDefaultBrowser\", false);".into(),
        "user_pref(\"network.dns.disableIPv6\", false);".into(),
        "user_pref(\"keyword.enabled\", true);".into(),
        "user_pref(\"browser.startup.page\", 1);".into(),
        "user_pref(\"browser.startup.homepage\", \"about:home\");".into(),
        "user_pref(\"browser.newtabpage.enabled\", true);".into(),
        "user_pref(\"browser.toolbars.bookmarks.visibility\", \"always\");".into(),
        "user_pref(\"browser.sessionhistory.max_entries\", 50);".into(),
        "user_pref(\"browser.sessionstore.max_tabs_undo\", 10);".into(),
    ];
    lines.extend(proxy_lines);
    lines.extend([
        "user_pref(\"network.proxy.no_proxies_on\", \"localhost, 127.0.0.1, ::1\");".into(),
        "user_pref(\"network.proxy.allow_hijacking_localhost\", false);".into(),
        "user_pref(\"media.peerconnection.enabled\", false);".into(),
        "user_pref(\"network.trr.mode\", 5);".into(),
        "user_pref(\"network.http.http3.enabled\", false);".into(),
    ]);

    let mut content = lines.join("\n");
    content.push('\n');
    std::fs::write(profile_dir.join("user.js"), content)
        .with_context(|| format!("写入 user.js 失败: {}", profile_dir.display()))?;
    Ok(())
}

/// 将 Camoufox config 对象剥离有头模式下干扰缩放的窗口锁字段后，按 UTF-8 安全边界拆分为 `CAMOU_CONFIG_1..N`。
pub fn build_camou_config_chunks(saved_fp: &Value) -> Result<Vec<(String, String)>> {
    build_camou_config_chunks_with_addons(saved_fp, &[])
}

/// 在保留固定指纹的基础上，按需向 `CAMOU_CONFIG` 注入未打包 Firefox 扩展目录列表（触发 Camoufox 原生 `installTemporaryAddon`）
/// 及 `allowAddonNewtab = true`（允许扩展正常打开标签页）。
pub fn build_camou_config_chunks_with_addons(
    saved_fp: &Value,
    addon_dirs: &[PathBuf],
) -> Result<Vec<(String, String)>> {
    let raw_cfg = saved_fp.get("config").unwrap_or(saved_fp);
    let mut clean = raw_cfg
        .as_object()
        .cloned()
        .ok_or_else(|| anyhow!("camoufox-fingerprint.json 缺少有效的 config 对象"))?;

    // 仅剥离会锁死有头模式窗口缩放的 `window.*` 与 `showcursor`，保留 `screen.*` 分辨率伪装避免暴露宿主机真实屏幕尺寸。
    clean.retain(|k, _| !k.starts_with("window.") && k != "showcursor");

    let valid_addons: Vec<String> = addon_dirs
        .iter()
        .filter(|dir| dir.join("manifest.json").is_file())
        .map(|dir| {
            std::fs::canonicalize(dir)
                .unwrap_or_else(|_| dir.to_path_buf())
                .to_string_lossy()
                .trim_start_matches(r"\\?\")
                .to_string()
        })
        .collect();
    if !valid_addons.is_empty() {
        clean.insert("addons".into(), json!(valid_addons));
        clean.insert("allowAddonNewtab".into(), json!(true));
    }

    let encoded = serde_json::to_string(&Value::Object(clean))?;
    let mut chunks = Vec::new();
    let mut start = 0usize;
    let mut idx = 1usize;

    while start < encoded.len() {
        let mut end = (start + CAMOU_ENV_CHUNK_BYTES).min(encoded.len());
        while end < encoded.len() && !encoded.is_char_boundary(end) {
            end -= 1;
        }
        chunks.push((format!("CAMOU_CONFIG_{idx}"), encoded[start..end].to_string()));
        start = end;
        idx += 1;
    }

    Ok(chunks)
}

fn normalize_path_key(p: &Path) -> String {
    let abs = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    #[cfg(windows)]
    {
        let s = abs.to_string_lossy().replace('/', "\\").to_ascii_lowercase();
        s.trim_start_matches(r"\\?\")
            .trim_end_matches('\\')
            .to_string()
    }
    #[cfg(not(windows))]
    {
        abs.to_string_lossy().trim_end_matches('/').to_string()
    }
}

/// 供 UI 匹配运行中浏览器窗口的 Profile 路径归一化键。
pub fn normalize_profile_dir_key(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches('"');
    if trimmed.is_empty() {
        return String::new();
    }
    normalize_path_key(Path::new(trimmed))
}

/// 扫描当前运行中的全部 Camoufox / Firefox 进程，返回正在使用的归一化 Profile 目录集合。
pub fn list_running_browser_profiles() -> HashSet<String> {
    let mut running = HashSet::new();
    let mut sys = System::new();
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        ProcessRefreshKind::new().with_cmd(UpdateKind::OnlyIfNotSet),
    );

    for proc in sys.processes().values() {
        let name = proc.name().to_string_lossy().to_ascii_lowercase();
        if !name.contains("camoucat") && !name.contains("camoufox") && !name.contains("firefox") {
            continue;
        }
        let args: Vec<String> = proc
            .cmd()
            .iter()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        for (idx, arg) in args.iter().enumerate() {
            if arg.eq_ignore_ascii_case("-profile") || arg.eq_ignore_ascii_case("--profile") {
                if let Some(next) = args.get(idx + 1) {
                    let key = normalize_profile_dir_key(next);
                    if !key.is_empty() {
                        running.insert(key);
                    }
                }
            }
        }
    }
    running
}

/// 检查指定 Profile 目录当前是否已有存活的 Camoufox 进程在使用。
pub fn is_profile_running(profile_dir: &Path) -> bool {
    let target = normalize_path_key(profile_dir);
    if target.is_empty() {
        return false;
    }
    list_running_browser_profiles().contains(&target)
}

fn sanitize_slug(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch.to_ascii_lowercase());
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches('-');
    let clipped: String = trimmed.chars().take(28).collect();
    if clipped.is_empty() {
        "profile".to_string()
    } else {
        clipped
    }
}

/// 为指定账号准备（或新建）隔离浏览器 Profile 目录（支持无绑定代理节点场景）。返回 `(profile_dir, created_new)`。
pub fn ensure_account_profile_for_country(
    store: &Store,
    settings: &AppSettings,
    account: &AccountRecord,
    country_code: Option<&str>,
    ff_major: u32,
) -> Result<(PathBuf, bool)> {
    if let Some(existing) = account
        .browser_profile_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let p = PathBuf::from(existing);
        if p.is_dir() {
            ensure_fingerprint_file(&p, country_code, ff_major)?;
            return Ok((p, false));
        }
    }

    let root = resolve_profiles_root(settings, store.data_dir());
    let local_part = account.email.split('@').next().unwrap_or("account");
    let short_id = &uuid::Uuid::new_v4().to_string()[..8];
    let dir_name = format!("{}-cfx-{short_id}", sanitize_slug(local_part));
    let profile_dir = root.join(dir_name);
    ensure_fingerprint_file(&profile_dir, country_code, ff_major)?;
    store.bind_account_browser_profile(&account.id, Some(&profile_dir.display().to_string()))?;
    Ok((profile_dir, true))
}

/// 为指定账号准备（或新建）隔离浏览器 Profile 目录。返回 `(profile_dir, created_new)`。
pub fn ensure_account_profile(
    store: &Store,
    settings: &AppSettings,
    account: &AccountRecord,
    proxy: &ProxyNode,
    ff_major: u32,
) -> Result<(PathBuf, bool)> {
    ensure_account_profile_for_country(store, settings, account, proxy.country_code.as_deref(), ff_major)
}

/// 为 OAuth 新增账号准备独立隔离浏览器 Profile 目录（支持无代理节点名称与国家码）。
pub fn create_oauth_profile_named(
    settings: &AppSettings,
    data_dir: &Path,
    label: &str,
    country_code: Option<&str>,
) -> Result<PathBuf> {
    let status = detect_camoufox(settings, data_dir);
    let ff_major = parse_firefox_major(status.version.as_deref());
    let root = resolve_profiles_root(settings, data_dir);
    let short_id = &uuid::Uuid::new_v4().to_string()[..8];
    let dir_name = format!("{}-cfx-{short_id}", sanitize_slug(label));
    let profile_dir = root.join(dir_name);
    ensure_fingerprint_file(&profile_dir, country_code, ff_major)?;
    Ok(profile_dir)
}

/// 为 OAuth 新增账号准备独立隔离浏览器 Profile 目录（授权成功后直接绑定到新账号，无需移动文件）。
pub fn create_oauth_profile(
    settings: &AppSettings,
    data_dir: &Path,
    proxy: &ProxyNode,
) -> Result<PathBuf> {
    create_oauth_profile_named(settings, data_dir, &proxy.name, proxy.country_code.as_deref())
}

/// 底层启动 Camoufox 实例（若该 Profile 已在运行则复用当前窗口开新标签页，避免锁冲突）。
pub fn launch_camoufox_profile(
    settings: &AppSettings,
    data_dir: &Path,
    profile_dir: &Path,
    country_code: Option<&str>,
    socks_port: u16,
    target_url: Option<&str>,
) -> Result<BrowserLaunchOutcome> {
    let mut auto_addons = Vec::new();
    if settings.gemini_bridge_auto_inject_addon {
        if let Some(addon_dir) = crate::core::gemini_bridge::detect_firefox_addon_dir(data_dir) {
            auto_addons.push(addon_dir);
        }
    }
    launch_camoufox_profile_with_addons(
        settings,
        data_dir,
        profile_dir,
        country_code,
        socks_port,
        target_url,
        &auto_addons,
    )
}

/// 底层启动 Camoufox 实例并显式指定需要挂载的未打包 Firefox 扩展目录。
pub fn launch_camoufox_profile_with_addons(
    settings: &AppSettings,
    data_dir: &Path,
    profile_dir: &Path,
    country_code: Option<&str>,
    socks_port: u16,
    target_url: Option<&str>,
    addon_dirs: &[PathBuf],
) -> Result<BrowserLaunchOutcome> {
    launch_camoufox_profile_for_target_with_addons(
        settings,
        data_dir,
        profile_dir,
        country_code,
        &ProxyTarget::LocalPort(socks_port),
        target_url,
        addon_dirs,
    )
}

/// 底层启动 Camoufox 实例（支持任意出站目标：本地桥接 / 前置代理 / 直连跟随系统代理）。
pub fn launch_camoufox_profile_for_target(
    settings: &AppSettings,
    data_dir: &Path,
    profile_dir: &Path,
    country_code: Option<&str>,
    target: &ProxyTarget,
    target_url: Option<&str>,
) -> Result<BrowserLaunchOutcome> {
    let mut auto_addons = Vec::new();
    if settings.gemini_bridge_auto_inject_addon {
        if let Some(addon_dir) = crate::core::gemini_bridge::detect_firefox_addon_dir(data_dir) {
            auto_addons.push(addon_dir);
        }
    }
    launch_camoufox_profile_for_target_with_addons(
        settings,
        data_dir,
        profile_dir,
        country_code,
        target,
        target_url,
        &auto_addons,
    )
}

/// 底层启动 Camoufox 实例（支持任意出站目标并显式指定扩展目录）。
pub fn launch_camoufox_profile_for_target_with_addons(
    settings: &AppSettings,
    data_dir: &Path,
    profile_dir: &Path,
    country_code: Option<&str>,
    target: &ProxyTarget,
    target_url: Option<&str>,
    addon_dirs: &[PathBuf],
) -> Result<BrowserLaunchOutcome> {
    let status = detect_camoufox(settings, data_dir);
    let exe_str = status.executable.ok_or_else(|| {
        anyhow!(
            "未检测到 Camoufox 内核（{}）。请先在设置页一键安装或指定路径后重试",
            camoufox_bin_name()
        )
    })?;
    let exe_path = PathBuf::from(&exe_str);
    #[cfg(target_os = "macos")]
    strip_macos_quarantine_if_needed(&exe_path);
    let ff_major = parse_firefox_major(status.version.as_deref());
    let abs_dir = std::fs::canonicalize(profile_dir).unwrap_or_else(|_| profile_dir.to_path_buf());
    let abs_dir_clean = PathBuf::from(
        abs_dir
            .to_string_lossy()
            .trim_start_matches(r"\\?\")
            .to_string(),
    );

    let fp = ensure_fingerprint_file(&abs_dir_clean, country_code, ff_major)?;
    let url_clean = target_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    fn read_user_js_socks_port(profile_dir: &Path) -> Option<u16> {
        let raw = std::fs::read_to_string(profile_dir.join("user.js")).ok()?;
        for line in raw.lines() {
            let t = line.trim();
            if let Some(rest) = t.strip_prefix("user_pref(\"network.proxy.socks_port\"") {
                let digits: String = rest
                    .trim_start_matches(|c: char| !c.is_ascii_digit())
                    .chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect();
                if let Ok(port) = digits.parse::<u16>() {
                    return Some(port);
                }
            }
        }
        None
    }

    let reported_port = match target {
        ProxyTarget::LocalPort(p) => *p,
        _ => 0,
    };

    if is_profile_running(&abs_dir_clean) {
        if let ProxyTarget::LocalPort(socks_port) = target {
            match read_user_js_socks_port(&abs_dir_clean) {
                Some(existing_port) if existing_port == *socks_port => {}
                Some(existing_port) => {
                    bail!(
                        "该隔离窗口仍在运行并绑定旧代理端口 :{existing_port}，与当前目标出口 :{socks_port} 不一致；请先关闭该 Camoufox 窗口后再重新打开以防出口串号"
                    );
                }
                None => {
                    bail!(
                        "该隔离窗口仍在运行，但无法核验其当前绑定的代理端口（user.js 缺失或异常）；请先关闭该 Camoufox 窗口后再重新打开以防出口泄漏"
                    );
                }
            }
        }
        let mut cmd = Command::new(&exe_path);
        cmd.arg("-profile").arg(&abs_dir_clean);
        if let Some(ref u) = url_clean {
            cmd.arg("-new-tab").arg(u);
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        cmd.spawn()
            .with_context(|| format!("向运行中的 Camoufox 窗口发送打开指令失败: {}", exe_path.display()))?;
        return Ok(BrowserLaunchOutcome {
            profile_dir: abs_dir_clean,
            local_port: reported_port,
            reused_running: true,
            created_profile: false,
            target_url: url_clean,
        });
    }

    // 冷启动：按目标写入代理配置并清理残留锁文件
    write_camoufox_user_js_for_target(&abs_dir_clean, target)?;
    for lock_name in ["parent.lock", "lock", ".parentlock"] {
        let _ = std::fs::remove_file(abs_dir_clean.join(lock_name));
    }

    let chunks = build_camou_config_chunks_with_addons(&fp, addon_dirs)?;
    let mut cmd = Command::new(&exe_path);
    cmd.arg("-no-remote")
        .arg("-profile")
        .arg(&abs_dir_clean);
    if let Some(ref u) = url_clean {
        cmd.arg(u);
    }

    // 清理可能继承的旧 CAMOU_CONFIG_*，注入当前 Profile 指纹分片
    for (k, _) in std::env::vars() {
        if k.starts_with("CAMOU_CONFIG_") {
            cmd.env_remove(k);
        }
    }
    for (k, v) in chunks {
        cmd.env(k, v);
    }

    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd.spawn()
        .with_context(|| format!("启动 Camoufox 失败: {}", exe_path.display()))?;

    Ok(BrowserLaunchOutcome {
        profile_dir: abs_dir_clean,
        local_port: reported_port,
        reused_running: false,
        created_profile: false,
        target_url: url_clean,
    })
}

/// 在 macOS 上启动跨平台编译的 `Camoufox.app` 前自动剥离 `com.apple.quarantine` 隔离属性，
/// 防止未公证应用包被 AMFI / Gatekeeper 在 `execve` 阶段静默 `SIGKILL (-9)` 秒杀。
#[cfg(target_os = "macos")]
fn strip_macos_quarantine_if_needed(exe_path: &Path) {
    let mut target = exe_path;
    for ancestor in exe_path.ancestors() {
        if ancestor
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("app"))
        {
            target = ancestor;
            break;
        }
    }
    let _ = Command::new("/usr/bin/xattr")
        .args(["-d", "-r", "com.apple.quarantine"])
        .arg(target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// 为已收录账号按通用出站目标启动 Camoufox（支持代理出口关闭后走前置代理 / 系统代理）。
pub fn launch_account_browser_for_target(
    store: &Store,
    settings: &AppSettings,
    account: &AccountRecord,
    proxy_opt: Option<&ProxyNode>,
    target: &ProxyTarget,
    target_url: Option<&str>,
    addon_dirs_override: Option<&[PathBuf]>,
) -> Result<BrowserLaunchOutcome> {
    if let Some(proxy) = proxy_opt {
        if !proxy.enabled {
            bail!("账号绑定出口 {} 已被禁用，已阻止打开浏览器（Fail-Closed）", proxy.name);
        }
        if proxy.hk_redirected == Some(true) {
            bail!("账号绑定出口 {} 已标记送中，已阻止打开浏览器（Fail-Closed）", proxy.name);
        }
    }
    let status = detect_camoufox(settings, store.data_dir());
    let ff_major = parse_firefox_major(status.version.as_deref());
    let country = proxy_opt.and_then(|p| p.country_code.as_deref());
    let (profile_dir, created) =
        ensure_account_profile_for_country(store, settings, account, country, ff_major)?;
    let mut outcome = match addon_dirs_override {
        Some(addons) => launch_camoufox_profile_for_target_with_addons(
            settings,
            store.data_dir(),
            &profile_dir,
            country,
            target,
            target_url,
            addons,
        )?,
        None => launch_camoufox_profile_for_target(
            settings,
            store.data_dir(),
            &profile_dir,
            country,
            target,
            target_url,
        )?,
    };
    outcome.created_profile = created;
    Ok(outcome)
}

/// 为已收录账号执行 Fail-Closed 同出口启动 Camoufox。
pub fn launch_account_browser(
    store: &Store,
    settings: &AppSettings,
    account: &AccountRecord,
    proxy: &ProxyNode,
    socks_port: u16,
    target_url: Option<&str>,
) -> Result<BrowserLaunchOutcome> {
    if !proxy.enabled {
        bail!("账号绑定出口 {} 已被禁用，已阻止打开浏览器（Fail-Closed）", proxy.name);
    }
    if proxy.hk_redirected == Some(true) {
        bail!("账号绑定出口 {} 已标记送中，已阻止打开浏览器（Fail-Closed）", proxy.name);
    }

    let status = detect_camoufox(settings, store.data_dir());
    let ff_major = parse_firefox_major(status.version.as_deref());
    let (profile_dir, created) =
        ensure_account_profile(store, settings, account, proxy, ff_major)?;
    let mut outcome = launch_camoufox_profile(
        settings,
        store.data_dir(),
        &profile_dir,
        proxy.country_code.as_deref(),
        socks_port,
        target_url,
    )?;
    outcome.created_profile = created;
    Ok(outcome)
}

/// 为已收录账号执行 Fail-Closed 同出口启动 Camoufox（强制校验并挂载指定扩展目录）。
pub fn launch_account_browser_with_addons(
    store: &Store,
    settings: &AppSettings,
    account: &AccountRecord,
    proxy: &ProxyNode,
    socks_port: u16,
    target_url: Option<&str>,
    addon_dirs: &[PathBuf],
) -> Result<BrowserLaunchOutcome> {
    if !proxy.enabled {
        bail!("账号绑定出口 {} 已被禁用，已阻止打开浏览器（Fail-Closed）", proxy.name);
    }
    if proxy.hk_redirected == Some(true) {
        bail!("账号绑定出口 {} 已标记送中，已阻止打开浏览器（Fail-Closed）", proxy.name);
    }

    let status = detect_camoufox(settings, store.data_dir());
    let ff_major = parse_firefox_major(status.version.as_deref());
    let (profile_dir, created) =
        ensure_account_profile(store, settings, account, proxy, ff_major)?;
    let mut outcome = launch_camoufox_profile_with_addons(
        settings,
        store.data_dir(),
        &profile_dir,
        proxy.country_code.as_deref(),
        socks_port,
        target_url,
        addon_dirs,
    )?;
    outcome.created_profile = created;
    Ok(outcome)
}

/// 邮箱归一化（含 Gmail 点号与 `+tag` 忽略规则，用于精准匹配存量浏览器 Profile）。
pub fn normalize_email_for_match(email: &str) -> String {
    let lower = email.trim().to_ascii_lowercase();
    let Some((user, domain)) = lower.split_once('@') else {
        return lower;
    };
    if domain == "gmail.com" || domain == "googlemail.com" {
        let base = user.split('+').next().unwrap_or(user).replace('.', "");
        format!("{base}@gmail.com")
    } else {
        lower
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RegistryProfilesFile {
    #[serde(default)]
    profiles: HashMap<String, RegistryProfileEntry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RegistryProfileEntry {
    #[serde(default)]
    engine: String,
    #[serde(default)]
    user_data_dir: String,
    #[serde(default)]
    account: Option<RegistryProfileAccount>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RegistryProfileAccount {
    #[serde(default)]
    email: Option<String>,
}

/// 从外部浏览器注册表 JSON（`registry.json`）批量认领存量 Camoufox 登录态 Profile。
/// 优先精确匹配邮箱，其次按 Gmail 点号归一化匹配；已有有效绑定目录的账号不会被覆盖。
pub fn sync_browser_profiles_from_registry(
    store: &Store,
    registry_path: &Path,
) -> Result<ProfileSyncReport> {
    let raw = std::fs::read_to_string(registry_path)
        .with_context(|| format!("读取浏览器台账失败: {}", registry_path.display()))?;
    sync_browser_profiles_from_str(store, &raw)
}

pub fn sync_browser_profiles_from_str(store: &Store, raw: &str) -> Result<ProfileSyncReport> {
    let trimmed = raw.trim_start_matches('\u{feff}').trim();
    let reg: RegistryProfilesFile =
        serde_json::from_str(trimmed).context("解析浏览器 Profile 台账 JSON 失败")?;

    let mut exact_map: HashMap<String, String> = HashMap::new();
    let mut norm_map: HashMap<String, String> = HashMap::new();
    let mut total_camoufox = 0usize;

    for entry in reg.profiles.values() {
        if !entry.engine.eq_ignore_ascii_case("camoufox") {
            continue;
        }
        let dir = entry.user_data_dir.trim();
        if dir.is_empty() || !Path::new(dir).is_dir() {
            continue;
        }
        total_camoufox += 1;
        if let Some(email) = entry
            .account
            .as_ref()
            .and_then(|a| a.email.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            exact_map.insert(email.to_ascii_lowercase(), dir.to_string());
            norm_map.insert(normalize_email_for_match(email), dir.to_string());
        }
    }

    let accounts = store.list_accounts()?;
    let mut matched_updated = 0usize;
    let mut already_bound = 0usize;

    for acc in accounts {
        if let Some(cur) = acc
            .browser_profile_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if Path::new(cur).is_dir() {
                already_bound += 1;
                continue;
            }
        }
        let lower = acc.email.trim().to_ascii_lowercase();
        let norm = normalize_email_for_match(&acc.email);
        if let Some(dir) = exact_map.get(&lower).or_else(|| norm_map.get(&norm)) {
            store.bind_account_browser_profile(&acc.id, Some(dir))?;
            matched_updated += 1;
        }
    }

    Ok(ProfileSyncReport {
        matched_updated,
        already_bound,
        total_camoufox_in_registry: total_camoufox,
    })
}

/// 在线下载安装 Camoufox 内核的实时进度回报。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CamoufoxInstallProgress {
    pub active: bool,
    pub stage: String,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub version: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GithubReleaseResponse {
    tag_name: Option<String>,
    #[serde(default)]
    assets: Vec<GithubReleaseAsset>,
}

#[derive(Clone, Debug, Deserialize)]
struct GithubReleaseAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: Option<u64>,
}

#[cfg_attr(target_os = "macos", allow(dead_code))]
fn select_windows_camoufox_asset(assets: &[GithubReleaseAsset]) -> Option<GithubReleaseAsset> {
    assets
        .iter()
        .find(|a| {
            let lower = a.name.to_ascii_lowercase();
            lower.ends_with(".zip") && lower.contains("win") && lower.contains("x86_64")
        })
        .or_else(|| {
            assets.iter().find(|a| {
                let lower = a.name.to_ascii_lowercase();
                lower.ends_with(".zip") && lower.contains("win")
            })
        })
        .cloned()
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn select_macos_camoufox_asset(
    assets: &[GithubReleaseAsset],
    arch: &str,
) -> Option<GithubReleaseAsset> {
    let want_arm = arch == "aarch64" || arch == "arm64";
    assets
        .iter()
        .find(|a| {
            let lower = a.name.to_ascii_lowercase();
            lower.ends_with(".zip")
                && lower.contains("mac")
                && if want_arm {
                    lower.contains("arm64") || lower.contains("aarch64")
                } else {
                    lower.contains("x86_64") || lower.contains("x64")
                }
        })
        .or_else(|| {
            assets.iter().find(|a| {
                let lower = a.name.to_ascii_lowercase();
                lower.ends_with(".zip") && lower.contains("mac")
            })
        })
        .cloned()
}

fn select_current_platform_camoufox_asset(
    assets: &[GithubReleaseAsset],
) -> Option<GithubReleaseAsset> {
    #[cfg(target_os = "macos")]
    {
        select_macos_camoufox_asset(assets, std::env::consts::ARCH)
    }
    #[cfg(not(target_os = "macos"))]
    {
        select_windows_camoufox_asset(assets)
    }
}

fn format_download_proxy_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains("://") {
        Some(trimmed.to_string())
    } else {
        Some(format!("socks5h://{trimmed}"))
    }
}

fn resolve_installed_camoufox_exe_in_dir(dir: &Path) -> Option<PathBuf> {
    for bin in camoufox_bin_names() {
        let direct = dir.join(bin);
        if direct.is_file() {
            return Some(direct);
        }
    }
    for (bundle_name, bin_name) in [("Camoucat.app", "camoucat"), ("Camoufox.app", "camoufox")] {
        let app_bin = dir
            .join(bundle_name)
            .join("Contents")
            .join("MacOS")
            .join(bin_name);
        if app_bin.is_file() {
            return Some(app_bin);
        }
    }
    None
}

fn find_camoufox_root_in_dir(dir: &Path) -> Option<PathBuf> {
    if resolve_installed_camoufox_exe_in_dir(dir).is_some() {
        return Some(dir.to_path_buf());
    }
    let entries = std::fs::read_dir(dir).ok()?;
    let mut subdirs = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            if resolve_installed_camoufox_exe_in_dir(&p).is_some() {
                return Some(p);
            }
            subdirs.push(p);
        }
    }
    // 兼容部分发行包多嵌套一层根目录的情况
    for sub in subdirs {
        if let Ok(inner_entries) = std::fs::read_dir(&sub) {
            for entry in inner_entries.flatten() {
                let p = entry.path();
                if p.is_dir() && resolve_installed_camoufox_exe_in_dir(&p).is_some() {
                    return Some(p);
                }
            }
        }
    }
    None
}

/// 带退避重试的目录重命名（规避 Windows Defender / 索引器刚解压大目录后短暂锁文件报 `os error 5`）。
fn rename_dir_with_retry(from: &Path, to: &Path, attempts: usize, delay: Duration) -> std::io::Result<()> {
    let mut last_err = None;
    for i in 0..attempts.max(1) {
        match std::fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_err = Some(e);
                if i + 1 < attempts.max(1) {
                    std::thread::sleep(delay);
                }
            }
        }
    }
    Err(last_err.unwrap_or_else(|| std::io::Error::other("rename failed")))
}

#[cfg(windows)]
fn extract_zip_archive(zip_path: &Path, dest_dir: &Path) -> Result<()> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    std::fs::create_dir_all(dest_dir)?;

    let mut errs: Vec<String> = Vec::new();

    // 1. 优先使用 Windows 10/11 原生内置 tar.exe（极速、免加载 .NET/PowerShell）
    match Command::new("tar.exe")
        .creation_flags(CREATE_NO_WINDOW)
        .arg("-xf")
        .arg(zip_path)
        .arg("-C")
        .arg(dest_dir)
        .output()
    {
        Ok(out) if out.status.success() => return Ok(()),
        Ok(out) => {
            let msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
            errs.push(format!("tar.exe: {msg}"));
        }
        Err(e) => errs.push(format!("tar.exe 启动失败: {e}")),
    }

    // 2. 回退 .NET ZipFile 流式解压（支持 >1GB 大 ZIP 且不挑扩展名、不爆内存）
    let dotnet_ps = "Add-Type -AssemblyName System.IO.Compression.FileSystem; [System.IO.Compression.ZipFile]::ExtractToDirectory($env:AGY_ZIP, $env:AGY_DEST)";
    let _ = std::fs::remove_dir_all(dest_dir);
    let _ = std::fs::create_dir_all(dest_dir);
    match Command::new("powershell.exe")
        .creation_flags(CREATE_NO_WINDOW)
        .args(["-NoProfile", "-NonInteractive", "-Command", dotnet_ps])
        .env("AGY_ZIP", zip_path)
        .env("AGY_DEST", dest_dir)
        .output()
    {
        Ok(out) if out.status.success() => return Ok(()),
        Ok(out) => {
            let msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
            errs.push(format!("ZipFile: {msg}"));
        }
        Err(e) => errs.push(format!("ZipFile 启动失败: {e}")),
    }

    // 3. 终极回退 PowerShell Expand-Archive（要求 zip_path 必须为 .zip 后缀）
    let ps = "Expand-Archive -LiteralPath $env:AGY_ZIP -DestinationPath $env:AGY_DEST -Force";
    let out = Command::new("powershell.exe")
        .creation_flags(CREATE_NO_WINDOW)
        .args(["-NoProfile", "-NonInteractive", "-Command", ps])
        .env("AGY_ZIP", zip_path)
        .env("AGY_DEST", dest_dir)
        .output()
        .context("调用系统解压命令失败")?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        errs.push(format!("Expand-Archive: {}", err.trim()));
        bail!("解压 Camoufox/Camoucat ZIP 失败: {}", errs.join(" | "));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn extract_zip_archive(zip_path: &Path, dest_dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dest_dir)?;

    // 使用 macOS 原生 ditto 解包，确保 Camoufox.app 内部 Framework 符号链接与可执行位 100% 完整保留
    let ditto_out = Command::new("/usr/bin/ditto")
        .arg("-x")
        .arg("-k")
        .arg(zip_path)
        .arg(dest_dir)
        .output();
    let ok = match ditto_out {
        Ok(ref o) if o.status.success() => true,
        _ => Command::new("/usr/bin/unzip")
            .args(["-q", "-o"])
            .arg(zip_path)
            .arg("-d")
            .arg(dest_dir)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false),
    };
    if !ok {
        bail!("解压 Camoufox macOS ZIP 压缩包失败");
    }
    // 移除下载隔离扩展属性，防止首次拉起子进程被 Gatekeeper 静默阻断
    let _ = Command::new("/usr/bin/xattr")
        .arg("-cr")
        .arg(dest_dir)
        .output();
    Ok(())
}

#[cfg(not(any(windows, target_os = "macos")))]
fn extract_zip_archive(_zip_path: &Path, _dest_dir: &Path) -> Result<()> {
    bail!("当前平台暂不支持自动解压安装 Camoufox")
}

/// 纯 Rust 在线下载并安装官方最新版 Camoufox/Camoucat 独立内核（Windows / macOS arm64 & x86_64）至 `<data_dir>/camoufox/`，零 Python/Node 依赖。
pub async fn install_camoufox_from_github<F>(
    data_dir: &Path,
    proxy_url_opt: Option<&str>,
    github_download_mirror: &str,
    mut on_progress: F,
) -> Result<(PathBuf, Option<String>)>
where
    F: FnMut(CamoufoxInstallProgress),
{
    let ua = format!("agy-route/1.3 ({}; {})", std::env::consts::OS, std::env::consts::ARCH);
    let proxy_target_opt = proxy_url_opt
        .and_then(format_download_proxy_url)
        .as_deref()
        .map(ProxyTarget::from_hop_setting)
        .filter(|t| !matches!(t, ProxyTarget::Direct));

    on_progress(CamoufoxInstallProgress {
        active: true,
        stage: "正在查询隔离浏览器最新官方版本…".into(),
        downloaded_bytes: 0,
        total_bytes: None,
        version: None,
    });

    // 元数据查询仅几 KB：有代理先试代理，失败回退直连
    let mut api_targets: Vec<ProxyTarget> = Vec::new();
    if let Some(ref pt) = proxy_target_opt {
        api_targets.push(pt.clone());
    }
    api_targets.push(ProxyTarget::Direct);

    let mut release_opt: Option<GithubReleaseResponse> = None;
    let mut api_err: Option<anyhow::Error> = None;
    for t in &api_targets {
        let mut builder = reqwest::Client::builder()
            .user_agent(&ua)
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(30));
        if let Some(pu) = t.reqwest_proxy_url() {
            if let Ok(px) = reqwest::Proxy::all(&pu) {
                builder = builder.no_proxy().proxy(px);
            }
        } else {
            builder = builder.no_proxy();
        }
        let Ok(c) = builder.build() else {
            continue;
        };
        match c
            .get(CAMOUFOX_LATEST_RELEASE_API)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => match resp.json::<GithubReleaseResponse>().await {
                Ok(rel) => {
                    release_opt = Some(rel);
                    break;
                }
                Err(e) => api_err = Some(anyhow!("解析隔离浏览器 Release 元数据失败: {e}")),
            },
            Ok(resp) => api_err = Some(anyhow!("GitHub Releases API 返回 HTTP {}", resp.status())),
            Err(e) => api_err = Some(anyhow!("经 {} 请求 GitHub Releases 失败: {e}", t.display_label())),
        }
    }
    let release = release_opt.ok_or_else(|| {
        api_err.unwrap_or_else(|| {
            anyhow!("请求 GitHub 隔离浏览器 Releases 失败（请检查网络连接或前置代理）")
        })
    })?;

    let asset = select_current_platform_camoufox_asset(&release.assets).ok_or_else(|| {
        anyhow!(
            "在隔离浏览器最新 Release 中未找到适配当前平台 ({}/{}) 的 ZIP 包",
            std::env::consts::OS,
            std::env::consts::ARCH
        )
    })?;
    let dl_url_lower = asset.browser_download_url.trim().to_ascii_lowercase();
    if !(dl_url_lower.starts_with("https://github.com/")
        || dl_url_lower.starts_with("https://objects.githubusercontent.com/")
        || dl_url_lower.starts_with("https://release-assets.githubusercontent.com/"))
    {
        bail!(
            "安全拦截：拒绝从非 GitHub 官方 HTTPS 域下载隔离浏览器 ({})",
            asset.browser_download_url
        );
    }
    let tag_ver = release.tag_name.clone();

    std::fs::create_dir_all(data_dir)?;
    let part_zip = data_dir.join("camoufox-download.zip.part");
    let ready_zip = data_dir.join("camoufox-download.zip");
    let _ = std::fs::remove_file(&part_zip);
    let _ = std::fs::remove_file(&ready_zip);

    on_progress(CamoufoxInstallProgress {
        active: true,
        stage: format!("开始下载 {}", asset.name),
        downloaded_bytes: 0,
        total_bytes: asset.size,
        version: tag_ver.clone(),
    });

    let proxy_list: Vec<ProxyTarget> = proxy_target_opt.into_iter().collect();
    let candidates = crate::core::updater::build_github_download_candidates(
        &asset.browser_download_url,
        github_download_mirror,
        &proxy_list,
    );
    let outcome = crate::core::updater::download_file_with_mirror_fallback(
        &part_zip,
        &candidates,
        &ua,
        10 * 1024 * 1024,
        None,
        |p| {
            on_progress(CamoufoxInstallProgress {
                active: true,
                stage: p.stage,
                downloaded_bytes: p.downloaded_bytes,
                total_bytes: p.total_bytes.or(asset.size),
                version: tag_ver.clone(),
            });
        },
    )
    .await
    .with_context(|| format!("下载 {} 失败", asset.name))?;
    let downloaded = outcome.downloaded_bytes;

    // 重命名为标准 .zip 后缀，确保 PowerShell Expand-Archive 等工具均可正常识别
    std::fs::rename(&part_zip, &ready_zip)
        .with_context(|| format!("准备压缩包 {} 失败", ready_zip.display()))?;

    on_progress(CamoufoxInstallProgress {
        active: true,
        stage: "下载完成，正在解压安装内核…".into(),
        downloaded_bytes: downloaded,
        total_bytes: Some(downloaded),
        version: tag_ver.clone(),
    });

    let staging_dir = data_dir.join("camoufox-staging");
    let _ = std::fs::remove_dir_all(&staging_dir);
    let zip_clone = ready_zip.clone();
    let staging_clone = staging_dir.clone();
    let extract_res = tokio::task::spawn_blocking(move || extract_zip_archive(&zip_clone, &staging_clone))
        .await
        .map_err(|e| anyhow!("解压任务异常: {e}"))
        .and_then(|r| r);
    if let Err(e) = extract_res {
        let _ = std::fs::remove_dir_all(&staging_dir);
        let _ = std::fs::remove_file(&ready_zip);
        return Err(e);
    }

    let extracted_root = find_camoufox_root_in_dir(&staging_dir).ok_or_else(|| {
        let _ = std::fs::remove_dir_all(&staging_dir);
        let _ = std::fs::remove_file(&ready_zip);
        anyhow!(
            "解压后未找到浏览器主程序（{}）",
            camoufox_bin_names().join(" / ")
        )
    })?;

    let target_dir = data_dir.join("camoufox");
    let backup_dir = data_dir.join("camoufox-old");
    let _ = std::fs::remove_dir_all(&backup_dir);
    if target_dir.exists() {
        if let Err(e) = rename_dir_with_retry(&target_dir, &backup_dir, 8, Duration::from_millis(400)) {
            let _ = std::fs::remove_dir_all(&staging_dir);
            let _ = std::fs::remove_file(&ready_zip);
            return Err(anyhow!(
                "无法替换旧 Camoufox 目录 {}（请先关闭所有已打开的隔离浏览器窗口）: {e}",
                target_dir.display()
            ));
        }
    }
    if let Err(e) = rename_dir_with_retry(&extracted_root, &target_dir, 10, Duration::from_millis(500)) {
        if backup_dir.exists() {
            let _ = rename_dir_with_retry(&backup_dir, &target_dir, 5, Duration::from_millis(300));
        }
        let _ = std::fs::remove_dir_all(&staging_dir);
        let _ = std::fs::remove_file(&ready_zip);
        return Err(anyhow!(
            "安装隔离浏览器到 {} 失败（可能被杀软短暂占用，可稍后重试）: {e}",
            target_dir.display()
        ));
    }
    let _ = std::fs::remove_dir_all(&staging_dir);
    let _ = std::fs::remove_dir_all(&backup_dir);
    let _ = std::fs::remove_file(&ready_zip);

    let exe_path = resolve_installed_camoufox_exe_in_dir(&target_dir)
        .unwrap_or_else(|| target_dir.join(camoufox_bin_name()));
    let detected_ver = read_camoufox_version(&exe_path).or(tag_ver);

    on_progress(CamoufoxInstallProgress {
        active: false,
        stage: "Camoufox 内核安装完成".into(),
        downloaded_bytes: downloaded,
        total_bytes: Some(downloaded),
        version: detected_ver.clone(),
    });

    Ok((exe_path, detected_ver))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn select_windows_camoufox_asset_picks_win_x86_64_zip() {
        let assets = vec![
            GithubReleaseAsset {
                name: "camoufox-135.0.1-beta.24-lin.x86_64.zip".into(),
                browser_download_url: "https://example.com/lin.zip".into(),
                size: Some(90_000_000),
            },
            GithubReleaseAsset {
                name: "camoufox-135.0.1-beta.24-win.x86_64.zip".into(),
                browser_download_url: "https://example.com/win.zip".into(),
                size: Some(95_000_000),
            },
            GithubReleaseAsset {
                name: "camoufox-135.0.1-beta.24-mac.arm64.zip".into(),
                browser_download_url: "https://example.com/mac.zip".into(),
                size: Some(92_000_000),
            },
        ];
        let picked = select_windows_camoufox_asset(&assets).unwrap();
        assert_eq!(picked.browser_download_url, "https://example.com/win.zip");
        let picked_mac = select_macos_camoufox_asset(&assets, "aarch64").unwrap();
        assert_eq!(picked_mac.browser_download_url, "https://example.com/mac.zip");
        assert_eq!(
            format_download_proxy_url("127.0.0.1:7897").as_deref(),
            Some("socks5h://127.0.0.1:7897")
        );
        assert_eq!(
            format_download_proxy_url("http://127.0.0.1:7890").as_deref(),
            Some("http://127.0.0.1:7890")
        );
        assert_eq!(format_download_proxy_url("   "), None);
    }

    #[test]
    fn gmail_dot_normalization_works() {
        assert_eq!(
            normalize_email_for_match("Alice.Smith+test@Gmail.com"),
            "alicesmith@gmail.com"
        );
        assert_eq!(
            normalize_email_for_match("Alice.Bob@outlook.com"),
            "alice.bob@outlook.com"
        );
    }

    #[test]
    fn user_js_sets_socks5_and_bypasses_localhost_for_oauth() {
        let tmp = std::env::temp_dir().join(format!("agy_cfx_ujs_{}", uuid::Uuid::new_v4()));
        write_camoufox_user_js(&tmp, 10905).unwrap();
        let raw = std::fs::read_to_string(tmp.join("user.js")).unwrap();
        assert!(raw.contains("network.proxy.socks_port\", 10905"));
        assert!(raw.contains("network.proxy.socks_remote_dns\", true"));
        assert!(raw.contains("network.proxy.no_proxies_on\", \"localhost, 127.0.0.1, ::1\""));
        assert!(raw.contains("network.proxy.allow_hijacking_localhost\", false"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn camou_config_chunks_strip_window_and_reassemble_valid_json() {
        let mut fp = generate_camoufox_fingerprint(Some("GB"), 135);
        fp["config"]["window.outerWidth"] = json!(1920);
        fp["config"]["screen.width"] = json!(1920);
        fp["config"]["showcursor"] = json!(false);

        let chunks = build_camou_config_chunks(&fp).unwrap();
        assert!(!chunks.is_empty());
        assert_eq!(chunks[0].0, "CAMOU_CONFIG_1");
        let joined: String = chunks.into_iter().map(|(_, v)| v).collect();
        let parsed: Value = serde_json::from_str(&joined).unwrap();
        assert!(parsed.get("window.outerWidth").is_none());
        assert_eq!(parsed["screen.width"], 1920);
        assert!(parsed.get("showcursor").is_none());
        assert_eq!(parsed["timezone"], "Europe/London");
        assert_eq!(parsed["navigator.language"], "en-GB");
    }

    #[test]
    fn ensure_fingerprint_refreshes_region_when_proxy_country_changes_preserving_hw() {
        let tmp = std::env::temp_dir().join(format!("agy_cfx_fp_{}", uuid::Uuid::new_v4()));
        let fp_us = ensure_fingerprint_file(&tmp, Some("US"), 135).unwrap();
        assert_eq!(fp_us["country_code"], "US");
        assert_eq!(fp_us["timezone"], "America/New_York");
        assert_eq!(fp_us["locale"], "en-US");
        let orig_cores = fp_us["config"]["navigator.hardwareConcurrency"].clone();
        let orig_seed = fp_us["config"]["fonts:spacing_seed"].clone();
        let orig_scr_w = fp_us["config"]["screen.width"].clone();

        // 账号换绑到日本节点后，时区与语言应自动联动刷新，同时硬件指纹保持稳定
        let fp_jp = ensure_fingerprint_file(&tmp, Some("JP"), 135).unwrap();
        assert_eq!(fp_jp["country_code"], "JP");
        assert_eq!(fp_jp["timezone"], "Asia/Tokyo");
        assert_eq!(fp_jp["locale"], "ja-JP");
        assert_eq!(fp_jp["config"]["timezone"], "Asia/Tokyo");
        assert_eq!(fp_jp["config"]["navigator.language"], "ja-JP");
        assert_eq!(fp_jp["config"]["headers.Accept-Language"], "ja-JP,ja;q=0.9");
        assert_eq!(fp_jp["config"]["navigator.hardwareConcurrency"], orig_cores);
        assert_eq!(fp_jp["config"]["fonts:spacing_seed"], orig_seed);
        assert_eq!(fp_jp["config"]["screen.width"], orig_scr_w);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn camou_config_chunks_inject_valid_addons_and_allow_newtab() {
        let tmp = std::env::temp_dir().join(format!("agy_cfx_addon_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(tmp.join("manifest.json"), r#"{"manifest_version":3}"#).unwrap();

        let fp = generate_camoufox_fingerprint(Some("US"), 135);
        let chunks = build_camou_config_chunks_with_addons(&fp, std::slice::from_ref(&tmp)).unwrap();
        let joined: String = chunks.into_iter().map(|(_, v)| v).collect();
        let parsed: Value = serde_json::from_str(&joined).unwrap();
        assert_eq!(parsed["allowAddonNewtab"], true);
        let addons = parsed["addons"].as_array().unwrap();
        assert_eq!(addons.len(), 1);
        assert!(addons[0].as_str().unwrap().contains("agy_cfx_addon_"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn find_camoufox_root_recognizes_both_camoucat_and_camoufox() {
        let tmp = std::env::temp_dir().join(format!("agy_camoucat_test_{}", uuid::Uuid::new_v4()));
        let nested_cat = tmp.join("pkg").join("camoucat-159");
        std::fs::create_dir_all(&nested_cat).unwrap();
        let cat_bin = if cfg!(windows) {
            "camoucat.exe"
        } else {
            "camoucat"
        };
        std::fs::write(nested_cat.join(cat_bin), b"bin").unwrap();
        assert_eq!(find_camoufox_root_in_dir(&tmp), Some(nested_cat.clone()));
        assert_eq!(
            resolve_installed_camoufox_exe_in_dir(&nested_cat),
            Some(nested_cat.join(cat_bin))
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
