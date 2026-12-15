//! 多源 Antigravity 客户端自动探测、应用版本读取（Windows PE / macOS `Info.plist`）与原生文件选择对话框。
//! 纯 Rust 实现，零额外运行时依赖。

use std::collections::HashSet;
#[cfg(any(windows, target_os = "macos"))]
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sysinfo::{ProcessesToUpdate, System};

use crate::core::models::{AppSettings, SwitchTarget};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallCandidate {
    pub path: PathBuf,
    pub source: String,
    pub version: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectedInstall {
    pub path: Option<PathBuf>,
    pub source: Option<String>,
    pub version: Option<String>,
    pub candidates: Vec<InstallCandidate>,
}

fn expected_exe_names(target: SwitchTarget) -> &'static [&'static str] {
    #[cfg(target_os = "macos")]
    {
        match target {
            SwitchTarget::Ide => &["antigravity ide", "electron"],
            SwitchTarget::Classic | SwitchTarget::Agy => &["antigravity"],
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        match target {
            SwitchTarget::Ide => &["antigravity ide.exe"],
            SwitchTarget::Classic | SwitchTarget::Agy => &["antigravity.exe"],
        }
    }
}

/// 从 XML `Info.plist` 文本中读取指定 `<key>...</key>` 紧随的 `<string>...</string>` 值。
pub fn read_plist_string_key(xml: &str, key: &str) -> Option<String> {
    let needle = format!("<key>{key}</key>");
    let pos = xml.find(&needle)?;
    let rest = &xml[pos + needle.len()..];
    let s_start = rest.find("<string>")?;
    let val_rest = &rest[s_start + "<string>".len()..];
    let s_end = val_rest.find("</string>")?;
    let val = val_rest[..s_end].trim();
    if val.is_empty() {
        None
    } else {
        Some(val.to_string())
    }
}

/// 若传入 macOS `.app` 应用包目录，自动解析其 `Contents/Info.plist` 中的 `CFBundleExecutable`
/// 并定位到 `Contents/MacOS/<Executable>` 真实二进制；若本身已是可执行文件则原样返回。
pub fn resolve_bundle_or_executable(path: &Path) -> Option<PathBuf> {
    if path.is_file() {
        return Some(path.to_path_buf());
    }
    if path.is_dir()
        && path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("app"))
    {
        let contents = path.join("Contents");
        let macos_dir = contents.join("MacOS");
        let plist_path = contents.join("Info.plist");
        if let Ok(xml) = std::fs::read_to_string(&plist_path) {
            if let Some(exec_name) = read_plist_string_key(&xml, "CFBundleExecutable") {
                let cand = macos_dir.join(exec_name);
                if cand.is_file() {
                    return Some(cand);
                }
            }
        }
        for fallback in ["Antigravity", "Antigravity IDE", "Electron", "camoufox"] {
            let cand = macos_dir.join(fallback);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

/// 提取路径所属的最外层 `.app` 包名称（小写，如 `"antigravity.app"` 或 `"antigravity ide.app"`）。
pub fn outer_macos_app_bundle_name(path: &Path) -> Option<String> {
    for comp in path.components() {
        let s = comp.as_os_str().to_string_lossy();
        if s.to_ascii_lowercase().ends_with(".app") {
            return Some(s.to_ascii_lowercase());
        }
    }
    None
}

fn matches_target_exe(path: &Path, target: SwitchTarget) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    let full_lower = path.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
    if lower.contains("agy-route")
        || full_lower.contains("agy-route")
        || lower.contains("agy-switch")
        || full_lower.contains("agy-switch")
        || lower.contains("ag-switch")
        || full_lower.contains("ag-switch")
        || lower.contains("antigravity-tools")
        || full_lower.contains("antigravity-tools")
        || lower.contains("antigravity-manager")
        || full_lower.contains("antigravity-manager")
        || full_lower.contains("antigravity 启动器")
        || lower.contains("unins")
        || lower.contains("setup")
        || lower.contains("update")
    {
        return false;
    }

    #[cfg(target_os = "macos")]
    {
        // 排除 Electron Helper 子包与内嵌 Resources/bin/language_server，仅认 .app/Contents/MacOS/ 主程序
        if full_lower.contains("/contents/frameworks/")
            || full_lower.contains("/contents/resources/")
            || lower.starts_with("language_server")
        {
            return false;
        }
        if let Some(bundle) = outer_macos_app_bundle_name(path) {
            if !bundle.contains("antigravity") || !full_lower.contains("/contents/macos/") {
                return false;
            }
            let is_ide_bundle = bundle.contains("antigravity ide")
                || bundle.contains("antigravity-ide")
                || bundle.contains("antigravity_ide");
            return match target {
                SwitchTarget::Ide => is_ide_bundle,
                SwitchTarget::Classic | SwitchTarget::Agy => !is_ide_bundle,
            };
        }
        // 非 .app 包裸二进制匹配（不允许裸 "electron" 误匹配无关项目）
        match target {
            SwitchTarget::Ide => lower == "antigravity ide" || lower == "antigravity-ide",
            SwitchTarget::Classic | SwitchTarget::Agy => lower == "antigravity",
        }
    }

    #[cfg(not(target_os = "macos"))]
    {
        expected_exe_names(target)
            .iter()
            .any(|expected| lower == *expected)
    }
}

fn normalize_dedup_key(path: &Path) -> String {
    path.to_string_lossy()
        .trim()
        .replace('/', "\\")
        .to_ascii_lowercase()
}

/// 从注册表命令行/DisplayIcon（如 `"D:\Apps\Antigravity\Antigravity.exe" "%1"` 或 `C:\...\Antigravity.exe,0`）中提取 `.exe` 路径。
pub fn extract_exe_from_command_line(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    // 1. 优先解析双引号包裹段
    if let Some(rest) = trimmed.strip_prefix('"') {
        if let Some(end) = rest.find('"') {
            let candidate = rest[..end].trim();
            if candidate.to_ascii_lowercase().ends_with(".exe") {
                return Some(PathBuf::from(candidate));
            }
        }
    }

    // 2. 处理 DisplayIcon 尾巴（`,0` 等）
    let before_comma = trimmed.split(',').next().unwrap_or(trimmed).trim().trim_matches('"');
    if before_comma.to_ascii_lowercase().ends_with(".exe") {
        return Some(PathBuf::from(before_comma));
    }

    // 3. 在整串里定位 `.exe`（支持无引号带空格路径）
    let lower = trimmed.to_ascii_lowercase();
    if let Some(idx) = lower.find(".exe") {
        let prefix = trimmed[..idx + 4].trim().trim_matches('"');
        if !prefix.is_empty() {
            return Some(PathBuf::from(prefix));
        }
    }

    None
}

/// 纯 Rust 从 Windows `.lnk` 二进制字节中提取符合目标文件名的本地绝对路径（ASCII 与 UTF-16LE 双扫描，零 PowerShell 进程启动）。
pub fn extract_exe_paths_from_lnk_bytes(bytes: &[u8], expected_file_lower: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut seen = HashSet::new();

    // 1. ASCII / ANSI 段扫描
    let mut i = 0usize;
    while i + 4 < bytes.len() {
        if bytes[i].is_ascii_alphabetic() && bytes[i + 1] == b':' && bytes[i + 2] == b'\\' {
            let mut end = i + 3;
            while end < bytes.len()
                && bytes[end] >= 0x20
                && bytes[end] < 0x7f
                && !matches!(bytes[end], b'"' | b'<' | b'>' | b'|' | b'*' | b'?')
            {
                end += 1;
            }
            if let Ok(s) = std::str::from_utf8(&bytes[i..end]) {
                let lower = s.to_ascii_lowercase();
                if let Some(pos) = lower.find(expected_file_lower) {
                    let cand = PathBuf::from(&s[..pos + expected_file_lower.len()]);
                    let key = normalize_dedup_key(&cand);
                    if seen.insert(key) {
                        found.push(cand);
                    }
                }
            }
            i = end;
        } else {
            i += 1;
        }
    }

    // 2. UTF-16LE 段扫描（兼容中文/非 ASCII 目录，如 D:\软件\Antigravity\Antigravity.exe）
    let mut j = 0usize;
    while j + 6 < bytes.len() {
        let c0 = u16::from_le_bytes([bytes[j], bytes[j + 1]]);
        let c1 = u16::from_le_bytes([bytes[j + 2], bytes[j + 3]]);
        let c2 = u16::from_le_bytes([bytes[j + 4], bytes[j + 5]]);
        let is_drive = ((b'A' as u16..=b'Z' as u16).contains(&c0)
            || (b'a' as u16..=b'z' as u16).contains(&c0))
            && c1 == b':' as u16
            && c2 == b'\\' as u16;
        if is_drive {
            let mut units = vec![c0, c1, c2];
            let mut k = j + 6;
            while k + 1 < bytes.len() && units.len() < 320 {
                let ch = u16::from_le_bytes([bytes[k], bytes[k + 1]]);
                if ch == 0
                    || ch < 0x20
                    || matches!(
                        ch,
                        0x22 | 0x3c | 0x3e | 0x7c | 0x2a | 0x3f // " < > | * ?
                    )
                {
                    break;
                }
                units.push(ch);
                k += 2;
            }
            let s = String::from_utf16_lossy(&units);
            let lower = s.to_ascii_lowercase();
            if let Some(pos) = lower.find(expected_file_lower) {
                let cand = PathBuf::from(&s[..pos + expected_file_lower.len()]);
                let key = normalize_dedup_key(&cand);
                if seen.insert(key) {
                    found.push(cand);
                }
            }
            j = k;
        } else {
            j += 1;
        }
    }

    found
}

/// 读取客户端版本号：
/// - Windows：读取 PE `VS_FIXEDFILEINFO` 文件版本号；
/// - macOS：向上定位所属 `.app/Contents/Info.plist` 读取 `CFBundleShortVersionString` / `CFBundleVersion`。
pub fn read_pe_file_version(path: &Path) -> Option<((u16, u16, u16, u16), String)> {
    #[cfg(windows)]
    {
        win_version::read_file_version(path)
    }
    #[cfg(target_os = "macos")]
    {
        read_macos_bundle_version(path)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = path;
        None
    }
}

#[cfg(target_os = "macos")]
fn read_macos_bundle_version(path: &Path) -> Option<((u16, u16, u16, u16), String)> {
    let mut cur = Some(path);
    while let Some(p) = cur {
        if p.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("app"))
        {
            let plist = p.join("Contents").join("Info.plist");
            let xml = fs::read_to_string(plist).ok()?;
            let ver_str = read_plist_string_key(&xml, "CFBundleShortVersionString")
                .or_else(|| read_plist_string_key(&xml, "CFBundleVersion"))?;
            let mut nums = ver_str
                .split(|c: char| !c.is_ascii_digit())
                .filter(|s| !s.is_empty())
                .map(|s| s.parse::<u16>().unwrap_or(0));
            let tuple = (
                nums.next().unwrap_or(0),
                nums.next().unwrap_or(0),
                nums.next().unwrap_or(0),
                nums.next().unwrap_or(0),
            );
            return Some((tuple, ver_str));
        }
        cur = p.parent();
    }
    None
}

/// 6 级多源自动探测 Antigravity 客户端（手动配置 → 运行中进程 → 注册表 → 开始菜单/桌面快捷方式 → 环境变量 → 标准目录），
/// 并按 PE 版本号智能优选高版本，规避旧版残留。
pub fn detect_antigravity(target: SwitchTarget, settings: &AppSettings) -> DetectedInstall {
    // (priority_tier, source_label, path)
    // priority_tier 越小越优先：0=手动配置, 1=运行中进程, 2+=自动发现候选（同大类内按 PE 版本降序优选）
    let mut raw: Vec<(u8, String, PathBuf)> = Vec::new();

    // 1. 用户手动配置路径（兼容直接填写 macOS `.app` 包目录或二进制文件）
    let custom = match target {
        SwitchTarget::Ide => settings.antigravity_ide_executable.trim(),
        _ => settings.antigravity_classic_executable.trim(),
    };
    if !custom.is_empty() {
        if let Some(p) = resolve_bundle_or_executable(Path::new(custom)) {
            raw.push((0, "手动配置".into(), p));
        }
    }

    // 2. 运行中进程反推（直接拿当前正在跑的真实 Antigravity.exe）
    {
        let mut sys = System::new();
        sys.refresh_processes(ProcessesToUpdate::All);
        for proc_ in sys.processes().values() {
            if let Some(exe) = proc_.exe() {
                if exe.is_file() && matches_target_exe(exe, target) {
                    raw.push((1, "运行中进程".into(), exe.to_path_buf()));
                }
            }
        }
    }

    // 3. Windows 注册表（协议关联 / App Paths / Uninstall 卸载项）
    #[cfg(windows)]
    {
        for (src, path) in win_registry::discover_from_registry(target) {
            if path.is_file() && matches_target_exe(&path, target) {
                raw.push((2, src, path));
            }
        }
    }

    // 4. 开始菜单与桌面官方快捷方式（跳过 agy-route 自身创建的免 TUN 快捷方式）
    #[cfg(windows)]
    {
        for path in discover_from_shortcuts(target) {
            if path.is_file() && matches_target_exe(&path, target) {
                raw.push((3, "系统快捷方式".into(), path));
            }
        }
    }

    // 5. 环境变量推导（ANTIGRAVITY_AGENTAPI_EXE / PATH）
    if let Ok(agent_exe) = std::env::var("ANTIGRAVITY_AGENTAPI_EXE") {
        let mut cur = PathBuf::from(agent_exe.trim());
        for _ in 0..5 {
            if let Some(parent) = cur.parent() {
                for expected in expected_exe_names(target) {
                    let cand = parent.join(if *expected == "antigravity ide.exe" {
                        "Antigravity IDE.exe"
                    } else {
                        "Antigravity.exe"
                    });
                    if cand.is_file() {
                        raw.push((4, "环境变量推导".into(), cand));
                    }
                }
                cur = parent.to_path_buf();
            } else {
                break;
            }
        }
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            for expected in expected_exe_names(target) {
                let cand = dir.join(if *expected == "antigravity ide.exe" {
                    "Antigravity IDE.exe"
                } else {
                    "Antigravity.exe"
                });
                if cand.is_file() && matches_target_exe(&cand, target) {
                    raw.push((4, "PATH 环境变量".into(), cand));
                }
            }
        }
    }

    // 6. 标准安装目录
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let base = PathBuf::from(local).join("Programs");
        match target {
            SwitchTarget::Ide => {
                for p in [
                    base.join("Antigravity IDE").join("Antigravity IDE.exe"),
                    base.join("antigravity-ide").join("Antigravity IDE.exe"),
                ] {
                    if p.is_file() {
                        raw.push((5, "标准安装目录".into(), p));
                    }
                }
            }
            _ => {
                for p in [
                    base.join("antigravity").join("Antigravity.exe"),
                    base.join("Antigravity").join("Antigravity.exe"),
                ] {
                    if p.is_file() {
                        raw.push((5, "标准安装目录".into(), p));
                    }
                }
            }
        }
    }
    for env_key in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Ok(pf) = std::env::var(env_key) {
            let base = PathBuf::from(pf);
            match target {
                SwitchTarget::Ide => {
                    let p = base.join("Antigravity IDE").join("Antigravity IDE.exe");
                    if p.is_file() {
                        raw.push((5, "标准安装目录".into(), p));
                    }
                }
                _ => {
                    for p in [
                        base.join("Antigravity").join("Antigravity.exe"),
                        base.join("antigravity").join("Antigravity.exe"),
                    ] {
                        if p.is_file() {
                            raw.push((5, "标准安装目录".into(), p));
                        }
                    }
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        let mut app_roots = vec![PathBuf::from("/Applications")];
        if let Some(home) = dirs::home_dir() {
            app_roots.push(home.join("Applications"));
        }
        let bundle_names: &[&str] = match target {
            SwitchTarget::Ide => &["Antigravity IDE.app", "antigravity-ide.app"],
            SwitchTarget::Classic | SwitchTarget::Agy => &["Antigravity.app"],
        };
        for root in app_roots {
            for bname in bundle_names {
                let bundle = root.join(bname);
                if let Some(exe) = resolve_bundle_or_executable(&bundle) {
                    if matches_target_exe(&exe, target) {
                        raw.push((5, "标准安装目录 (/Applications)".into(), exe));
                    }
                }
            }
        }
    }

    // 去重并读取客户端版本
    let mut seen = HashSet::new();
    let mut ranked: Vec<(u8, (u16, u16, u16, u16), InstallCandidate)> = Vec::new();
    for (tier, source, path) in raw {
        let key = normalize_dedup_key(&path);
        if !seen.insert(key) {
            continue;
        }
        let ver_info = read_pe_file_version(&path);
        let ver_tuple = ver_info.as_ref().map(|(t, _)| *t).unwrap_or((0, 0, 0, 0));
        let ver_str = ver_info.map(|(_, s)| s);
        ranked.push((
            tier,
            ver_tuple,
            InstallCandidate {
                path,
                source,
                version: ver_str,
            },
        ));
    }

    // 排序策略：
    // - 手动配置 (0) > 运行中进程 (1) > 自动发现 (2+)
    // - 自动发现组内优先 PE 版本号更高的安装，版本号相同时按来源优先级 (注册表 > 快捷方式 > 环境变量 > 标准目录)
    ranked.sort_by(|a, b| {
        let group_a = a.0.min(2);
        let group_b = b.0.min(2);
        group_a
            .cmp(&group_b)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.0.cmp(&b.0))
    });

    let candidates: Vec<InstallCandidate> = ranked.into_iter().map(|(_, _, c)| c).collect();
    if let Some(best) = candidates.first() {
        DetectedInstall {
            path: Some(best.path.clone()),
            source: Some(best.source.clone()),
            version: best.version.clone(),
            candidates,
        }
    } else {
        DetectedInstall::default()
    }
}

