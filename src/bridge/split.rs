use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use crate::core::models::{AppSettings, DEFAULT_IDE_ROUTE_MODE, DEFAULT_IDE_SPLIT_FALLBACK};

/// Google / Antigravity 核心与强关联域名后缀（受安全护栏保护，分流模式下绝不允许被误放行）。
const GOOGLE_CORE_PROTECTED_SUFFIXES: &[&str] = &[
    "google.com",
    "googleapis.com",
    "googleusercontent.com",
    "gstatic.com",
    "google.dev",
    "withgoogle.com",
    "google",
    "goog",
    "gmail.com",
    "googlemail.com",
    "deepmind.com",
    "antigravity.dev",
    "antigravity.ai",
    "antigravity.io",
    "gvt1.com",
    "gvt2.com",
    "gvt3.com",
    "ggpht.com",
    "1e100.net",
    "recaptcha.net",
    "accounts.youtube.com",
    "web.app",
    "appspot.com",
    "run.app",
    "doubleclick.net",
];

/// Google 周边遥测 / Firebase / 统计域（默认走账号出口，允许用户按需显式 bypass）。
const GOOGLE_ADJACENT_SUFFIXES: &[&str] = &[
    "firebaseio.com",
    "firebaseapp.com",
    "firebase.com",
    "app-measurement.com",
    "crashlytics.com",
    "google-analytics.com",
    "googletagmanager.com",
    "googlesyndication.com",
    "googleadservices.com",
];

/// 供 UI 展示的内置规则分组（与真实路由器判定共享同一常量，杜绝前后端规则漂移）。
#[derive(Clone, Debug)]
pub struct BuiltinRuleGroup {
    pub title: &'static str,
    pub locked: bool,
    pub domains: &'static [&'static str],
}

/// 内置本地与局域网直连规则标签（供 UI 三栏直连目录与引擎保持单一事实来源）。
const BUILTIN_LOCAL_DIRECT_LABELS: &[&str] = &[
    "localhost",
    "127.0.0.1 / ::1",
    "10.0.0.0/8",
    "172.16.0.0/12",
    "192.168.0.0/16",
    "100.64.0.0/10",
    "*.local / *.lan",
];

pub fn builtin_google_core_domains() -> &'static [&'static str] {
    GOOGLE_CORE_PROTECTED_SUFFIXES
}

pub fn builtin_google_adjacent_domains() -> &'static [&'static str] {
    GOOGLE_ADJACENT_SUFFIXES
}

pub fn builtin_local_direct_domains() -> &'static [&'static str] {
    BUILTIN_LOCAL_DIRECT_LABELS
}

/// 自定义规则归属的三栏出口目标。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RouteRuleTarget {
    Account,
    Hop,
    Direct,
}

/// 路由判定的具体命中原因（供前端域名实时检测条清晰展示）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RouteMatchReason {
    GlobalMode,
    BuiltinLocal,
    BuiltinGoogleCore,
    BuiltinGoogleAdjacent,
    PublicIpGuard,
    CustomAccount,
    CustomHop,
    CustomHopNoUpstream,
    CustomDirect,
    LegacyBypass,
    DefaultFallbackHop,
    DefaultFallbackDirect,
    DefaultFallbackNoHop,
    EgressDisabledHop,
    EgressDisabledDirect,
}

impl RouteMatchReason {
    pub fn label(self) -> &'static str {
        match self {
            Self::GlobalMode => "全局模式强制账号出口",
            Self::BuiltinLocal => "内置本地 / 局域网直连",
            Self::BuiltinGoogleCore => "Google 核心护栏（锁定）",
            Self::BuiltinGoogleAdjacent => "Google 遥测与周边（默认）",
            Self::PublicIpGuard => "公网纯 IP 安全兜底",
            Self::CustomAccount => "自定义 · 账号出口",
            Self::CustomHop => "自定义 · 前置代理",
            Self::CustomHopNoUpstream => "自定义前置（未配跳板回落直连）",
            Self::CustomDirect => "自定义 · 本机直连",
            Self::LegacyBypass => "兼容旧版放行规则",
            Self::DefaultFallbackHop => "未命中规则 · 默认走前置代理",
            Self::DefaultFallbackDirect => "未命中规则 · 默认本机直连",
            Self::DefaultFallbackNoHop => "未命中规则 · 未配跳板直连",
            Self::EgressDisabledHop => "代理出口已关闭 · 走前置代理",
            Self::EgressDisabledDirect => "代理出口已关闭 · 本机直连",
        }
    }
}

