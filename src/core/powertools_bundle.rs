//! 编译期完整内嵌原版 MIT Antigravity Powertools 纯浏览器前端包（16 个 JS/MJS 模块，零 Node.js 依赖），
//! 并提供 `declared_native_names` 词法扫描、`native_source` 装配与 `powertools-data/settings.json` 持久化。

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde_json::{Map, Value, json};

pub const PLUGIN_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const PASTE_FILE_MAX_BYTES: usize = 32 * 1024 * 1024;
pub const HOST_BINDING_NAME: &str = "__agyPowertoolsHost";
pub const PASTE_BINDING_NAME: &str = "__agyPowertoolsPasteHost";

// 精简内嵌核心纯浏览器前端模块（MIT License: Copyright (c) 2026 WhiteBr1ck and contributors）
// 已裁剪与多账号切号无关的 C 类外挂（SSH 粘贴、侧栏/输入框拖放、自动审批、侧栏监控分组），减少 ~190 KB 注入体积与 DOM 侵入
const MOD_DASHBOARD: &str = include_str!("../../assets/native_ui/dashboard.mjs");
const MOD_CACHE: &str = include_str!("../../assets/native_ui/cache.mjs");
const MOD_ACCOUNT_HELPERS: &str = include_str!("../../assets/native_ui/account-helpers.mjs");
const MOD_ZH_TW: &str = include_str!("../../assets/native_ui/zh-tw.mjs");
const MOD_BINDINGS: &str = include_str!("../../assets/native_ui/native-bindings.js");
const MOD_CLIENT: &str = include_str!("../../assets/native_ui/native-client.js");
const MOD_I18N: &str = include_str!("../../assets/native_ui/native-i18n.js");
const MOD_CALENDAR: &str = include_str!("../../assets/native_ui/calendar-vendor.js");
const MOD_FONTS: &str = include_str!("../../assets/native_ui/native-fonts.js");
const MOD_PANELS: &str = include_str!("../../assets/native_ui/native-panels.js");
const MOD_UI: &str = include_str!("../../assets/native_ui/native-ui.js");

struct AssembledBundle {
    dashboard: String,
    cache: String,
    account_helpers: String,
    zh_tw: String,
    scripts: String,
    bundle_hash: String,
}

fn fnv1a_hex16(parts: &[&str]) -> String {
    let mut h1: u64 = 0xcbf2_9ce4_8422_2325;
    let mut h2: u64 = 0x8422_2325_cbf2_9ce4;
    for part in parts {
        for &b in part.as_bytes() {
            h1 ^= b as u64;
            h1 = h1.wrapping_mul(0x0100_0000_01b3);
            h2 = h2.wrapping_mul(0x0100_0000_01b3) ^ (b as u64);
        }
    }
    format!("{:08x}{:08x}", (h1 ^ (h1 >> 32)) as u32, (h2 ^ (h2 >> 32)) as u32)
}

fn bundle() -> &'static AssembledBundle {
    static BUNDLE: OnceLock<AssembledBundle> = OnceLock::new();
    BUNDLE.get_or_init(|| {
        let dashboard = MOD_DASHBOARD.replace("export function", "function");
        let cache = MOD_CACHE.replace("export function", "function");
        let account_helpers = MOD_ACCOUNT_HELPERS.replace("export function", "function");
        let zh_tw = MOD_ZH_TW.replace("export function", "function");
        let scripts = [
            MOD_CLIENT,
            MOD_I18N,
            MOD_CALENDAR,
            MOD_FONTS,
            MOD_PANELS,
            MOD_UI,
        ]
        .join("\n");

        let bundle_hash = fnv1a_hex16(&[
            PLUGIN_VERSION,
            &dashboard,
            &cache,
            &account_helpers,
            &zh_tw,
            MOD_BINDINGS,
            &scripts,
        ]);

        AssembledBundle {
            dashboard,
            cache,
            account_helpers,
            zh_tw,
            scripts,
            bundle_hash,
        }
    })
}