#[cfg(windows)]
fn discover_from_shortcuts(target: SwitchTarget) -> Vec<PathBuf> {
    let mut lnk_dirs = Vec::new();
    if let Ok(appdata) = std::env::var("APPDATA") {
        lnk_dirs.push(
            PathBuf::from(appdata)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs"),
        );
    }
    if let Ok(progdata) = std::env::var("ProgramData") {
        lnk_dirs.push(
            PathBuf::from(progdata)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs"),
        );
    }
    if let Some(desktop) = dirs::desktop_dir() {
        lnk_dirs.push(desktop);
    }

    let mut lnk_files = Vec::new();
    for dir in lnk_dirs {
        collect_antigravity_lnks(&dir, 0, &mut lnk_files);
    }

    let mut found = Vec::new();
    for lnk in lnk_files {
        if let Ok(bytes) = fs::read(&lnk) {
            for expected in expected_exe_names(target) {
                for cand in extract_exe_paths_from_lnk_bytes(&bytes, expected) {
                    found.push(cand);
                }
            }
        }
    }
    found
}

#[cfg(windows)]
fn collect_antigravity_lnks(dir: &Path, depth: u8, out: &mut Vec<PathBuf>) {
    if depth > 2 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_antigravity_lnks(&path, depth + 1, out);
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("lnk"))
            .unwrap_or(false)
        {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_ascii_lowercase();
            if name.contains("antigravity")
                && !name.contains("switch")
                && !name.contains("route")
                && !name.contains("免tun")
                && !name.contains("启动器")
                && !name.contains("powertools")
            {
                out.push(path);
            }
        }
    }
}