pub fn builtin_rule_groups() -> Vec<BuiltinRuleGroup> {
    vec![
        BuiltinRuleGroup {
            title: "Google / Antigravity 核心（受护栏保护）",
            locked: true,
            domains: GOOGLE_CORE_PROTECTED_SUFFIXES,
        },
        BuiltinRuleGroup {
            title: "Google 遥测与周边",
            locked: false,
            domains: GOOGLE_ADJACENT_SUFFIXES,
        },
    ]
}

/// 判断主机名是否属于 Google 各国家/地区 ccTLD（如 `google.com.hk`、`google.co.jp`、`google.co.uk`、`google.de` 及其任意子域）。
fn is_google_regional_domain(host: &str) -> bool {
    let parts: Vec<&str> = host.split('.').filter(|p| !p.is_empty()).collect();
    let n = parts.len();
    if n < 2 {
        return false;
    }
    let last = parts[n - 1];
    let is_two_letter_cc = last.len() == 2 && last.bytes().all(|b| b.is_ascii_lowercase());
    if !is_two_letter_cc {
        return false;
    }
    // 匹配 google.<cc> / *.google.<cc>（如 google.de / www.google.fr）
    if parts[n - 2] == "google" {
        return true;
    }
    // 匹配 google.com.<cc> / google.co.<cc> 及其任意子域（如 google.com.hk / www.google.co.jp）
    if n >= 3 && parts[n - 3] == "google" && (parts[n - 2] == "com" || parts[n - 2] == "co") {
        return true;
    }
    false
}

/// 统一判定给定主机名是否命中 Google 核心受保护护栏（静态后缀 + 地区 ccTLD）。
fn matches_google_core_host(host: &str) -> bool {
    matches_any_static(host, GOOGLE_CORE_PROTECTED_SUFFIXES) || is_google_regional_domain(host)
}

/// 判断给定域名是否落在不可放行的 Google 核心护栏内。
pub fn is_core_protected_domain(raw: &str) -> bool {
    let norm = normalize_rule_token(raw);
    !norm.is_empty() && matches_google_core_host(&norm)
}

/// 规范化用户输入的一条规则域名（自动去除协议、路径、端口与前导通配符）。
pub fn normalize_custom_domain(raw: &str) -> String {
    normalize_rule_token(raw)
}

/// 向逗号分隔规则串中追加一条去重后的规范域名。
pub fn add_domain_rule(raw_list: &str, domain: &str) -> String {
    let norm = normalize_rule_token(domain);
    let mut items = parse_domain_list(raw_list);
    if !norm.is_empty() && !items.iter().any(|x| x == &norm) {
        items.push(norm);
    }
    items.join(", ")
}

/// 从逗号分隔规则串中移除指定规范域名。
pub fn remove_domain_rule(raw_list: &str, domain: &str) -> String {
    let norm = normalize_rule_token(domain);
    let items: Vec<String> = parse_domain_list(raw_list)
        .into_iter()
        .filter(|x| x != &norm)
        .collect();
    items.join(", ")
}

/// IDE 路由单条出站连接的决策结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OutboundDecision {
    /// 走当前激活账号绑定的专属住宅代理（Fail-Closed）
    AccountProxy,
    /// 走本地前置通用代理跳板（如 Clash / v2rayN / Xray）
    LocalHop(String),
    /// 本机直连
    Direct,
}

impl OutboundDecision {
    pub fn route_tag(&self) -> &'static str {
        match self {
            Self::AccountProxy => "account",
            Self::LocalHop(_) => "hop",
            Self::Direct => "direct",
        }
    }
}