pub fn native_bundle_hash() -> &'static str {
    &bundle().bundle_hash
}

/// 等价于 `/(?:\b(?:var|const|let)\s+|[,;])([A-Za-z_$][\w$]*)\s*=|\bfunction\s*\*?\s+([A-Za-z_$][\w$]*)\s*\(/g`，
/// 零正则依赖高速提取 `main.js` 顶层声明名与 `function` / `function*` 声明名（适配 Antigravity 2.39.0+ Closure IIFE）。
pub fn declared_native_names(source: &str) -> Vec<String> {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut seen = HashSet::new();
    let mut out = Vec::new();

    let is_ident_start = |b: u8| b.is_ascii_alphabetic() || b == b'_' || b == b'$';
    let is_ident_cont = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'$';

    let mut i = 0usize;
    while i < len {
        let b = bytes[i];
        // 分支 1: `function [*] <ident>(`
        if b == b'f'
            && (i == 0 || !is_ident_cont(bytes[i - 1]))
            && bytes[i..].starts_with(b"function")
        {
            let mut p = i + 8;
            let mut had_ws = false;
            while p < len && bytes[p].is_ascii_whitespace() {
                had_ws = true;
                p += 1;
            }
            let mut had_star = false;
            if p < len && bytes[p] == b'*' {
                had_star = true;
                p += 1;
                while p < len && bytes[p].is_ascii_whitespace() {
                    p += 1;
                }
            }
            if (had_ws || had_star) && p < len && is_ident_start(bytes[p]) {
                let start = p;
                let mut end = start + 1;
                while end < len && is_ident_cont(bytes[end]) {
                    end += 1;
                }
                let mut lp = end;
                while lp < len && bytes[lp].is_ascii_whitespace() {
                    lp += 1;
                }
                if lp < len && bytes[lp] == b'(' {
                    let ident = &source[start..end];
                    if seen.insert(ident.to_string()) {
                        out.push(ident.to_string());
                    }
                    i = lp + 1;
                    continue;
                }
            }
        }

        // 分支 2: `(var|const|let) <ident> =` 或 `[,;] <ident> =`
        let trigger_pos = if b == b',' || b == b';' {
            Some(i + 1)
        } else if (i == 0 || !is_ident_cont(bytes[i - 1]))
            && ((b == b'v' && bytes[i..].starts_with(b"var"))
                || (b == b'l' && bytes[i..].starts_with(b"let"))
                || (b == b'c' && bytes[i..].starts_with(b"const")))
        {
            let kw_len = if b == b'c' { 5 } else { 3 };
            let after = i + kw_len;
            if after < len && bytes[after].is_ascii_whitespace() {
                let mut p = after;
                while p < len && bytes[p].is_ascii_whitespace() {
                    p += 1;
                }
                Some(p)
            } else {
                None
            }
        } else {
            None
        };

        if let Some(start) = trigger_pos {
            if start < len && is_ident_start(bytes[start]) {
                let mut end = start + 1;
                while end < len && is_ident_cont(bytes[end]) {
                    end += 1;
                }
                let mut eq = end;
                while eq < len && bytes[eq].is_ascii_whitespace() {
                    eq += 1;
                }
                if eq < len && bytes[eq] == b'=' && bytes.get(eq + 1) != Some(&b'=') {
                    let ident = &source[start..end];
                    if seen.insert(ident.to_string()) {
                        out.push(ident.to_string());
                    }
                    i = eq + 1;
                    continue;
                }
            }
        }
        i += 1;
    }

    out
}