/// 弹出系统原生文件选择框选取客户端路径（Windows 原生 `GetOpenFileNameW` / macOS 原生 Finder `choose file`）。
pub fn pick_executable_dialog(title: &str, filter_label: &str, pattern: &str) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        win_dialog::open_file_dialog(title, filter_label, pattern)
    }
    #[cfg(target_os = "macos")]
    {
        let _ = (filter_label, pattern);
        let script = r#"
            set promptText to system attribute "AGY_DIALOG_PROMPT"
            try
                set pickedFile to choose file with prompt promptText
                return POSIX path of pickedFile
            on error
                return ""
            end try
        "#;
        let out = std::process::Command::new("/usr/bin/osascript")
            .arg("-e")
            .arg(script)
            .env("AGY_DIALOG_PROMPT", title)
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let selected = String::from_utf8_lossy(&out.stdout)
            .trim()
            .trim_end_matches('/')
            .to_string();
        if selected.is_empty() {
            return None;
        }
        let p = PathBuf::from(&selected);
        resolve_bundle_or_executable(&p).or(Some(p))
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (title, filter_label, pattern);
        None
    }
}

/// 弹出系统原生「另存为」文件保存对话框，返回用户确认的目标路径（取消则返回 `None`）。
pub fn save_file_dialog(
    title: &str,
    default_name: &str,
    filter_label: &str,
    pattern: &str,
    default_ext: &str,
) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        win_dialog::save_file_dialog(title, default_name, filter_label, pattern, default_ext)
    }
    #[cfg(target_os = "macos")]
    {
        let _ = (filter_label, pattern, default_ext);
        let script = r#"
            set promptText to system attribute "AGY_DIALOG_PROMPT"
            set defaultName to system attribute "AGY_DIALOG_DEFAULT_NAME"
            try
                set targetFile to choose file name with prompt promptText default name defaultName
                return POSIX path of targetFile
            on error
                return ""
            end try
        "#;
        let out = std::process::Command::new("/usr/bin/osascript")
            .arg("-e")
            .arg(script)
            .env("AGY_DIALOG_PROMPT", title)
            .env("AGY_DIALOG_DEFAULT_NAME", default_name)
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let selected = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if selected.is_empty() {
            None
        } else {
            Some(PathBuf::from(selected))
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (title, default_name, filter_label, pattern, default_ext);
        None
    }
}