/// IDE 动态路由 (:18921) 的实时出站分流策略（支持保存配置后无重启热更新）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdeSplitPolicy {
    /// 是否启用账号专属代理出口（false 时清理账号代理层，原本走账号出口的流量统一改走前置代理 / 本机直连）
    pub proxy_egress_enabled: bool,
    /// "split" | "global"
    pub mode: String,
    /// "auto" | "direct"（决定除内置与自定义规则外，未命中域名的默认去向）
    pub fallback: String,
    /// 当前配置的本机前置跳板（供前置代理规则与 fallback=="auto" 承接）
    pub default_local_hop: String,
    pub extra_account_domains: Vec<String>,
    pub hop_domains: Vec<String>,
    pub direct_domains: Vec<String>,
    /// 历史兼容字段（旧配置中的 ide_split_bypass_domains）
    pub bypass_domains: Vec<String>,
}

impl Default for IdeSplitPolicy {
    fn default() -> Self {
        Self {
            proxy_egress_enabled: true,
            mode: DEFAULT_IDE_ROUTE_MODE.to_string(),
            fallback: DEFAULT_IDE_SPLIT_FALLBACK.to_string(),
            default_local_hop: String::new(),
            extra_account_domains: Vec::new(),
            hop_domains: Vec::new(),
            direct_domains: Vec::new(),
            bypass_domains: Vec::new(),
        }
    }
}

impl IdeSplitPolicy {
    pub fn from_settings(s: &AppSettings) -> Self {
        let mode = if s.ide_route_mode.eq_ignore_ascii_case("global") {
            "global".to_string()
        } else {
            "split".to_string()
        };
        let fallback = if s.ide_split_fallback.eq_ignore_ascii_case("direct") {
            "direct".to_string()
        } else {
            "auto".to_string()
        };
        Self {
            proxy_egress_enabled: s.proxy_egress_enabled,
            mode,
            fallback,
            default_local_hop: s.default_local_hop.trim().to_string(),
            extra_account_domains: parse_domain_list(&s.ide_split_extra_account_domains),
            hop_domains: parse_domain_list(&s.ide_split_hop_domains),
            direct_domains: parse_domain_list(&s.ide_split_direct_domains),
            bypass_domains: parse_domain_list(&s.ide_split_bypass_domains),
        }
    }

    pub fn is_global(&self) -> bool {
        self.mode.eq_ignore_ascii_case("global")
    }

    pub fn has_local_hop(&self) -> bool {
        !self.default_local_hop.trim().is_empty()
    }

    /// 代理出口关闭时，原本走账号出口的流量直接收敛到前置代理（未配前置跳板时回落本机直连）。
    fn egress_disabled_outbound(&self) -> (OutboundDecision, RouteMatchReason) {
        let hop = self.default_local_hop.trim();
        if !hop.is_empty() {
            (
                OutboundDecision::LocalHop(hop.to_string()),
                RouteMatchReason::EgressDisabledHop,
            )
        } else {
            (
                OutboundDecision::Direct,
                RouteMatchReason::EgressDisabledDirect,
            )
        }
    }

    /// 决定目标主机 `raw_host` 的出站路线。
    pub fn decide(&self, raw_host: &str) -> OutboundDecision {
        self.decide_with_reason(raw_host).0
    }