pub fn default_powertools_settings() -> Value {
    serde_json::from_str(
        r##"{
        "enabled": true,
        "customCssEnabled": false,
        "sshCommandPaste": false,
        "pasteCollapse": false,
        "pasteCollapseThreshold": 2000,
        "sidebarFolderDrop": false,
        "sidebarFolderDropPin": false,
        "customFont": "",
        "customFontWeight": 0,
        "compact": true,
        "userBubbleTint": false,
        "userBubblePreset": "accent",
        "userBubbleColor": "#2F75C3",
        "userBubbleStrength": 20,
        "contextRing": true,
        "speedStats": true,
        "composerIndicatorTone": "semantic",
        "composerIndicatorCompact": false,
        "composerQuota": true,
        "composerQuotaWindow": "both",
        "timing": true,
        "toolDetails": true,
        "turnMeta": false,
        "responseBranch": false,
        "bundledRules": false,
        "messageEdit": false,
        "fileContextMenu": false,
        "sessionSearch": false,
        "autoAllow": false,
        "autoAllowScope": "once",
        "autoAllowTurboOnly": true,
        "progress": true,
        "progressOrb": true,
        "overviewQuota": true,
        "overviewCodexQuota": false,
        "titlebarQuickPanel": false,
        "composerQuotaHalo": false,
        "composerQuotaHaloWindow": "5h",
        "composerQuotaHaloTone": "semantic",
        "composerWorkingBeam": false,
        "composerWorkingBeamPalette": "gemini",
        "composerWorkingBeamSpeed": 100,
        "sidebarRunningBeam": false,
        "sidebarRunningBeamPalette": "sync",
        "sidebarRunningBeamStyle": "sweep",
        "sidebarRunningBeamSpeed": 100,
        "sidebarHideNativeSpinner": false,
        "sidebarRunningGroup": false,
        "sidebarRunningGroupKeepUnread": false,
        "sidebarRunningGroupKeepRead": false,
        "subagentTelemetry": false,
        "keepTurnOutline": false,
        "keepOverviewOpen": false,
        "pinOverview": false,
        "taskbarBadge": false,
        "macAutoRelaunch": false,
        "autoCheckUpdates": false,
        "autoInstallUpdates": false,
        "updateChannel": "stable",
        "multiAccount": true,
        "accountSwitcher": true,
        "accountViewMode": "list",
        "accountQuotaWindow": "5h",
        "autoSwitchAccount": false,
        "autoSwitchQuotaGroup": "any",
        "autoSwitchTriggerPct": 0,
        "autoSwitchMode": "auto",
        "autoSwitchIdleGraceSecs": 5,
        "proxyEnabled": false,
        "proxyUrl": "",
        "proxyBypass": "localhost,127.0.0.1,::1",
        "proxyForceHttp1": false,
        "syncEnabled": false,
        "syncDir": "",
        "syncDeviceName": "",
        "syncSshHosts": "",
        "syncPrivacyMode": false,
        "syncSharedQuotaPool": false,
        "stageUpdates": false,
        "efficientIO": false,
        "language": "zh-CN",
        "overviewRange": "weeklyQuota",
        "pricingMode": "standard",
        "tokenUnit": "compact",
        "currency": "USD",
        "contextLimit": 0,
        "sidebarProjectLimit": 0,
        "betaThinkingTranslate": false,
        "betaActivityTranslate": false,
        "betaSidebarTitleTranslate": false,
        "betaThinkingEngine": "free",
        "betaThinkingDisplay": "replace",
        "betaThinkingTrigger": "auto",
        "betaComposerPredict": false,
        "betaAiModel": "",
        "betaAiTranslateModel": "",
        "betaAiPredictModel": "",
        "externalSubagents": false,
        "externalWorkerTarget": "",
        "externalCodexEffort": "",
        "externalCodexServiceTier": "",
        "externalPermission": "read-only"
    }"##,
    )
    .expect("valid default_powertools_settings json")
}