/// 弹出系统原生文件夹选择对话框，返回选中的目录绝对路径（取消则返回 `None`）。
pub fn pick_folder_dialog(title: &str) -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let script = r#"
            set promptText to system attribute "AGY_DIALOG_PROMPT"
            try
                set pickedFolder to choose folder with prompt promptText
                return POSIX path of pickedFolder
            on error
                return ""
            end try
        "#;
        let out = std::process::Command::new("/usr/bin/osascript")
            .arg("-e")
            .arg(script)
            .env("AGY_DIALOG_PROMPT", title)
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let selected = String::from_utf8_lossy(&out.stdout)
            .trim()
            .trim_end_matches('/')
            .to_string();
        if selected.is_empty() {
            None
        } else {
            Some(PathBuf::from(selected))
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let ps = r#"
            Add-Type -AssemblyName System.Windows.Forms
            $dlg = New-Object System.Windows.Forms.FolderBrowserDialog
            $dlg.Description = $env:AGY_DIALOG_PROMPT
            $dlg.ShowNewFolderButton = $true
            if ($dlg.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) {
                [Console]::OutputEncoding = [System.Text.Encoding]::UTF8
                Write-Output $dlg.SelectedPath
            }
        "#;
        let out = std::process::Command::new("powershell.exe")
            .creation_flags(CREATE_NO_WINDOW)
            .args(["-NoProfile", "-Sta", "-Command", ps])
            .env("AGY_DIALOG_PROMPT", title)
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let selected = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if selected.is_empty() {
            None
        } else {
            Some(PathBuf::from(selected))
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = title;
        None
    }
}