    /// 决定目标主机 `raw_host` 的出站路线与具体命中原因。
    pub fn decide_with_reason(&self, raw_host: &str) -> (OutboundDecision, RouteMatchReason) {
        let host = normalize_host(raw_host);
        if host.is_empty() {
            return if self.proxy_egress_enabled {
                (OutboundDecision::AccountProxy, RouteMatchReason::GlobalMode)
            } else {
                self.egress_disabled_outbound()
            };
        }

        // 账号代理出口已关闭：彻底跳过账号出口代理节点，复用现存前置代理与直连分流设置
        if !self.proxy_egress_enabled {
            if is_local_or_private_host(&host) {
                return (OutboundDecision::Direct, RouteMatchReason::BuiltinLocal);
            }
            if self.is_global() {
                return self.egress_disabled_outbound();
            }
            // Google 核心与周边、自定义账号域与公网纯 IP 均收敛到前置代理（未配则直连）
            if matches_google_core_host(&host) {
                return self.egress_disabled_outbound();
            }
            let best_acc = longest_matching_suffix_len(&host, &self.extra_account_domains);
            let best_dir = longest_matching_suffix_len(&host, &self.direct_domains);
            let best_hop = longest_matching_suffix_len(&host, &self.hop_domains);
            let max_len = best_acc.max(best_dir).max(best_hop);
            if max_len > 0 {
                if best_acc == max_len {
                    return self.egress_disabled_outbound();
                }
                if best_dir == max_len {
                    return (OutboundDecision::Direct, RouteMatchReason::CustomDirect);
                }
                if best_hop == max_len {
                    let hop = self.default_local_hop.trim();
                    return if !hop.is_empty() {
                        (
                            OutboundDecision::LocalHop(hop.to_string()),
                            RouteMatchReason::CustomHop,
                        )
                    } else {
                        (
                            OutboundDecision::Direct,
                            RouteMatchReason::CustomHopNoUpstream,
                        )
                    };
                }
            }
            if matches_any_suffix(&host, &self.bypass_domains) {
                return (self.non_google_outbound().0, RouteMatchReason::LegacyBypass);
            }
            if matches_any_static(&host, GOOGLE_ADJACENT_SUFFIXES) {
                return self.egress_disabled_outbound();
            }
            if host.parse::<IpAddr>().is_ok() {
                return self.egress_disabled_outbound();
            }
            return self.non_google_outbound();
        }

        // 全局模式：全部流量一律走当前账号专属代理（Fail-Closed）
        if self.is_global() {
            return (OutboundDecision::AccountProxy, RouteMatchReason::GlobalMode);
        }

        // 1. 本地回环与局域网私网地址：直接放行直连，绝不送进远端住宅代理
        if is_local_or_private_host(&host) {
            return (OutboundDecision::Direct, RouteMatchReason::BuiltinLocal);
        }

        // 2. Google / Antigravity 核心受保护生态域（安全护栏：含地区 ccTLD，不可被前置/直连规则误放行）
        if matches_google_core_host(&host) {
            return (
                OutboundDecision::AccountProxy,
                RouteMatchReason::BuiltinGoogleCore,
            );
        }

        // 3. 三栏自定义规则按「最长后缀优先」精确匹配（同长度优先级：账号出口 > 本机直连 > 前置代理）
        let best_acc = longest_matching_suffix_len(&host, &self.extra_account_domains);
        let best_dir = longest_matching_suffix_len(&host, &self.direct_domains);
        let best_hop = longest_matching_suffix_len(&host, &self.hop_domains);
        let max_len = best_acc.max(best_dir).max(best_hop);
        if max_len > 0 {
            if best_acc == max_len {
                return (
                    OutboundDecision::AccountProxy,
                    RouteMatchReason::CustomAccount,
                );
            }
            if best_dir == max_len {
                return (OutboundDecision::Direct, RouteMatchReason::CustomDirect);
            }
            if best_hop == max_len {
                let hop = self.default_local_hop.trim();
                return if !hop.is_empty() {
                    (
                        OutboundDecision::LocalHop(hop.to_string()),
                        RouteMatchReason::CustomHop,
                    )
                } else {
                    (
                        OutboundDecision::Direct,
                        RouteMatchReason::CustomHopNoUpstream,
                    )
                };
            }
        }

        // 4. 兼容历史单桶放行列表
        if matches_any_suffix(&host, &self.bypass_domains) {
            return (self.non_google_outbound().0, RouteMatchReason::LegacyBypass);
        }

        // 5. Google 周边遥测 / Firebase 域名（默认归属账号出口，允许被上方第 3 步自定义移入前置/直连）
        if matches_any_static(&host, GOOGLE_ADJACENT_SUFFIXES) {
            return (
                OutboundDecision::AccountProxy,
                RouteMatchReason::BuiltinGoogleAdjacent,
            );
        }

        // 6. 未知公网纯 IP 字面量：安全兜底走账号代理（防 Google gRPC/QUIC 回退直连 IP 漏网）
        if host.parse::<IpAddr>().is_ok() {
            return (
                OutboundDecision::AccountProxy,
                RouteMatchReason::PublicIpGuard,
            );
        }

        // 7. 其余未命中域名：按默认兜底策略分流（走前置代理 / 本机直连）
        self.non_google_outbound()
    }

    fn non_google_outbound(&self) -> (OutboundDecision, RouteMatchReason) {
        if self.fallback.eq_ignore_ascii_case("direct") {
            (
                OutboundDecision::Direct,
                RouteMatchReason::DefaultFallbackDirect,
            )
        } else if !self.default_local_hop.trim().is_empty() {
            (
                OutboundDecision::LocalHop(self.default_local_hop.trim().to_string()),
                RouteMatchReason::DefaultFallbackHop,
            )
        } else {
            (
                OutboundDecision::Direct,
                RouteMatchReason::DefaultFallbackNoHop,
            )
        }
    }
}