pub fn currency_meta_json() -> Value {
    json!({
        "USD": { "code": "USD", "symbol": "$", "decimals": 2, "fallback": 1, "min": 1, "max": 1, "label": "USD ($)" },
        "CNY": { "code": "CNY", "symbol": "¥", "decimals": 2, "fallback": 7.2, "min": 3, "max": 15, "label": "CNY (¥)" },
        "HKD": { "code": "HKD", "symbol": "HK$", "decimals": 2, "fallback": 7.8, "min": 4, "max": 16, "label": "HKD (HK$)" },
        "TWD": { "code": "TWD", "symbol": "NT$", "decimals": 2, "fallback": 32.5, "min": 15, "max": 65, "label": "TWD (NT$)" },
        "EUR": { "code": "EUR", "symbol": "€", "decimals": 2, "fallback": 0.92, "min": 0.4, "max": 2.5, "label": "EUR (€)" },
        "GBP": { "code": "GBP", "symbol": "£", "decimals": 2, "fallback": 0.79, "min": 0.35, "max": 2.0, "label": "GBP (£)" },
        "JPY": { "code": "JPY", "symbol": "¥", "decimals": 0, "fallback": 150, "min": 50, "max": 400, "label": "JPY (¥)" },
        "KRW": { "code": "KRW", "symbol": "₩", "decimals": 0, "fallback": 1380, "min": 600, "max": 3500, "label": "KRW (₩)" },
        "SGD": { "code": "SGD", "symbol": "S$", "decimals": 2, "fallback": 1.34, "min": 0.6, "max": 3.0, "label": "SGD (S$)" }
    })
}

pub fn default_fx_rates_json() -> Value {
    json!({
        "USD": 1.0,
        "CNY": 7.2,
        "HKD": 7.8,
        "TWD": 32.5,
        "EUR": 0.92,
        "GBP": 0.79,
        "JPY": 150.0,
        "KRW": 1380.0,
        "SGD": 1.34
    })
}

pub fn language_labels_json() -> Value {
    json!({
        "zh-CN": "简体中文",
        "zh-TW": "繁體中文",
        "en": "English"
    })
}

pub fn project_info_json() -> Value {
    json!({
        "name": "agy-route",
        "version": PLUGIN_VERSION,
        "repo": "weidu12123/agy-route",
        "githubUrl": "https://github.com/weidu12123/agy-route",
        "managedBy": "agy-route"
    })
}

pub fn powertools_data_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("powertools-data")
}

/// 统一收敛至 agy-route 精简实用边界（A 本职 + B 用量统计/轻量遥测），彻底关闭所有已裁剪的 C 类花哨魔改，避免旧配置文件重新激活无关 DOM 注入。
fn enforce_core_boundaries(map: &mut Map<String, Value>) {
    const DISABLED_BOOLS: &[&str] = &[
        "proxyEnabled",
        "autoCheckUpdates",
        "autoInstallUpdates",
        "syncEnabled",
        "customCssEnabled",
        "userBubbleTint",
        "titlebarQuickPanel",
        "composerWorkingBeam",
        "composerQuotaHalo",
        "sidebarRunningBeam",
        "sidebarRunningGroup",
        "sidebarRunningGroupKeepUnread",
        "sidebarRunningGroupKeepRead",
        "sidebarHideNativeSpinner",
        "taskbarBadge",
        "keepTurnOutline",
        "keepOverviewOpen",
        "pinOverview",
        "turnMeta",
        "subagentTelemetry",
        "stageUpdates",
        "efficientIO",
        "autoAllow",
        "sessionSearch",
        "bundledRules",
        "responseBranch",
        "messageEdit",
        "fileContextMenu",
        "sshCommandPaste",
        "pasteCollapse",
        "sidebarFolderDrop",
        "sidebarFolderDropPin",
        "overviewCodexQuota",
        "macAutoRelaunch",
        "betaThinkingTranslate",
        "betaActivityTranslate",
        "betaSidebarTitleTranslate",
        "betaComposerPredict",
        "externalSubagents",
    ];
    for key in DISABLED_BOOLS {
        map.insert((*key).into(), Value::Bool(false));
    }
    map.insert("proxyUrl".into(), Value::String(String::new()));
    map.insert("customFont".into(), Value::String(String::new()));
    map.insert("customFontWeight".into(), Value::from(0));
    map.insert("sidebarProjectLimit".into(), Value::from(0));
    map.insert("contextLimit".into(), Value::from(0));
    map.insert("pricingMode".into(), Value::String("standard".into()));
    map.insert("multiAccount".into(), Value::Bool(true));
    // 历史旧值 "auto"（取较低项）会导致输入框底栏时而显示 5h 时而显示周限，统一迁移为 "both"（5h / 周双显）
    if matches!(
        map.get("composerQuotaWindow").and_then(|v| v.as_str()),
        None | Some("") | Some("auto")
    ) {
        map.insert("composerQuotaWindow".into(), Value::String("both".into()));
    }
    if matches!(
        map.get("composerQuotaHaloWindow").and_then(|v| v.as_str()),
        None | Some("") | Some("auto")
    ) {
        map.insert("composerQuotaHaloWindow".into(), Value::String("5h".into()));
    }
}