#[cfg(windows)]
mod win_registry {
    use super::*;

    type Hkey = isize;
    const HKEY_CURRENT_USER: Hkey = -2147483647_isize; // 0x80000001
    const HKEY_LOCAL_MACHINE: Hkey = -2147483646_isize; // 0x80000002
    const KEY_READ: u32 = 0x0002_0019;
    const ERROR_SUCCESS: i32 = 0;

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegOpenKeyExW(
            hkey: Hkey,
            sub_key: *const u16,
            options: u32,
            sam_desired: u32,
            phk_result: *mut Hkey,
        ) -> i32;
        fn RegQueryValueExW(
            hkey: Hkey,
            value_name: *const u16,
            reserved: *mut u32,
            reg_type: *mut u32,
            data: *mut u8,
            cb_data: *mut u32,
        ) -> i32;
        fn RegEnumKeyExW(
            hkey: Hkey,
            dw_index: u32,
            lp_name: *mut u16,
            lpcch_name: *mut u32,
            lp_reserved: *mut u32,
            lp_class: *mut u16,
            lpcch_class: *mut u32,
            lpft_last_write_time: *mut std::ffi::c_void,
        ) -> i32;
        fn RegCloseKey(hkey: Hkey) -> i32;
    }

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn read_reg_string(root: Hkey, subkey: &str, value_name: Option<&str>) -> Option<String> {
        let sub_w = to_wide(subkey);
        let mut hkey: Hkey = 0;
        let rc = unsafe { RegOpenKeyExW(root, sub_w.as_ptr(), 0, KEY_READ, &mut hkey) };
        if rc != ERROR_SUCCESS {
            return None;
        }
        let val = read_reg_string_from_handle(hkey, value_name);
        unsafe { RegCloseKey(hkey) };
        val
    }

    fn read_reg_string_from_handle(hkey: Hkey, value_name: Option<&str>) -> Option<String> {
        let name_w = value_name.map(to_wide);
        let name_ptr = name_w
            .as_ref()
            .map(|v| v.as_ptr())
            .unwrap_or(std::ptr::null());
        let mut reg_type: u32 = 0;
        let mut cb_data: u32 = 0;
        let rc1 = unsafe {
            RegQueryValueExW(
                hkey,
                name_ptr,
                std::ptr::null_mut(),
                &mut reg_type,
                std::ptr::null_mut(),
                &mut cb_data,
            )
        };
        if rc1 != ERROR_SUCCESS || cb_data == 0 {
            return None;
        }
        let mut buf = vec![0u8; cb_data as usize];
        let rc2 = unsafe {
            RegQueryValueExW(
                hkey,
                name_ptr,
                std::ptr::null_mut(),
                &mut reg_type,
                buf.as_mut_ptr(),
                &mut cb_data,
            )
        };
        if rc2 != ERROR_SUCCESS {
            return None;
        }
        let u16s: Vec<u16> = buf[..cb_data as usize]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .take_while(|&w| w != 0)
            .collect();
        let s = String::from_utf16_lossy(&u16s).trim().to_string();
        if s.is_empty() { None } else { Some(s) }
    }

    pub fn discover_from_registry(target: SwitchTarget) -> Vec<(String, PathBuf)> {
        let mut results = Vec::new();
        let roots = [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE];

        // 3a. 协议关联 (antigravity://)
        for root in roots {
            for sub in [
                r"Software\Classes\antigravity\shell\open\command",
                r"Software\Classes\Antigravity\shell\open\command",
            ] {
                if let Some(cmd) = read_reg_string(root, sub, None) {
                    if let Some(exe) = extract_exe_from_command_line(&cmd) {
                        results.push(("注册表协议关联".into(), exe));
                    }
                }
            }
        }

        // 3b. App Paths
        let app_path_subs: &[&str] = match target {
            SwitchTarget::Ide => &[
                r"Software\Microsoft\Windows\CurrentVersion\App Paths\Antigravity IDE.exe",
            ],
            _ => &[
                r"Software\Microsoft\Windows\CurrentVersion\App Paths\Antigravity.exe",
            ],
        };
        for root in roots {
            for sub in app_path_subs {
                if let Some(raw) = read_reg_string(root, sub, None) {
                    if let Some(exe) = extract_exe_from_command_line(&raw) {
                        results.push(("注册表 App Paths".into(), exe));
                    }
                }
            }
        }

        // 3c. Uninstall 卸载项枚举
        let uninstall_locations = [
            (
                HKEY_CURRENT_USER,
                r"Software\Microsoft\Windows\CurrentVersion\Uninstall",
            ),
            (
                HKEY_LOCAL_MACHINE,
                r"Software\Microsoft\Windows\CurrentVersion\Uninstall",
            ),
            (
                HKEY_LOCAL_MACHINE,
                r"Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall",
            ),
        ];

        for (root, base_sub) in uninstall_locations {
            let base_w = to_wide(base_sub);
            let mut hbase: Hkey = 0;
            if unsafe { RegOpenKeyExW(root, base_w.as_ptr(), 0, KEY_READ, &mut hbase) }
                != ERROR_SUCCESS
            {
                continue;
            }
            let mut idx: u32 = 0;
            loop {
                let mut name_buf = vec![0u16; 256];
                let mut name_len: u32 = name_buf.len() as u32;
                let rc = unsafe {
                    RegEnumKeyExW(
                        hbase,
                        idx,
                        name_buf.as_mut_ptr(),
                        &mut name_len,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                    )
                };
                if rc != ERROR_SUCCESS {
                    break;
                }
                idx += 1;
                let sub_name = String::from_utf16_lossy(&name_buf[..name_len as usize]);
                let child_sub = format!(r"{base_sub}\{sub_name}");
                let child_w = to_wide(&child_sub);
                let mut hchild: Hkey = 0;
                if unsafe { RegOpenKeyExW(root, child_w.as_ptr(), 0, KEY_READ, &mut hchild) }
                    != ERROR_SUCCESS
                {
                    continue;
                }

                let display_name = read_reg_string_from_handle(hchild, Some("DisplayName"))
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                let key_lower = sub_name.to_ascii_lowercase();
                let looks_like_ag = (display_name.contains("antigravity")
                    || key_lower.contains("antigravity"))
                    && !display_name.contains("switch")
                    && !display_name.contains("tools")
                    && !display_name.contains("manager");

                if looks_like_ag {
                    if let Some(icon) = read_reg_string_from_handle(hchild, Some("DisplayIcon")) {
                        if let Some(exe) = extract_exe_from_command_line(&icon) {
                            results.push(("Windows 卸载注册表".into(), exe));
                        }
                    }
                    if let Some(loc) = read_reg_string_from_handle(hchild, Some("InstallLocation"))
                    {
                        let dir = PathBuf::from(loc.trim().trim_matches('"'));
                        let exe_name = match target {
                            SwitchTarget::Ide => "Antigravity IDE.exe",
                            _ => "Antigravity.exe",
                        };
                        results.push(("Windows 卸载注册表".into(), dir.join(exe_name)));
                    }
                }
                unsafe { RegCloseKey(hchild) };
            }
            unsafe { RegCloseKey(hbase) };
        }

        results
    }
}