pub fn parse_domain_list(raw: &str) -> Vec<String> {
    raw.split(|c: char| c == ',' || c == ';' || c == '\n' || c == '\r' || c.is_whitespace())
        .map(normalize_rule_token)
        .filter(|s| !s.is_empty())
        .collect()
}

fn normalize_rule_token(raw: &str) -> String {
    let mut s = raw.trim().to_ascii_lowercase();
    if let Some(rest) = s.strip_prefix("https://") {
        s = rest.to_string();
    } else if let Some(rest) = s.strip_prefix("http://") {
        s = rest.to_string();
    }
    if let Some((host, _)) = s.split_once('/') {
        s = host.to_string();
    }
    if let Some((host, _)) = s.split_once(':') {
        s = host.to_string();
    }
    s = s
        .trim_start_matches("*.")
        .trim_start_matches('.')
        .trim_end_matches('.')
        .to_string();
    s
}

fn normalize_host(raw: &str) -> String {
    raw.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

fn host_matches_suffix(host: &str, suffix: &str) -> bool {
    if host == suffix {
        return true;
    }
    host.len() > suffix.len()
        && host.ends_with(suffix)
        && host.as_bytes()[host.len() - suffix.len() - 1] == b'.'
}

fn matches_any_static(host: &str, suffixes: &[&str]) -> bool {
    suffixes.iter().any(|s| host_matches_suffix(host, s))
}

fn matches_any_suffix(host: &str, suffixes: &[String]) -> bool {
    suffixes.iter().any(|s| host_matches_suffix(host, s))
}

fn longest_matching_suffix_len(host: &str, suffixes: &[String]) -> usize {
    suffixes
        .iter()
        .filter(|s| host_matches_suffix(host, s))
        .map(|s| s.len())
        .max()
        .unwrap_or(0)
}

fn is_local_or_private_host(host: &str) -> bool {
    if host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".lan")
        || host.ends_with(".internal")
    {
        return true;
    }
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => is_private_v4(ip),
        Ok(IpAddr::V6(ip)) => is_private_v6(ip),
        Err(_) => false,
    }
}

fn is_private_v4(ip: Ipv4Addr) -> bool {
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || (ip.octets()[0] == 100 && (ip.octets()[1] & 0b1100_0000) == 64) // CGNAT 100.64.0.0/10
}