/// 读取 `<data_dir>/powertools-data/settings.json`，并与默认配置及 `agy-route` 精简保护边界合并。
pub fn load_powertools_settings(
    data_dir: &Path,
    app_settings: &crate::core::models::AppSettings,
) -> Value {
    let pt_dir = powertools_data_dir(data_dir);
    let _ = fs::create_dir_all(&pt_dir);
    let path = pt_dir.join("settings.json");

    let mut merged = match default_powertools_settings() {
        Value::Object(m) => m,
        _ => Map::new(),
    };

    if let Ok(raw) = fs::read_to_string(&path) {
        if let Ok(Value::Object(existing)) = serde_json::from_str::<Value>(&raw) {
            for (k, v) in existing {
                merged.insert(k, v);
            }
        }
    }

    enforce_core_boundaries(&mut merged);
    merged.insert("enabled".into(), Value::Bool(app_settings.ide_enhance_enabled));
    merged.insert(
        "autoSwitchAccount".into(),
        Value::Bool(app_settings.auto_switch_enabled),
    );
    merged.insert(
        "autoSwitchQuotaGroup".into(),
        Value::String(app_settings.auto_switch_quota_group.clone()),
    );
    merged.insert(
        "autoSwitchTriggerPct".into(),
        Value::from(app_settings.auto_switch_trigger_pct.clamp(0, 50)),
    );
    merged.insert(
        "autoSwitchMode".into(),
        Value::String(app_settings.auto_switch_mode.clone()),
    );
    merged.insert(
        "autoSwitchIdleGraceSecs".into(),
        Value::from(app_settings.auto_switch_idle_grace_secs.clamp(0, 60)),
    );
    if !app_settings.ide_i18n_enabled {
        merged.insert("language".into(), Value::String("en".into()));
    } else if merged.get("language").and_then(|v| v.as_str()) == Some("en") {
        // 保留用户明确设置，若为空才补 zh-CN
    }

    Value::Object(merged)
}

pub fn save_powertools_settings_patch(
    data_dir: &Path,
    app_settings: &crate::core::models::AppSettings,
    patch: &Value,
) -> Value {
    let pt_dir = powertools_data_dir(data_dir);
    let _ = fs::create_dir_all(&pt_dir);
    let path = pt_dir.join("settings.json");

    let mut cur = match load_powertools_settings(data_dir, app_settings) {
        Value::Object(m) => m,
        _ => Map::new(),
    };

    if let Some(obj) = patch.as_object() {
        for (k, v) in obj {
            cur.insert(k.clone(), v.clone());
        }
    }
    enforce_core_boundaries(&mut cur);

    let out = Value::Object(cur);
    if let Ok(text) = serde_json::to_string_pretty(&out) {
        let _ = fs::write(&path, text);
    }
    out
}

pub const CUSTOM_CSS_MAX_BYTES: usize = 256 * 1024;

pub fn load_custom_css(data_dir: &Path) -> String {
    let path = powertools_data_dir(data_dir).join("custom.css");
    let Ok(meta) = fs::metadata(&path) else {
        return String::new();
    };
    if meta.len() as usize > CUSTOM_CSS_MAX_BYTES {
        return String::new();
    }
    fs::read_to_string(path).unwrap_or_default()
}