#[cfg(windows)]
mod win_version {
    use super::*;
    use std::ffi::c_void;

    #[repr(C)]
    struct VsFixedFileInfo {
        dw_signature: u32,
        dw_struc_version: u32,
        dw_file_version_ms: u32,
        dw_file_version_ls: u32,
        dw_product_version_ms: u32,
        dw_product_version_ls: u32,
        dw_file_flags_mask: u32,
        dw_file_flags: u32,
        dw_file_os: u32,
        dw_file_type: u32,
        dw_file_subtype: u32,
        dw_file_date_ms: u32,
        dw_file_date_ls: u32,
    }

    #[link(name = "version")]
    unsafe extern "system" {
        fn GetFileVersionInfoSizeW(lptstr_filename: *const u16, lpdw_handle: *mut u32) -> u32;
        fn GetFileVersionInfoW(
            lptstr_filename: *const u16,
            dw_handle: u32,
            dw_len: u32,
            lp_data: *mut c_void,
        ) -> i32;
        fn VerQueryValueW(
            p_block: *const c_void,
            lp_sub_block: *const u16,
            lplp_buffer: *mut *mut c_void,
            pu_len: *mut u32,
        ) -> i32;
    }

    pub fn read_file_version(path: &Path) -> Option<((u16, u16, u16, u16), String)> {
        let wide: Vec<u16> = path
            .as_os_str()
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut handle: u32 = 0;
        let size = unsafe { GetFileVersionInfoSizeW(wide.as_ptr(), &mut handle) };
        if size == 0 {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        let ok = unsafe {
            GetFileVersionInfoW(wide.as_ptr(), handle, size, buf.as_mut_ptr() as *mut c_void)
        };
        if ok == 0 {
            return None;
        }
        let sub_block: [u16; 2] = [b'\\' as u16, 0];
        let mut ptr: *mut c_void = std::ptr::null_mut();
        let mut len: u32 = 0;
        let q_ok = unsafe {
            VerQueryValueW(
                buf.as_ptr() as *const c_void,
                sub_block.as_ptr(),
                &mut ptr,
                &mut len,
            )
        };
        if q_ok == 0 || ptr.is_null() || (len as usize) < std::mem::size_of::<VsFixedFileInfo>() {
            return None;
        }
        let info = unsafe { &*(ptr as *const VsFixedFileInfo) };
        if info.dw_signature != 0xFEEF_04BD {
            return None;
        }
        let maj = (info.dw_file_version_ms >> 16) as u16;
        let min = (info.dw_file_version_ms & 0xFFFF) as u16;
        let bld = (info.dw_file_version_ls >> 16) as u16;
        let rev = (info.dw_file_version_ls & 0xFFFF) as u16;
        Some(((maj, min, bld, rev), format!("{maj}.{min}.{bld}.{rev}")))
    }
}

#[cfg(windows)]
mod win_dialog {
    use super::*;
    use std::ffi::c_void;