fn is_private_v6(ip: Ipv6Addr) -> bool {
    ip.is_loopback()
        || ip.is_unspecified()
        || (ip.segments()[0] & 0xfe00) == 0xfc00 // ULA fc00::/7
        || (ip.segments()[0] & 0xffc0) == 0xfe80 // Link-local fe80::/10
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_mode_routes_google_ecosystem_to_account_and_dev_domains_to_hop_or_direct() {
        let mut s = AppSettings::default();
        s.ide_route_mode = "split".into();
        s.ide_split_fallback = "auto".into();
        s.default_local_hop = "127.0.0.1:10808".into();
        let policy = IdeSplitPolicy::from_settings(&s);

        // Google / Antigravity 生态必须走账号代理
        for h in [
            "cloudcode-pa.googleapis.com",
            "daily-cloudcode-pa.googleapis.com",
            "oauth2.googleapis.com",
            "accounts.google.com",
            "accounts.youtube.com",
            "antigravity.google",
            "deepmind.google",
            "pki.goog",
            "lh3.googleusercontent.com",
            "fonts.gstatic.com",
            "dl.gvt1.com",
            "www.recaptcha.net",
            "firebaselogging-pa.googleapis.com",
            "142.250.190.78", // 未知公网 IP 安全兜底走账号代理
        ] {
            assert_eq!(
                policy.decide(h),
                OutboundDecision::AccountProxy,
                "expected AccountProxy for {h}"
            );
        }

        // 开发与普通非 Google 域名走前置跳板
        for h in [
            "github.com",
            "api.github.com",
            "registry.npmjs.org",
            "crates.io",
            "pypi.org",
            "example.com",
            "mygoogle.example.com", // 不可被 google.com 误匹配
        ] {
            assert_eq!(
                policy.decide(h),
                OutboundDecision::LocalHop("127.0.0.1:10808".into()),
                "expected LocalHop for {h}"
            );
        }

        // 私网与本机直接直连
        for h in ["127.0.0.1", "localhost", "192.168.1.10", "10.0.0.5", "::1"] {
            assert_eq!(
                policy.decide(h),
                OutboundDecision::Direct,
                "expected Direct for {h}"
            );
        }

        // 无跳板或强制 direct 时非 Google 走本机直连
        s.ide_split_fallback = "direct".into();
        let direct_policy = IdeSplitPolicy::from_settings(&s);
        assert_eq!(direct_policy.decide("github.com"), OutboundDecision::Direct);
        assert_eq!(
            direct_policy.decide("cloudcode-pa.googleapis.com"),
            OutboundDecision::AccountProxy
        );
    }

    #[test]
    fn global_mode_and_custom_rules_behave_strictly() {
        let mut s = AppSettings::default();
        s.ide_route_mode = "global".into();
        s.default_local_hop = "127.0.0.1:10808".into();
        let global = IdeSplitPolicy::from_settings(&s);
        assert_eq!(global.decide("github.com"), OutboundDecision::AccountProxy);
        assert_eq!(
            global.decide("cloudcode-pa.googleapis.com"),
            OutboundDecision::AccountProxy
        );

        // 自定义规则 + 核心 Google 护栏不可被 bypass 误放行
        s.ide_route_mode = "split".into();
        s.ide_split_extra_account_domains = "*.claude.ai, openai.com".into();
        s.ide_split_bypass_domains = "accounts.google.com, crashlytics.com".into();
        let custom = IdeSplitPolicy::from_settings(&s);
        assert_eq!(
            custom.decide("api.claude.ai"),
            OutboundDecision::AccountProxy
        );
        assert_eq!(custom.decide("openai.com"), OutboundDecision::AccountProxy);
        assert_eq!(
            custom.decide("accounts.google.com"),
            OutboundDecision::AccountProxy,
            "core Google domain must never be bypassed"
        );
        assert_eq!(
            custom.decide("crashlytics.com"),
            OutboundDecision::LocalHop("127.0.0.1:10808".into())
        );
    }

    #[test]
    fn split_handles_case_trailing_dots_ipv6_brackets_spoofed_suffixes_and_ip_boundaries() {
        let mut s = AppSettings::default();
        s.ide_route_mode = "split".into();
        s.ide_split_fallback = "auto".into();
        s.default_local_hop = "127.0.0.1:7897".into();
        // 故意尝试把受保护核心 Google 域加入 bypass，必须全部被护栏拦回账号出口
        s.ide_split_bypass_domains =
            "google.com, googleapis.com, accounts.youtube.com, gstatic.com, antigravity.google"
                .into();
        let policy = IdeSplitPolicy::from_settings(&s);

        // 大小写、FQDN 尾部点、带括号公网 IPv6、受保护核心域 -> 必须走账号出口
        for h in [
            "ACCOUNTS.GOOGLE.COM.",
            "Daily-CloudCode-Pa.Sandbox.GoogleApis.Com.",
            "ANTIGRAVITY.GOOGLE",
            "accounts.youtube.com",
            "fonts.gstatic.com",
            "[2607:f8b0:4005:80b::200e]", // Google 公网 IPv6
            "8.8.8.8",
            "172.15.255.255", // 紧邻 172.16/12 边界外的公网 IP
            "172.32.0.1",     // 紧邻 172.31 边界外的公网 IP
            "100.63.255.255", // 紧邻 CGNAT 100.64/10 边界外
            "100.128.0.1",    // 紧邻 CGNAT 100.127 边界外
        ] {
            assert_eq!(
                policy.decide(h),
                OutboundDecision::AccountProxy,
                "expected AccountProxy for {h}"
            );
        }

        // 仿冒后缀域不能被误判为 Google 域（应走分流跳板）
        for h in [
            "evilgoogle.com",
            "notgoogleapis.com",
            "google.com.evil.org",
            "fakegoog",
            "github.com",
        ] {
            assert_eq!(
                policy.decide(h),
                OutboundDecision::LocalHop("127.0.0.1:7897".into()),
                "expected LocalHop for spoof/non-google {h}"
            );
        }

        // 私网/回环 IPv4 与 IPv6 必须直连
        for h in [
            "127.0.0.1",
            "10.0.0.1",
            "172.16.0.1",
            "172.31.255.254",
            "192.168.0.1",
            "100.64.0.1",
            "100.127.255.254",
            "169.254.1.1",
            "[::1]",
            "[fe80::1]",
            "[fd12:3456::1]",
            "myhost.local",
        ] {
            assert_eq!(
                policy.decide(h),
                OutboundDecision::Direct,
                "expected Direct for private/local {h}"
            );
        }

        // 杂乱自定义规则格式解析
        let parsed =
            parse_domain_list("https://api.claude.ai/v1\n *.OPENAI.COM; .foo.bar:8443 , ");
        assert_eq!(parsed, vec!["api.claude.ai", "openai.com", "foo.bar"]);

        // 规则增删、去重与核心护栏检测
        assert!(is_core_protected_domain("accounts.google.com"));
        assert!(is_core_protected_domain("https://antigravity.google/foo"));
        assert!(!is_core_protected_domain("crashlytics.com"));
        assert!(!is_core_protected_domain("github.com"));

        let list1 = add_domain_rule("", "*.Claude.AI");
        assert_eq!(list1, "claude.ai");
        let list2 = add_domain_rule(&list1, "https://openai.com/v1");
        assert_eq!(list2, "claude.ai, openai.com");
        let list3 = add_domain_rule(&list2, "claude.ai");
        assert_eq!(list3, "claude.ai, openai.com");
        let list4 = remove_domain_rule(&list3, "claude.ai");
        assert_eq!(list4, "openai.com");
    }

    #[test]
    fn three_way_custom_rules_override_default_fallback_and_longest_suffix_wins() {
        let mut s = AppSettings::default();
        s.ide_route_mode = "split".into();
        s.ide_split_fallback = "auto".into();
        s.default_local_hop = "127.0.0.1:10808".into();
        // 默认走前置代理，但把国内服务加入本机直连、特定 AI 站点加入账号出口
        s.ide_split_extra_account_domains = "claude.ai".into();
        s.ide_split_direct_domains = "aliyun.com, mirrors.tuna.tsinghua.edu.cn, crashlytics.com".into();
        s.ide_split_hop_domains = "global.aliyun.com".into();
        let policy = IdeSplitPolicy::from_settings(&s);

        // 1. 常规未命中域名走默认前置代理
        let (dec, reason) = policy.decide_with_reason("github.com");
        assert_eq!(dec, OutboundDecision::LocalHop("127.0.0.1:10808".into()));
        assert_eq!(reason, RouteMatchReason::DefaultFallbackHop);

        // 2. 命中直连栏的国内服务即使默认走前置，也单独直连
        let (dec, reason) = policy.decide_with_reason("ecs.aliyun.com");
        assert_eq!(dec, OutboundDecision::Direct);
        assert_eq!(reason, RouteMatchReason::CustomDirect);
        assert_eq!(
            policy.decide("mirrors.tuna.tsinghua.edu.cn"),
            OutboundDecision::Direct
        );

        // 3. 最长后缀优先：global.aliyun.com 比 aliyun.com 更具体，命中前置代理
        let (dec, reason) = policy.decide_with_reason("api.global.aliyun.com");
        assert_eq!(dec, OutboundDecision::LocalHop("127.0.0.1:10808".into()));
        assert_eq!(reason, RouteMatchReason::CustomHop);

        // 4. Google 遥测周边域可按需显式移入直连
        assert_eq!(policy.decide("crashlytics.com"), OutboundDecision::Direct);

        // 5. 核心 Google 域即使被写进 direct/hop 列表，仍受护栏强制锁定账号出口
        s.ide_split_direct_domains = "googleapis.com, accounts.google.com, aliyun.com".into();
        s.ide_split_hop_domains = "antigravity.google, github.com".into();
        s.ide_split_fallback = "direct".into();
        let direct_default = IdeSplitPolicy::from_settings(&s);

        // 默认直连时，未命中域名直连，但命中前置代理栏的 github.com 单独走前置代理
        assert_eq!(direct_default.decide("qq.com"), OutboundDecision::Direct);
        let (dec, reason) = direct_default.decide_with_reason("api.github.com");
        assert_eq!(dec, OutboundDecision::LocalHop("127.0.0.1:10808".into()));
        assert_eq!(reason, RouteMatchReason::CustomHop);

        // 受保护 Google 核心域绝不被直连/前置覆盖
        for core in [
            "cloudcode-pa.googleapis.com",
            "accounts.google.com",
            "antigravity.google",
        ] {
            let (d, r) = direct_default.decide_with_reason(core);
            assert_eq!(d, OutboundDecision::AccountProxy, "guardrail failed for {core}");
            assert_eq!(r, RouteMatchReason::BuiltinGoogleCore);
        }

        // 未配置前置跳板时，命中前置栏安全回落直连并标注原因
        s.default_local_hop.clear();
        let no_hop = IdeSplitPolicy::from_settings(&s);
        let (d, r) = no_hop.decide_with_reason("github.com");
        assert_eq!(d, OutboundDecision::Direct);
        assert_eq!(r, RouteMatchReason::CustomHopNoUpstream);
    }

    #[test]
    fn google_regional_cctlds_and_ecosystem_domains_are_core_protected() {
        let mut s = AppSettings::default();
        s.ide_route_mode = "split".into();
        s.ide_split_fallback = "direct".into();
        s.ide_split_direct_domains =
            "google.com.hk, google.co.jp, google.de, gmail.com, web.app, appspot.com, run.app, doubleclick.net"
                .into();
        let policy = IdeSplitPolicy::from_settings(&s);

        for protected in [
            "google.com.hk",
            "www.google.com.tw",
            "accounts.google.co.jp",
            "google.co.uk",
            "www.google.de",
            "google.fr",
            "mail.gmail.com",
            "googlemail.com",
            "demo.web.app",
            "my-proj.appspot.com",
            "svc.a.run.app",
            "ad.doubleclick.net",
        ] {
            assert!(
                is_core_protected_domain(protected),
                "{protected} should be core-protected"
            );
            let (dec, reason) = policy.decide_with_reason(protected);
            assert_eq!(
                dec,
                OutboundDecision::AccountProxy,
                "regional/ecosystem domain must stay on account proxy: {protected}"
            );
            assert_eq!(reason, RouteMatchReason::BuiltinGoogleCore);
        }

        // 非 Google 域名不得误匹配
        for non_google in ["mygoogle.de", "notgoogle.co.jp", "example.co.uk", "google.shop"] {
            assert!(
                !is_core_protected_domain(non_google),
                "{non_google} must not be falsely matched as Google ccTLD"
            );
        }
    }

    #[test]
    fn egress_disabled_routes_google_to_local_hop_and_preserves_split_direct_rules() {
        let mut s = AppSettings::default();
        s.proxy_egress_enabled = false;
        s.ide_route_mode = "split".into();
        s.ide_split_fallback = "auto".into();
        s.default_local_hop = "127.0.0.1:7890".into();
        s.ide_split_direct_domains = "aliyun.com".into();
        s.ide_split_extra_account_domains = "claude.ai".into();

        let policy = IdeSplitPolicy::from_settings(&s);
        let (dec, reason) = policy.decide_with_reason("daily-cloudcode-pa.googleapis.com");
        assert_eq!(dec, OutboundDecision::LocalHop("127.0.0.1:7890".into()));
        assert_eq!(reason, RouteMatchReason::EgressDisabledHop);

        assert_eq!(
            policy.decide("api.claude.ai"),
            OutboundDecision::LocalHop("127.0.0.1:7890".into())
        );
        assert_eq!(policy.decide("ecs.aliyun.com"), OutboundDecision::Direct);
        assert_eq!(policy.decide("127.0.0.1"), OutboundDecision::Direct);
        assert_eq!(
            policy.decide("github.com"),
            OutboundDecision::LocalHop("127.0.0.1:7890".into())
        );

        // 未配置前置跳板时回落本机直连
        s.default_local_hop.clear();
        let direct_policy = IdeSplitPolicy::from_settings(&s);
        let (dec2, reason2) = direct_policy.decide_with_reason("accounts.google.com");
        assert_eq!(dec2, OutboundDecision::Direct);
        assert_eq!(reason2, RouteMatchReason::EgressDisabledDirect);
    }
}