pub fn save_custom_css(data_dir: &Path, css: &str) -> std::io::Result<()> {
    if css.len() > CUSTOM_CSS_MAX_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("custom.css 超过 {} KB 大小上限", CUSTOM_CSS_MAX_BYTES / 1024),
        ));
    }
    let pt_dir = powertools_data_dir(data_dir);
    fs::create_dir_all(&pt_dir)?;
    fs::write(pt_dir.join("custom.css"), css)
}

/// 组装 100% 兼容原版 `nativeSource(...)` 的浏览器注入代码。
pub fn build_native_source(
    origin: &str,
    declared_names: &[String],
    settings_obj: &Value,
    custom_css: &str,
    custom_css_revision: u64,
) -> String {
    let b = bundle();
    let aliases = [
        "B",
        "HC",
        "IC",
        "JC",
        "KC",
        "GC",
        "Uy",
        "XP",
        "UP",
        "TP",
        "VP",
        "dq",
        "k0",
        "Sy",
        "kT",
        "lT",
        "mT",
        "nT",
        "um",
        "HU",
        "I",
        "tc",
        "Wb",
        "IJ",
        "LN",
        "VD",
        "Wz",
        "YF",
        "MUa",
        "Gy",
        "Shd",
        "createProjectMsg",
        "convActions",
    ]
    .join(",");

    let active_css = if settings_obj
        .get("enabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(true)
        && settings_obj
            .get("customCssEnabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    {
        custom_css
    } else {
        ""
    };

    let origin_js = serde_json::to_string(origin).unwrap_or_else(|_| "\"\"".into());
    let ver_js = serde_json::to_string(PLUGIN_VERSION).unwrap();
    let hash_js = serde_json::to_string(&b.bundle_hash).unwrap();
    let def_set_js = serde_json::to_string(&default_powertools_settings()).unwrap();
    let init_set_js = serde_json::to_string(settings_obj).unwrap();
    let fx_rates_js = serde_json::to_string(&default_fx_rates_json()).unwrap();
    let cur_meta_js = serde_json::to_string(&currency_meta_json()).unwrap();
    let langs_js = serde_json::to_string(&language_labels_json()).unwrap();
    let css_js = serde_json::to_string(active_css).unwrap();
    let proj_js = serde_json::to_string(&project_info_json()).unwrap();
    let names_js = serde_json::to_string(declared_names).unwrap_or_else(|_| "[]".into());
    let platform_js = if cfg!(windows) {
        "\"win32\""
    } else if cfg!(target_os = "macos") {
        "\"darwin\""
    } else {
        "\"linux\""
    };

    format!(
        r#"if(location.origin==={origin_js} && window===window.top && (globalThis.__agyPowertools?.version!=={ver_js}||globalThis.__agyPowertools?.bundleHash!=={hash_js}||globalThis.__agyPowertools?.status?.healthy===false) && !globalThis.__agyNativeBootPending){{
globalThis.__agyBundleHash={hash_js};
globalThis.__agyDefaultSettings={def_set_js};
globalThis.__agyPasteFileMaxBytes={PASTE_FILE_MAX_BYTES};
globalThis.__agyInitialSettings={init_set_js};
globalThis.__agyFxRate=7.2;
globalThis.__agyFxRates={fx_rates_js};
globalThis.__agyCurrencyMeta={cur_meta_js};
globalThis.__agyLanguages={langs_js};
globalThis.__agyLocalePack=null;
globalThis.__agyCustomI18n=null;
globalThis.__agyCustomCss={css_js};
globalThis.__agyCustomCssRevision={custom_css_revision};
globalThis.__agyProject={proj_js};
globalThis.__agyPlatform={platform_js};
(()=>{{{dashboard}
{cache}
{account_helpers}
{zh_tw}
globalThis.__agyToZhTw=toZhTw;
globalThis.__agyDashboard={{modelIdentity,timestampToMs,resolveWeeklyQuotaWindow,dateRange,summarizeRequests,subscriptionIdentity,cacheObservation,distributionModels,summarizeDevices,distributionDevices,projectIdentity,summarizeProjects,distributionProjects,annotateCacheAnomalies,isBufferedTailFlush,resolveRequestSpeed,robustPeakTps}};
globalThis.__agyAccounts={{resolveCurrentAccount,quotaGroupMeta,resolveModelQuotaGroup,accountBucketStatus,summarizeAccountQuota,formatRelativeTime,formatResetCountdown,formatCompactCountdown,accountInitials,selectAutoSwitchCandidate}};}})();
{bindings}
delete globalThis.__agyCompatibilityError;
globalThis.__agyNativeBootPending=true;
(function boot(){{if(!document.head||!document.body||!globalThis.ReactDOM?.createRoot||!globalThis.createFileRoute){{setTimeout(boot,100);return;}}const finish=resolved=>{{globalThis.__agyNativeBindings=resolved.bindings;globalThis.__agyNativeBindingNames=resolved.names;delete globalThis.__agyCompatibilityError;try{{delete globalThis.__agyScopeExports;}}catch{{}}(function({{{aliases}}}){{
{scripts}
}})(resolved.bindings);}};const tryResolve=()=>{{try{{globalThis.__agySwitchOverlay?.dispose?.();}}catch{{}}globalThis.__agyPowertools?.dispose();return globalThis.__agyResolveNativeBindings({names_js});}};const callBootHost=(method,extra={{}})=>new Promise((resolve,reject)=>{{if(typeof globalThis.__agyPowertoolsHost!=='function'){{reject(new Error('host unavailable'));return;}}const reqId=-Math.floor(Math.random()*1e9+1);const prevRecv=globalThis.__agyPowertoolsReceive;let done=false;const cleanup=()=>{{clearTimeout(timer);if(globalThis.__agyPowertoolsReceive===bootRecv)globalThis.__agyPowertoolsReceive=prevRecv;}};const bootRecv=(id,payload)=>{{if(id===reqId){{if(done)return;done=true;cleanup();if(payload?.error)reject(new Error(payload.error));else resolve(payload);return;}}if(typeof prevRecv==='function')return prevRecv(id,payload);}};const timer=setTimeout(()=>{{if(!done){{done=true;cleanup();reject(new Error(method+' timeout'));}}}},15000);globalThis.__agyPowertoolsReceive=bootRecv;try{{globalThis.__agyPowertoolsHost(JSON.stringify({{id:reqId,method,...extra}}));}}catch(err){{if(!done){{done=true;cleanup();reject(err);}}}}}});try{{finish(tryResolve());delete globalThis.__agyNativeBootPending;}}catch(firstError){{if(typeof globalThis.__agyPowertoolsHost!=='function'){{globalThis.__agyCompatibilityError=firstError.message;console.error(firstError);delete globalThis.__agyNativeBootPending;return;}}callBootHost('native.bridgeScope').then(async()=>{{const resolved=tryResolve();const hookVars=[resolved.names.resolve,resolved.names.segment,resolved.names.menu,resolved.names.sidebarItems].filter(Boolean);if(hookVars.length){{try{{await callBootHost('native.installScopeHooks',{{names:hookVars}});}}catch(hookErr){{console.warn('[agy-powertools] scope hook install skipped:',hookErr?.message||hookErr);}}}}finish(resolved);}}).catch(err=>{{try{{delete globalThis.__agyScopeExports;}}catch{{}}globalThis.__agyCompatibilityError=(err&&String(err.message||'').startsWith('Antigravity compatibility:'))?err.message:firstError.message;console.error(firstError,err);}}).finally(()=>{{delete globalThis.__agyNativeBootPending;}});}}}})();
}}"#,
        dashboard = b.dashboard,
        cache = b.cache,
        account_helpers = b.account_helpers,
        zh_tw = b.zh_tw,
        bindings = MOD_BINDINGS,
        scripts = b.scripts,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declared_native_names_extracts_top_level_bindings() {
        let src = "var HC=fn1,IC=fn2;const XP=a=>a;let Wz=3;if(a==b){const inner=1;}function kS(a){return a;}async function hid(a){return a;}function* genFn(){yield 1;}function(){}";
        let names = declared_native_names(src);
        assert!(names.contains(&"HC".to_string()));
        assert!(names.contains(&"IC".to_string()));
        assert!(names.contains(&"XP".to_string()));
        assert!(names.contains(&"Wz".to_string()));
        assert!(names.contains(&"inner".to_string()));
        assert!(names.contains(&"kS".to_string()));
        assert!(names.contains(&"hid".to_string()));
        assert!(names.contains(&"genFn".to_string()));
    }

    #[test]
    fn native_source_assembles_core_modules_without_cut_toys() {
        let hash = native_bundle_hash();
        assert_eq!(hash.len(), 16);
        let src = build_native_source(
            "https://127.0.0.1:12345",
            &["HC".into()],
            &default_powertools_settings(),
            "",
            0,
        );
        assert!(src.contains("__agyResolveNativeBindings"));
        assert!(src.contains("callBootHost('native.bridgeScope')"));
        assert!(src.contains("callBootHost('native.installScopeHooks'"));
        assert!(src.contains("__agyDashboard"));
        assert!(src.contains("__agyAccounts"));
        assert!(src.contains(PLUGIN_VERSION));
        // 已裁剪的 C 类模块源码不再编译进前端注入包
        assert!(!src.contains("function installAutoAllow"));
        assert!(!src.contains("function installSshCommandPaste"));
        assert!(!src.contains("function installSidebarFolderDrop"));
    }

    #[test]
    fn enforce_core_boundaries_disables_cut_c_tier_features() {
        let tmp = std::env::temp_dir().join(format!(
            "agy-route-pt-boundary-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        let pt_dir = powertools_data_dir(&tmp);
        fs::create_dir_all(&pt_dir).unwrap();
        fs::write(
            pt_dir.join("settings.json"),
            serde_json::to_string(&json!({
                "customCssEnabled": true,
                "userBubbleTint": true,
                "titlebarQuickPanel": true,
                "autoAllow": true,
                "composerWorkingBeam": true,
                "sidebarRunningGroup": true,
                "customFont": "JetBrains Mono",
                "sidebarProjectLimit": 12,
                "accountSwitcher": true,
                "progress": true
            }))
            .unwrap(),
        )
        .unwrap();

        let app_settings = crate::core::models::AppSettings::default();
        let loaded = load_powertools_settings(&tmp, &app_settings);
        assert_eq!(loaded["customCssEnabled"], Value::Bool(false));
        assert_eq!(loaded["userBubbleTint"], Value::Bool(false));
        assert_eq!(loaded["titlebarQuickPanel"], Value::Bool(false));
        assert_eq!(loaded["autoAllow"], Value::Bool(false));
        assert_eq!(loaded["composerWorkingBeam"], Value::Bool(false));
        assert_eq!(loaded["sidebarRunningGroup"], Value::Bool(false));
        assert_eq!(loaded["customFont"], Value::String(String::new()));
        assert_eq!(loaded["sidebarProjectLimit"], Value::from(0));
        assert_eq!(loaded["accountSwitcher"], Value::Bool(true));
        assert_eq!(loaded["progress"], Value::Bool(true));

        let patched = save_powertools_settings_patch(
            &tmp,
            &app_settings,
            &json!({
                "customCssEnabled": true,
                "autoAllow": true,
                "accountSwitcher": false
            }),
        );
        assert_eq!(patched["customCssEnabled"], Value::Bool(false));
        assert_eq!(patched["autoAllow"], Value::Bool(false));
        assert_eq!(patched["accountSwitcher"], Value::Bool(false));

        let _ = fs::remove_dir_all(&tmp);
    }
}