    const OFN_FILEMUSTEXIST: u32 = 0x0000_1000;
    const OFN_PATHMUSTEXIST: u32 = 0x0000_0800;
    const OFN_NOCHANGEDIR: u32 = 0x0000_0008;
    const OFN_OVERWRITEPROMPT: u32 = 0x0000_0002;

    #[repr(C)]
    struct OpenFileNameW {
        l_struct_size: u32,
        hwnd_owner: isize,
        h_instance: isize,
        lpstr_filter: *const u16,
        lpstr_custom_filter: *mut u16,
        n_max_cust_filter: u32,
        n_filter_index: u32,
        lpstr_file: *mut u16,
        n_max_file: u32,
        lpstr_file_title: *mut u16,
        n_max_file_title: u32,
        lpstr_initial_dir: *const u16,
        lpstr_title: *const u16,
        flags: u32,
        n_file_offset: u16,
        n_file_extension: u16,
        lpstr_def_ext: *const u16,
        l_cust_data: isize,
        lpfn_hook: *const c_void,
        lp_template_name: *const u16,
        pv_reserved: *mut c_void,
        dw_reserved: u32,
        flags_ex: u32,
    }

    #[link(name = "comdlg32")]
    unsafe extern "system" {
        fn GetOpenFileNameW(lpofn: *mut OpenFileNameW) -> i32;
        fn GetSaveFileNameW(lpofn: *mut OpenFileNameW) -> i32;
    }

    pub fn open_file_dialog(title: &str, filter_label: &str, pattern: &str) -> Option<PathBuf> {
        let mut filter_w: Vec<u16> = Vec::new();
        filter_w.extend(filter_label.encode_utf16());
        filter_w.push(0);
        filter_w.extend(pattern.encode_utf16());
        filter_w.push(0);
        filter_w.extend("所有文件 (*.*)".encode_utf16());
        filter_w.push(0);
        filter_w.extend("*.*".encode_utf16());
        filter_w.push(0);
        filter_w.push(0);

        let title_w: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
        let mut file_buf = vec![0u16; 1024];

        let mut ofn = OpenFileNameW {
            l_struct_size: std::mem::size_of::<OpenFileNameW>() as u32,
            hwnd_owner: 0,
            h_instance: 0,
            lpstr_filter: filter_w.as_ptr(),
            lpstr_custom_filter: std::ptr::null_mut(),
            n_max_cust_filter: 0,
            n_filter_index: 1,
            lpstr_file: file_buf.as_mut_ptr(),
            n_max_file: file_buf.len() as u32,
            lpstr_file_title: std::ptr::null_mut(),
            n_max_file_title: 0,
            lpstr_initial_dir: std::ptr::null(),
            lpstr_title: title_w.as_ptr(),
            flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
            n_file_offset: 0,
            n_file_extension: 0,
            lpstr_def_ext: std::ptr::null(),
            l_cust_data: 0,
            lpfn_hook: std::ptr::null(),
            lp_template_name: std::ptr::null(),
            pv_reserved: std::ptr::null_mut(),
            dw_reserved: 0,
            flags_ex: 0,
        };

        let ok = unsafe { GetOpenFileNameW(&mut ofn) };
        if ok == 0 {
            return None;
        }
        let end = file_buf.iter().position(|&c| c == 0).unwrap_or(file_buf.len());
        let selected = String::from_utf16_lossy(&file_buf[..end]).trim().to_string();
        if selected.is_empty() {
            None
        } else {
            Some(PathBuf::from(selected))
        }
    }

    pub fn save_file_dialog(
        title: &str,
        default_name: &str,
        filter_label: &str,
        pattern: &str,
        default_ext: &str,
    ) -> Option<PathBuf> {
        let mut filter_w: Vec<u16> = Vec::new();
        filter_w.extend(filter_label.encode_utf16());
        filter_w.push(0);
        filter_w.extend(pattern.encode_utf16());
        filter_w.push(0);
        filter_w.extend("所有文件 (*.*)".encode_utf16());
        filter_w.push(0);
        filter_w.extend("*.*".encode_utf16());
        filter_w.push(0);
        filter_w.push(0);

        let title_w: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
        let def_ext_w: Vec<u16> = default_ext
            .trim_start_matches('.')
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut file_buf = vec![0u16; 1024];
        for (i, ch) in default_name.encode_utf16().take(file_buf.len() - 1).enumerate() {
            file_buf[i] = ch;
        }

        let mut ofn = OpenFileNameW {
            l_struct_size: std::mem::size_of::<OpenFileNameW>() as u32,
            hwnd_owner: 0,
            h_instance: 0,
            lpstr_filter: filter_w.as_ptr(),
            lpstr_custom_filter: std::ptr::null_mut(),
            n_max_cust_filter: 0,
            n_filter_index: 1,
            lpstr_file: file_buf.as_mut_ptr(),
            n_max_file: file_buf.len() as u32,
            lpstr_file_title: std::ptr::null_mut(),
            n_max_file_title: 0,
            lpstr_initial_dir: std::ptr::null(),
            lpstr_title: title_w.as_ptr(),
            flags: OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
            n_file_offset: 0,
            n_file_extension: 0,
            lpstr_def_ext: if default_ext.trim().is_empty() {
                std::ptr::null()
            } else {
                def_ext_w.as_ptr()
            },
            l_cust_data: 0,
            lpfn_hook: std::ptr::null(),
            lp_template_name: std::ptr::null(),
            pv_reserved: std::ptr::null_mut(),
            dw_reserved: 0,
            flags_ex: 0,
        };

        let ok = unsafe { GetSaveFileNameW(&mut ofn) };
        if ok == 0 {
            return None;
        }
        let end = file_buf.iter().position(|&c| c == 0).unwrap_or(file_buf.len());
        let selected = String::from_utf16_lossy(&file_buf[..end]).trim().to_string();
        if selected.is_empty() {
            None
        } else {
            Some(PathBuf::from(selected))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_exe_handles_quoted_command_and_icon_suffix() {
        assert_eq!(
            extract_exe_from_command_line(r#""D:\My Apps\Antigravity\Antigravity.exe" "%1""#),
            Some(PathBuf::from(r"D:\My Apps\Antigravity\Antigravity.exe"))
        );
        assert_eq!(
            extract_exe_from_command_line(r"C:\Users\demo\AppData\Local\Programs\antigravity\Antigravity.exe,0"),
            Some(PathBuf::from(r"C:\Users\demo\AppData\Local\Programs\antigravity\Antigravity.exe"))
        );
        assert_eq!(
            extract_exe_from_command_line(r"E:\Antigravity\Antigravity.exe --url %1"),
            Some(PathBuf::from(r"E:\Antigravity\Antigravity.exe"))
        );
    }

    #[test]
    fn extract_lnk_bytes_finds_ascii_and_utf16le_paths() {
        let mut blob = Vec::new();
        blob.extend_from_slice(b"\x00\x01garbage D:\\Custom\\Antigravity\\Antigravity.exe\x00tail");
        let utf16_str = r"E:\工具\Antigravity\Antigravity.exe";
        for u in utf16_str.encode_utf16() {
            blob.extend_from_slice(&u.to_le_bytes());
        }
        blob.extend_from_slice(&[0, 0]);

        let paths = extract_exe_paths_from_lnk_bytes(&blob, "antigravity.exe");
        assert!(paths.contains(&PathBuf::from(r"D:\Custom\Antigravity\Antigravity.exe")));
        assert!(paths.contains(&PathBuf::from(r"E:\工具\Antigravity\Antigravity.exe")));
    }
}
