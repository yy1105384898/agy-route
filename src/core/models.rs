use std::collections::HashMap;

use serde::{Deserialize, Serialize};

pub const DEFAULT_HUB_VERSION: &str = "4.3.0";
pub const DEFAULT_HUB_CL: &str = "1023160026";
pub const KNOWN_STABLE_CHROME: &str = "132.0.6834.160";
pub const KNOWN_STABLE_ELECTRON: &str = "39.2.3";
/// 默认前置跳板置空（直连远端代理），避免假设陌生电脑已运行 10808 xray；需要级联时可在设置页一键探测并填入。
pub const DEFAULT_LOCAL_HOP: &str = "";
/// 可选外部代理台账路径默认置空，不再硬编码本机私有路径。
pub const DEFAULT_BROWSER_REGISTRY_PATH: &str = "";
pub const BRIDGE_PORT_MIN: u16 = 10900;
pub const BRIDGE_PORT_MAX: u16 = 10999;
pub const DEFAULT_IDE_ROUTER_PORT: u16 = 18921;
pub const DEFAULT_AUTO_SWITCH_COOLDOWN_SECS: u64 = 120;
pub const DEFAULT_AUTO_SWITCH_MIN_PCT: i32 = 5;
pub const DEFAULT_AUTO_SWITCH_TRIGGER_PCT: i32 = 0;
pub const DEFAULT_AUTO_SWITCH_MODE: &str = "auto";
pub const DEFAULT_AUTO_SWITCH_IDLE_GRACE_SECS: u64 = 5;
pub const DEFAULT_MCP_EXPOSE_MODE: &str = "all";
pub const DEFAULT_MCP_QUOTA_FLOOR_PCT: i32 = 20;
pub const DEFAULT_ACP_EXPOSE_MODE: &str = "all";
pub const DEFAULT_ACP_QUOTA_FLOOR_PCT: i32 = 20;
pub const DEFAULT_ACP_STRATEGY: &str = "sequential";
pub const DEFAULT_ACP_DEFAULT_ACCOUNT: &str = "auto";
pub const DEFAULT_QUOTA_AUTO_REFRESH_INTERVAL_MINS: u64 = 120;
pub const DEFAULT_QUOTA_AUTO_REFRESH_SCOPE: &str = "non_banned";
pub const DEFAULT_IDE_ROUTE_MODE: &str = "split";
pub const DEFAULT_IDE_SPLIT_FALLBACK: &str = "auto";
pub const DEFAULT_GEMINI_BRIDGE_PORT: u16 = 47645;
pub const DEFAULT_GEMINI_BRIDGE_APPROVAL_WAIT_SECS: u32 = 30;
pub const DEFAULT_GEMINI_BRIDGE_SSH_PORT: u16 = 22;
pub const DEFAULT_GEMINI_BRIDGE_SSH_REMOTE_PORT: u16 = 14764;
pub const GEMINI_WEB_APP_URL: &str = "https://gemini.google.com/app";
/// 内嵌 Mihomo 内核默认控制端口（与现有 18920/18921/7890 物理隔离，冲突时自动顺延）
pub const MIHOMO_CONTROL_PORT: u16 = 19920;
/// 内嵌 Mihomo 作为「内置前置跳板」时监听的本地混合代理端口（HTTP + SOCKS5，替代本机 Clash :7890）
pub const MIHOMO_HOP_PORT: u16 = 11899;
/// 默认软件联网更新源（指向个人二开仓库 GitHub Releases，也支持在设置页改为任意自建静态服务器 `latest.json`）
pub const DEFAULT_UPDATE_FEED_URL: &str =
    "https://api.github.com/repos/yy1105384898/agy-route/releases/latest";
/// 内置实测可用的 GitHub 下载镜像加速站（默认按直连优先、失败或过慢时依次自动切换，也支持手动指定）
pub const BUILTIN_GITHUB_MIRRORS: &[(&str, &str)] = &[
    ("ghfast.top", "https://ghfast.top/"),
    ("gh-proxy.com", "https://gh-proxy.com/"),
    ("hk.gh-proxy.com", "https://hk.gh-proxy.com/"),
];
/// 仅使用官方原站下载（禁用第三方镜像加速）的设置哨兵值
pub const GITHUB_MIRROR_MODE_DIRECT: &str = "direct";
/// 全局内置前置定期测活默认间隔（秒）
pub const DEFAULT_MIHOMO_HOP_HEALTH_CHECK_INTERVAL_SECS: u64 = 30;
/// 当前二开构建号（格式 `YYYYMMDD-NN`，用于同 semver 下的增量二开发布精准比对）
pub const APP_BUILD_ID: &str = "20261217-01";
/// 内嵌 Mihomo 为已启用节点分配的内部 SOCKS5 listener 端口段（供现有 :109XX 桥接接入）
pub const MIHOMO_LISTENER_PORT_MIN: u16 = 11900;
pub const MIHOMO_LISTENER_PORT_MAX: u16 = 11999;
/// 标识由内嵌 Mihomo 订阅生成的 ProxyNode.source 前缀（格式：`mihomo:<sub_id>:<node_name>`）
pub const MIHOMO_SOURCE_PREFIX: &str = "mihomo:";
/// 手动覆盖 `dialer-proxy` 为强制直连（清除订阅自带链式前置）的哨兵值
pub const MIHOMO_DIALER_DIRECT_SENTINEL: &str = "__DIRECT__";

/// Gemini Bridge 公网接入隧道模式：
/// - `CloudflareQuick`：免费零配置临时隧道（每次重启随机 `*.trycloudflare.com`）；
/// - `CloudflareNamed`：零 VPS 固定域名（用户自备 CF 域名与 Tunnel Token）；
/// - `CustomReverseProxy`：自定义反代 / 自建固定域名（完全脱离 `cloudflared`，运行 `gemini-bridge serve --origin`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum GeminiBridgeTunnelMode {
    #[default]
    CloudflareQuick,
    CloudflareNamed,
    CustomReverseProxy,
}

impl GeminiBridgeTunnelMode {
    pub fn short_label(self) -> &'static str {
        match self {
            Self::CloudflareQuick => "CF 临时隧道",
            Self::CloudflareNamed => "CF 固定域名",
            Self::CustomReverseProxy => "自定义反代",
        }
    }

    pub fn requires_cloudflared(self) -> bool {
        !matches!(self, Self::CustomReverseProxy)
    }
}

/// 代理桥接工作模式：独立托管（10900-10999 双协议）或直连复用本机已有外部桥接端口（108XX）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum BridgeMode {
    /// agy-route 内置 Rust 双协议桥接（独立监听 10900-10999，经前置 hop 转发远端，实时记录流量与命中域名）
    #[default]
    Managed,
    /// 直连复用本机已在运行的外部代理桥接端口（如 108XX）
    External,
}

impl BridgeMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Managed => "managed",
            Self::External => "external",
        }
    }

    pub fn from_str_loose(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "external" | "reuse" | "browser" => Self::External,
            _ => Self::Managed,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Managed => "内置双协议托管",
            Self::External => "复用已有 108XX",
        }
    }
}

/// 上游代理节点与对应的本地固定桥接端口。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProxyNode {
    pub id: String,
    pub name: String,
    /// 内置托管时的本地桥接监听端口（默认分配在 10900-10999）
    pub local_port: u16,
    /// 上游代理地址，如 socks5://user:pass@host:port 或 http://user:pass@host:port
    pub upstream_url: String,
    /// 可选前置本机跳板（默认 127.0.0.1:10808，置空则直连上游）
    #[serde(default)]
    pub local_hop: Option<String>,
    /// 纯 IPv6 上游模式：在本地解析 AAAA 记录后向远端发 IPv6 字面量
    #[serde(default)]
    pub prefer_ipv6_local_dns: bool,
    #[serde(default)]
    pub nature: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 桥接模式：内置 109XX 托管 或 复用外部 108XX 端口
    #[serde(default)]
    pub bridge_mode: BridgeMode,
    /// 关联的外部本地桥接端口（来自外部 `registry.json` 或 `relays.json`，如 10812）
    #[serde(default)]
    pub external_port: Option<u16>,
    /// 出口国家代码（如 US / DE / GB / ES / SG / TW）
    #[serde(default)]
    pub country_code: Option<String>,
    /// 运营商 / ASN 名称（如 AT&T Enterprises, LLC）
    #[serde(default)]
    pub isp: Option<String>,
    /// 可选外部中继地址（不对外 JSON 暴露）
    #[serde(default, skip_serializing)]
    pub external_relay: Option<String>,
    /// 节点来源：browser_registry / relays_json / manual
    #[serde(default = "default_source_manual")]
    pub source: String,
    /// 最近探测结果
    #[serde(default)]
    pub last_egress_ip: Option<String>,
    #[serde(default)]
    pub last_latency_ms: Option<u64>,
    /// None = 未检测，Some(true) = 已送中 (302 -> google.com.hk)，Some(false) = 未送中
    #[serde(default)]
    pub hk_redirected: Option<bool>,
    #[serde(default)]
    pub last_checked_at: Option<i64>,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub notes: String,
}

fn default_true() -> bool {
    true
}

fn default_source_manual() -> String {
    "manual".to_string()
}

fn default_browser_registry_path() -> String {
    DEFAULT_BROWSER_REGISTRY_PATH.to_string()
}

impl ProxyNode {
    /// 当前实际供客户端与探测流量使用的本地监听端口。
    pub fn effective_port(&self) -> u16 {
        match self.bridge_mode {
            BridgeMode::External => self.external_port.unwrap_or(self.local_port),
            BridgeMode::Managed => self.local_port,
        }
    }

    pub fn local_http_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.effective_port())
    }

    pub fn local_socks5h_url(&self) -> String {
        format!("socks5h://127.0.0.1:{}", self.effective_port())
    }

    /// 脱敏后的上游入口地址（隐藏账号密码，仅展示 scheme://host:port），供 UI 拓扑链路安全展示。
    pub fn masked_upstream(&self) -> String {
        let raw = self.upstream_url.trim();
        if let Ok(u) = url::Url::parse(raw) {
            if let Some(host) = u.host_str() {
                return match u.port() {
                    Some(p) => format!("{}://{host}:{p}", u.scheme()),
                    None => format!("{}://{host}", u.scheme()),
                };
            }
        }
        // 兼容 host:port:user:pass
        let parts: Vec<&str> = raw.split(':').collect();
        if parts.len() == 4 && parts[1].parse::<u16>().is_ok() {
            return format!("socks5://{}:{}", parts[0], parts[1]);
        }
        raw.to_string()
    }

    pub fn dns_mode_label(&self) -> &'static str {
        if self.prefer_ipv6_local_dns {
            "v6 本地 AAAA"
        } else {
            "远端 DNS 透传"
        }
    }

    /// 构造绑定到内嵌 Mihomo 订阅节点的标准 `source` 标识。
    pub fn make_mihomo_source(sub_id: &str, node_name: &str) -> String {
        format!("{MIHOMO_SOURCE_PREFIX}{sub_id}:{node_name}")
    }

    /// 是否为内嵌 Mihomo 订阅生成的受管代理节点。
    pub fn is_mihomo(&self) -> bool {
        self.source.starts_with(MIHOMO_SOURCE_PREFIX)
    }

    /// 解析内嵌 Mihomo 节点来源，返回 `(sub_id, node_name)`。
    pub fn mihomo_ref(&self) -> Option<(&str, &str)> {
        let rest = self.source.strip_prefix(MIHOMO_SOURCE_PREFIX)?;
        let (sub_id, node_name) = rest.split_once(':')?;
        if sub_id.is_empty() || node_name.is_empty() {
            return None;
        }
        Some((sub_id, node_name))
    }

    /// 若为内嵌 Mihomo 节点，从 `upstream_url`（如 `socks5://127.0.0.1:11900`）提取其内部 listener 端口。
    pub fn mihomo_listener_port(&self) -> Option<u16> {
        if !self.is_mihomo() {
            return None;
        }
        let u = url::Url::parse(self.upstream_url.trim()).ok()?;
        let host = u.host_str()?.to_ascii_lowercase();
        if matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1") {
            u.port()
        } else {
            None
        }
    }
}

/// 本机前置跳板（默认 xray 127.0.0.1:10808）的实时存活状态。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct HopStatus {
    pub addr: String,
    pub online: bool,
    pub latency_ms: Option<u64>,
    pub checked_at: i64,
}

/// 自动探测到的外部浏览器 `registry.json` 桥接台账摘要。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct BrowserRegistrySummary {
    pub registry_path: String,
    pub exists: bool,
    pub total_nodes: usize,
    pub active_108xx_ports: usize,
    pub detected_at: i64,
}

/// `agyr` 终端命令启动器与用户 `PATH` 托管状态。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CliShimStatus {
    pub installed: bool,
    pub override_agy: bool,
    pub shims_dir: String,
    pub generated_commands: Vec<String>,
    /// 若检测到本机 PowerShell Profile 残留旧版 `10808` `function agy`，记录文件路径供一键清理
    pub legacy_ps_profile_conflict: Option<String>,
}

/// 隔离浏览器内核探测状态。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CamoufoxStatus {
    pub available: bool,
    pub executable: Option<String>,
    pub version: Option<String>,
    pub profiles_dir: String,
}

/// 代理出口探测结果。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProbeResult {
    pub proxy_id: String,
    pub local_port: u16,
    pub ok: bool,
    pub egress_ip: Option<String>,
    pub latency_ms: Option<u64>,
    /// true = searchdomaincheck 302 跳转 google.com.hk（实锤送中）
    pub hk_redirected: Option<bool>,
    pub google_oauth_ok: bool,
    /// 同端口 SOCKS5 协议二次校验结果
    #[serde(default)]
    pub socks5_ok: Option<bool>,
    pub detail: String,
    pub checked_at: i64,
}

/// 账号关联的 OAuth Token 凭据。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct OAuthToken {
    pub access_token: String,
    pub refresh_token: String,
    /// Unix 秒级过期时间戳
    pub expiry_timestamp: i64,
    #[serde(default)]
    pub id_token: Option<String>,
    #[serde(default)]
    pub project_id: Option<String>,
    /// antigravity_enterprise（标准个人）或 antigravity_gcp（企业/Vertex）
    #[serde(default)]
    pub oauth_client_key: Option<String>,
}

/// 双层设备指纹：同时覆盖桌面端/IDE (`storage.json` + `state.vscdb` + `machineid` + `~/.gemini/antigravity/installation_id`) 与 `agy` CLI (`installation_id`)。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeviceProfile {
    pub machine_id: String,
    pub mac_machine_id: String,
    pub dev_device_id: String,
    pub sqm_id: String,
    /// `~/.gemini/antigravity-cli/installation_id`（36 字节标准 UUID）
    pub agy_installation_id: String,
    /// `~/.gemini/antigravity/installation_id`（Antigravity 2.x 独立桌面端 36 字节标准 UUID）
    #[serde(default)]
    pub hub_installation_id: Option<String>,
}

impl DeviceProfile {
    pub fn generate() -> Self {
        use rand::Rng;
        let mut rng = rand::thread_rng();
        let hex64 = |r: &mut rand::rngs::ThreadRng| -> String {
            let mut s = String::with_capacity(64);
            for _ in 0..32 {
                let b: u8 = r.r#gen();
                s.push_str(&format!("{b:02x}"));
            }
            s
        };
        let sqm_uuid = uuid::Uuid::new_v4().to_string().to_uppercase();
        Self {
            machine_id: hex64(&mut rng),
            mac_machine_id: hex64(&mut rng),
            dev_device_id: uuid::Uuid::new_v4().to_string(),
            sqm_id: format!("{{{sqm_uuid}}}"),
            agy_installation_id: uuid::Uuid::new_v4().to_string(),
            hub_installation_id: Some(uuid::Uuid::new_v4().to_string()),
        }
    }

    /// Antigravity 2.x 独立桌面端 `~/.gemini/antigravity/installation_id`（兼容旧记录回退 `dev_device_id`）。
    pub fn effective_hub_installation_id(&self) -> &str {
        self.hub_installation_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.dev_device_id)
    }

    /// `%APPDATA%\Antigravity\machineid`（36 字节标准 UUID）。
    pub fn effective_machine_uuid(&self) -> &str {
        &self.dev_device_id
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct QuotaBucket {
    pub bucket_id: String,
    pub window: String,
    pub remaining_fraction: f64,
    pub reset_time: String,
    #[serde(default)]
    pub display_name: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct QuotaGroup {
    pub display_name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub buckets: Vec<QuotaBucket>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ModelQuota {
    pub name: String,
    pub percentage: i32,
    pub reset_time: String,
    #[serde(default)]
    pub display_name: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct QuotaSnapshot {
    #[serde(default)]
    pub subscription_tier: Option<String>,
    #[serde(default)]
    pub raw_tier: Option<String>,
    #[serde(default)]
    pub is_forbidden: bool,
    #[serde(default)]
    pub forbidden_reason: Option<String>,
    #[serde(default)]
    pub validation_required: bool,
    #[serde(default)]
    pub validation_url: Option<String>,
    /// Antigravity 2.37+ 个人层（free-tier）在 loadCodeAssist 中落入 ineligibleTiers，切 IDE 会卡登录页
    #[serde(default)]
    pub ide_ineligible: bool,
    /// Google loadCodeAssist / quota 错误码（如 VALIDATION_REQUIRED / UNSUPPORTED_LOCATION）
    #[serde(default)]
    pub ineligible_reason_code: Option<String>,
    /// Google 返回的不可用原因说明
    #[serde(default)]
    pub ineligible_reason_message: Option<String>,
    #[serde(default)]
    pub models: Vec<ModelQuota>,
    #[serde(default)]
    pub quota_groups: Vec<QuotaGroup>,
    #[serde(default)]
    pub fetched_at: i64,
    /// 可选单号验封探针结果：None=未探针, Some("ok")=NotBanned, Some("banned")=TOS封禁, Some("unknown")=未知
    #[serde(default)]
    pub ban_probe_status: Option<String>,
    #[serde(default)]
    pub ban_probe_at: Option<i64>,
}

impl QuotaSnapshot {
    /// 是否已被数据面或错误码确认为账号级 TOS 永久封禁。
    pub fn is_banned(&self) -> bool {
        if self.ban_probe_status.as_deref() == Some("banned") {
            return true;
        }
        if let Some(code) = self.ineligible_reason_code.as_deref() {
            let upper = code.trim().to_ascii_uppercase();
            if matches!(
                upper.as_str(),
                "TOS_VIOLATION"
                    | "TERMS_OF_SERVICE_VIOLATION"
                    | "POLICY_VIOLATION"
                    | "ABUSE_DETECTED"
                    | "ACCOUNT_SUSPENDED"
                    | "ACCOUNT_BANNED"
                    | "USER_DISABLED"
                    | "ACCOUNT_DISABLED"
                    | "BANNED"
            ) {
                return true;
            }
        }
        if let Some(raw) = self.forbidden_reason.as_deref() {
            if crate::core::quota::classify_ban_403(raw).is_some() {
                return true;
            }
        }
        false
    }

    /// 是否因 OAuth `invalid_grant`（Refresh Token 过期或被撤销）导致授权失效。
    pub fn is_auth_expired(&self) -> bool {
        self.ineligible_reason_code
            .as_deref()
            .map(str::trim)
            .is_some_and(|c| c.eq_ignore_ascii_case("AUTH_EXPIRED"))
    }

    /// 清除由 `invalid_grant` 写入的「授权失效」标记（重新授权或导入新 Token 成功后调用）。
    pub fn clear_auth_expired(&mut self) {
        if self.is_auth_expired() {
            self.ineligible_reason_code = None;
            self.ineligible_reason_message = None;
        }
    }

    /// 是否存在会阻断 IDE 正常使用或触发 403/验证/授权失效的异常状态。
    pub fn has_ide_issue(&self) -> bool {
        self.is_banned()
            || self.is_auth_expired()
            || self.is_forbidden
            || self.validation_required
            || self.ide_ineligible
    }

    /// 是否因 Google 账号地区关联不支持（送中 / UNSUPPORTED_LOCATION）受限。
    pub fn is_location_restricted(&self) -> bool {
        if self.is_banned() {
            return false;
        }
        if let Some(code) = self.ineligible_reason_code.as_deref() {
            let upper = code.trim().to_ascii_uppercase();
            if matches!(
                upper.as_str(),
                "UNSUPPORTED_LOCATION"
                    | "REGION_NOT_SUPPORTED"
                    | "LOCATION_NOT_SUPPORTED"
                    | "COUNTRY_NOT_SUPPORTED"
                    | "GEO_RESTRICTED"
            ) {
                return true;
            }
        }
        for raw in [
            self.ineligible_reason_message.as_deref(),
            self.forbidden_reason.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            let lower = raw.to_ascii_lowercase();
            if lower.contains("not currently available in your location")
                || lower.contains("not available in your country")
                || lower.contains("not available in your region")
                || lower.contains("unsupported_location")
            {
                return true;
            }
        }
        false
    }

    /// 是否需要完成 Google 账号验证挑战（排除已确认 TOS 永久封禁）。
    pub fn is_validation_required(&self) -> bool {
        if self.is_banned() {
            return false;
        }
        if self.validation_required {
            return true;
        }
        self.ineligible_reason_code
            .as_deref()
            .is_some_and(|c| c.trim().eq_ignore_ascii_case("VALIDATION_REQUIRED"))
    }

    /// 是否为 Workspace / 教育 / 组织管理员受限账号（改区无效）。
    pub fn is_org_restricted(&self) -> bool {
        if self.is_banned() {
            return false;
        }
        self.ineligible_reason_code.as_deref().is_some_and(|code| {
            matches!(
                code.trim().to_ascii_uppercase().as_str(),
                "RESTRICTED_BY_ADMIN"
                    | "WORKSPACE_NOT_SUPPORTED"
                    | "INELIGIBLE_ACCOUNT_TYPE"
                    | "ENTERPRISE_ACCOUNT_NOT_SUPPORTED"
                    | "ADMIN_DISABLED"
                    | "ORGANIZATION_RESTRICTED"
            )
        })
    }

    /// 供卡片徽章与 CLI 列表使用的简短异常标签（严格遵循 `banned > location > validation > org` 优先级）。
    pub fn short_issue_badge(&self) -> Option<&'static str> {
        if self.is_banned() {
            Some("TOS封禁")
        } else if self.is_auth_expired() {
            Some("授权失效")
        } else if self.is_location_restricted() {
            Some("地区受限")
        } else if self.is_validation_required() {
            Some("需验证")
        } else if self.is_org_restricted() {
            Some("组织受限")
        } else if self.ide_ineligible {
            Some("IDE不可用")
        } else if self.is_forbidden {
            Some("403/受限")
        } else {
            None
        }
    }

    /// 供详情抽屉、日志与切号报错使用的可读异常摘要。
    pub fn issue_summary(&self) -> Option<String> {
        if !self.has_ide_issue() {
            return None;
        }
        if self.is_auth_expired() {
            return Some(
                self.ineligible_reason_message
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("OAuth Token 已过期或被撤销 (invalid_grant)，请点击「重新授权」恢复")
                    .to_string(),
            );
        }
        if self.is_banned() {
            if let Some(raw) = self.forbidden_reason.as_deref() {
                if let Some(info) = crate::core::quota::classify_ban_403(raw) {
                    return Some(format!("{}: {}", info.code, info.message));
                }
            }
        }
        let code = self
            .ineligible_reason_code
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let msg = self
            .ineligible_reason_message
            .as_deref()
            .or(self.forbidden_reason.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.lines().next().unwrap_or(s).trim());

        match (code, msg) {
            (Some(c), Some(m)) => Some(format!("{c}: {m}")),
            (Some(c), None) => Some(c.to_string()),
            (None, Some(m)) => Some(m.chars().take(140).collect()),
            (None, None) => self.short_issue_badge().map(ToOwned::to_owned),
        }
    }
}

/// 受管 Antigravity 账号实体。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AccountRecord {
    pub id: String,
    pub email: String,
    #[serde(default)]
    pub name: Option<String>,
    pub token: OAuthToken,
    /// 绑定的专属出口节点 ID
    #[serde(default)]
    pub bound_proxy_id: Option<String>,
    /// 绑定的隔离浏览器 Profile 目录绝对路径（Camoufox）
    #[serde(default)]
    pub browser_profile_dir: Option<String>,
    pub device_profile: DeviceProfile,
    #[serde(default)]
    pub quota: Option<QuotaSnapshot>,
    #[serde(default)]
    pub disabled: bool,
    #[serde(default)]
    pub disabled_reason: Option<String>,
    pub created_at: i64,
    #[serde(default)]
    pub last_used_at: Option<i64>,
    #[serde(default)]
    pub notes: String,
    /// 终端快捷命令短别名（如 `a`、`1`、`work` -> 自动生成 `agyr-a` / 可选 `agy-a`）
    #[serde(default)]
    pub cli_alias: String,
    /// 是否已收藏（星标常用主力账号，便于在验证/异常后快速定位）
    #[serde(default)]
    pub starred: bool,
}

impl AccountRecord {
    pub fn tier_label(&self) -> &str {
        self.quota
            .as_ref()
            .and_then(|q| q.subscription_tier.as_deref())
            .unwrap_or("UNKNOWN")
    }

    /// 优先返回用户设定的短别名，其次返回邮箱前缀（用于紧凑徽章/自动切换提示）。
    pub fn short_label(&self) -> String {
        let a = self.cli_alias.trim();
        if !a.is_empty() {
            return a.to_string();
        }
        self.email
            .split('@')
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.email)
            .to_string()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SwitchEvent {
    pub id: i64,
    pub account_id: String,
    pub email: String,
    pub target: String,
    pub proxy_id: Option<String>,
    pub local_port: Option<u16>,
    pub success: bool,
    pub message: String,
    pub created_at: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SwitchTarget {
    Agy,
    Classic,
    Ide,
}

impl SwitchTarget {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Agy => "agy",
            Self::Classic => "classic",
            Self::Ide => "ide",
        }
    }

    pub fn from_str_loose(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "classic" | "app" | "desktop" => Self::Classic,
            "ide" => Self::Ide,
            _ => Self::Agy,
        }
    }
}

fn default_ide_router_port() -> u16 {
    DEFAULT_IDE_ROUTER_PORT
}

fn default_auto_switch_group() -> String {
    "any".to_string()
}

fn default_auto_switch_cooldown_secs() -> u64 {
    DEFAULT_AUTO_SWITCH_COOLDOWN_SECS
}

fn default_auto_switch_min_pct() -> i32 {
    DEFAULT_AUTO_SWITCH_MIN_PCT
}

fn default_auto_switch_trigger_pct() -> i32 {
    DEFAULT_AUTO_SWITCH_TRIGGER_PCT
}

fn default_auto_switch_mode() -> String {
    DEFAULT_AUTO_SWITCH_MODE.to_string()
}

fn default_auto_switch_idle_grace_secs() -> u64 {
    DEFAULT_AUTO_SWITCH_IDLE_GRACE_SECS
}

fn default_mcp_expose_mode() -> String {
    DEFAULT_MCP_EXPOSE_MODE.to_string()
}

fn default_mcp_quota_floor_pct() -> i32 {
    DEFAULT_MCP_QUOTA_FLOOR_PCT
}

fn default_acp_expose_mode() -> String {
    DEFAULT_ACP_EXPOSE_MODE.to_string()
}

fn default_acp_quota_floor_pct() -> i32 {
    DEFAULT_ACP_QUOTA_FLOOR_PCT
}

fn default_acp_strategy() -> String {
    DEFAULT_ACP_STRATEGY.to_string()
}

fn default_acp_default_account() -> String {
    DEFAULT_ACP_DEFAULT_ACCOUNT.to_string()
}

fn default_quota_auto_refresh_interval_mins() -> u64 {
    DEFAULT_QUOTA_AUTO_REFRESH_INTERVAL_MINS
}

fn default_quota_auto_refresh_scope() -> String {
    DEFAULT_QUOTA_AUTO_REFRESH_SCOPE.to_string()
}

fn default_ide_route_mode() -> String {
    DEFAULT_IDE_ROUTE_MODE.to_string()
}

fn default_ide_split_fallback() -> String {
    DEFAULT_IDE_SPLIT_FALLBACK.to_string()
}

fn default_gemini_bridge_port() -> u16 {
    DEFAULT_GEMINI_BRIDGE_PORT
}

fn default_gemini_bridge_approval_wait_secs() -> u32 {
    DEFAULT_GEMINI_BRIDGE_APPROVAL_WAIT_SECS
}

fn default_update_feed_url() -> String {
    DEFAULT_UPDATE_FEED_URL.to_string()
}

fn default_proxy_kernel_engine() -> String {
    "singbox".to_string()
}

fn default_mihomo_hop_health_check_interval_secs() -> u64 {
    DEFAULT_MIHOMO_HOP_HEALTH_CHECK_INTERVAL_SECS
}

fn default_gemini_bridge_ssh_port() -> u16 {
    DEFAULT_GEMINI_BRIDGE_SSH_PORT
}

fn default_gemini_bridge_ssh_remote_port() -> u16 {
    DEFAULT_GEMINI_BRIDGE_SSH_REMOTE_PORT
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AppSettings {
    /// 默认本地前置跳板（如 127.0.0.1:10808）
    pub default_local_hop: String,
    /// 可选外部浏览器桥接台账 `registry.json` 路径（用于一键导入已有节点与 108XX 端口）
    #[serde(default = "default_browser_registry_path")]
    pub browser_registry_path: String,
    /// 官方 Hub User-Agent 版本号（用于控制面额度查询）
    pub hub_version: String,
    pub hub_cl: String,
    /// 客户端路径覆盖（空则自动按优先顺序探测新版）
    #[serde(default)]
    pub agy_executable: String,
    #[serde(default)]
    pub antigravity_classic_executable: String,
    #[serde(default)]
    pub antigravity_ide_executable: String,
    /// Camoufox 隔离浏览器可执行文件路径覆盖（空则自动探测 `%LOCALAPPDATA%\camoufox\...`）
    #[serde(default)]
    pub camoufox_executable: String,
    /// 新建隔离浏览器 Profile 的默认父目录（空则默认 `<data_dir>/browser-profiles`）
    #[serde(default)]
    pub browser_profiles_dir: String,
    /// 默认 `agy` 终端启动工作目录
    #[serde(default)]
    pub default_workspace_dir: String,
    /// 切换 `agy` 时是否同步写入 `~/.gemini/antigravity-cli/antigravity-oauth-token`
    #[serde(default)]
    pub sync_agy_file_fallback: bool,
    /// 安装 `agyr` 终端命令时，是否同时将原命令 `agy`（及 `agy-<别名>`）托管指向 `agyr`
    #[serde(default)]
    pub cli_override_agy: bool,
    /// 关闭主窗口行为："tray" 或 "exit"
    pub close_action: String,
    /// 界面主题："light" 或 "dark"
    pub theme: String,
    /// 一键遮蔽账号隐私模式（开启后桌面端全界面自动脱敏账号邮箱、头像、备注及日志内嵌邮箱）
    #[serde(default)]
    pub privacy_mask_accounts: bool,
    /// 切换冷却提示阈值（分钟）
    pub switch_cooldown_minutes: u32,
    /// 本地回环控制端口（单实例唤醒 + CLI 协同）
    pub control_port: u16,
    /// 是否启用账号专属代理出口（默认 true；关闭后清理并停用 :109XX 账号节点桥接，所有流量改为走前置代理及现存出站分流设置）
    #[serde(default = "default_true")]
    pub proxy_egress_enabled: bool,
    /// IDE 专属免 TUN 动态路由监听端口（默认 18921，随当前激活账号原子切换出口，Fail-Closed）
    #[serde(default = "default_ide_router_port")]
    pub ide_router_port: u16,
    /// 为 Antigravity `language_server` 注入 `GODEBUG=http2client=0`（规避代理下 HTTP/2 流式 EOF 断流）
    #[serde(default = "default_true")]
    pub ide_force_http1: bool,
    /// 是否开启 IDE 额度耗尽自动换号守护（通过本地 DevToolsActivePort 只读监测，零外网刷号）
    #[serde(default)]
    pub auto_switch_enabled: bool,
    /// 耗尽自动换号触发的配额分组："any" | "active" | "gemini" | "claude"
    #[serde(default = "default_auto_switch_group")]
    pub auto_switch_quota_group: String,
    /// 自动换号防抖冷却秒数（默认 120s）
    #[serde(default = "default_auto_switch_cooldown_secs")]
    pub auto_switch_cooldown_secs: u64,
    /// 候选账号最低可用剩余百分比（默认 5%）
    #[serde(default = "default_auto_switch_min_pct")]
    pub auto_switch_min_pct: i32,
    /// 自动换号触发阈值百分比（0~50%，0 表示彻底耗尽，例如 10 表示剩余 <= 10% 时进入接力）
    #[serde(default = "default_auto_switch_trigger_pct")]
    pub auto_switch_trigger_pct: i32,
    /// 自动换号执行模式："auto"（空闲后 5 秒可取消倒计时自动切）| "notify"（仅提醒不自动重启）
    #[serde(default = "default_auto_switch_mode")]
    pub auto_switch_mode: String,
    /// 常用账号编排队列（按优先级有序排列的 account_id 列表）
    #[serde(default)]
    pub auto_switch_order: Vec<String>,
    /// 编排队列全不可用时，是否回退至账号池按智能评分挑选其他健康号（默认 true）
    #[serde(default = "default_true")]
    pub auto_switch_fallback_pool: bool,
    /// 全部 Agent 任务停止后的连续空闲缓冲秒数（默认 5s，防工具调用间隙误判）
    #[serde(default = "default_auto_switch_idle_grace_secs")]
    pub auto_switch_idle_grace_secs: u64,
    /// MCP 账号暴露范围："all"（全部健康账号）| "selected"（仅暴露下方白名单勾选的账号）
    #[serde(default = "default_mcp_expose_mode")]
    pub mcp_expose_mode: String,
    /// 允许暴露给 MCP 调度的账号 ID 白名单（仅在 mcp_expose_mode == "selected" 时生效）
    #[serde(default)]
    pub mcp_allowed_accounts: Vec<String>,
    /// MCP 额度保护止损线（0~80%，0 表示关闭；账号任一有效配额桶 <= 此百分比时拒绝 MCP 派发）
    #[serde(default = "default_mcp_quota_floor_pct")]
    pub mcp_quota_floor_pct: i32,
    /// 是否允许 MCP 调用方申请写入/自动执行模式（关闭则全局锁死只读 plan 模式）
    #[serde(default = "default_true")]
    pub mcp_allow_write_mode: bool,
    /// ACP 聚合服务总开关（关闭后 agy-route-cli acp 拒绝新会话）
    #[serde(default = "default_true")]
    pub acp_enabled: bool,
    /// ACP 聚合路由账号暴露范围（历史兼容字段，已统一跟随全局账号编排）
    #[serde(default = "default_acp_expose_mode")]
    pub acp_expose_mode: String,
    /// 允许暴露给 ACP 聚合路由的账号 ID 白名单（仅在 acp_expose_mode == "selected" 时生效）
    #[serde(default)]
    pub acp_allowed_accounts: Vec<String>,
    /// ACP 额度保护止损线（0~80%，0 表示关闭；账号有效配额低于等于此阈值时自动避开）
    #[serde(default = "default_acp_quota_floor_pct")]
    pub acp_quota_floor_pct: i32,
    /// ACP 多会话调度策略："sequential"（顺位吃满主力号，耗尽自动无缝切下一个，省周限省内存）| "spread"（优先空闲号并发分摊）
    #[serde(default = "default_acp_strategy")]
    pub acp_strategy: String,
    /// 同会话内遇到 429 / 额度耗尽时，是否自动静默热切到顺位下一个满血号并接力上下文（默认 true）
    #[serde(default = "default_true")]
    pub acp_auto_failover: bool,
    /// ACP 默认选号目标："auto"（自动选号池）| "active"（跟随当前激活号）| 指定账号短别名/邮箱
    #[serde(default = "default_acp_default_account")]
    pub acp_default_account: String,
    /// 是否默认向底层 `agy acp` 透传 `--dangerously-skip-permissions`（默认 false，交由客户端审批）
    #[serde(default)]
    pub acp_dangerously_skip_permissions: bool,
    /// 是否启用原生 IDE 悬浮条（纯 Rust CDP 直注，零 Node 依赖）
    #[serde(default = "default_true")]
    pub ide_enhance_enabled: bool,
    /// 原生前端增强：启用 Antigravity 界面中文汉化（关闭可瞬间还原英文）
    #[serde(default = "default_true")]
    pub ide_i18n_enabled: bool,
    /// 原生前端增强：启用紧凑美化排版与毛玻璃滚动条样式
    #[serde(default = "default_true")]
    pub ide_compact_enabled: bool,
    /// 后台定时巡检账号状态（按各自绑定出口错峰串行检测订阅等级、验证态与额度）
    #[serde(default = "default_true")]
    pub quota_auto_refresh_enabled: bool,
    /// 定时巡检周期（分钟，默认 120 分钟）
    #[serde(default = "default_quota_auto_refresh_interval_mins")]
    pub quota_auto_refresh_interval_mins: u64,
    /// 定时巡检范围："non_banned"（全部已绑非封禁，含待验证）| "healthy"（仅健康）| "paid"（仅 Ultra/Pro）
    #[serde(default = "default_quota_auto_refresh_scope")]
    pub quota_auto_refresh_scope: String,
    /// IDE 动态路由 (:18921) 出站模式："split"（Google 生态走账号代理，其余分流）| "global"（全局走账号代理）
    #[serde(default = "default_ide_route_mode")]
    pub ide_route_mode: String,
    /// 分流模式下非 Google 流量去向："auto"（优先前置跳板，无跳板直连）| "direct"（一律本机直连）
    #[serde(default = "default_ide_split_fallback")]
    pub ide_split_fallback: String,
    /// 分流模式自定义：额外强制走当前账号代理的域名（逗号或换行分隔）
    #[serde(default)]
    pub ide_split_extra_account_domains: String,
    /// 分流模式自定义：显式强制走本机前置代理的域名（逗号或换行分隔，即使默认兜底为直连也生效）
    #[serde(default)]
    pub ide_split_hop_domains: String,
    /// 分流模式自定义：显式强制本机直连的域名（逗号或换行分隔，即使默认兜底为前置代理也直连）
    #[serde(default)]
    pub ide_split_direct_domains: String,
    /// 历史兼容字段：旧版单桶放行列表（新版本优先使用 hop_domains / direct_domains）
    #[serde(default)]
    pub ide_split_bypass_domains: String,
    /// 首次启动初始化向导是否已完成（老用户有存量账号/代理时自动静默置 true）
    #[serde(default)]
    pub onboarding_completed: bool,
    /// Gemini Bridge 本地 MCP 服务监听端口（默认 47645，与官方 Native Host 默认状态对齐）
    #[serde(default = "default_gemini_bridge_port")]
    pub gemini_bridge_port: u16,
    /// Gemini Bridge 快速审批同轮等待秒数（0~45 秒，默认 30 秒）
    #[serde(default = "default_gemini_bridge_approval_wait_secs")]
    pub gemini_bridge_approval_wait_secs: u32,
    /// 启动隔离 Camoufox 浏览器时是否自动挂载本机已就绪的 Gemini Bridge Firefox 扩展
    #[serde(default = "default_true")]
    pub gemini_bridge_auto_inject_addon: bool,
    /// 启动 cloudflared 隧道时是否复用本地代理出站（默认关闭直连 Cloudflare Edge，直连受阻时可开启）
    #[serde(default)]
    pub gemini_bridge_use_proxy_for_tunnel: bool,
    /// Gemini Bridge 公网接入隧道模式（CF 临时 / CF 固定域名 / 自定义反代）
    #[serde(default)]
    pub gemini_bridge_tunnel_mode: GeminiBridgeTunnelMode,
    /// 可选 Cloudflare Named Tunnel 固定公网 HTTPS Origin（如 https://bridge.example.com）
    #[serde(default)]
    pub gemini_bridge_named_origin: String,
    /// 可选 Cloudflare Named Tunnel Token（仅本机保存，不在日志或 UI 明文回显）
    #[serde(default)]
    pub gemini_bridge_tunnel_token: String,
    /// 可选自定义内嵌 Mihomo (Clash Meta) 内核路径；留空自动查找同目录或 `<data_dir>/mihomo/`
    #[serde(default)]
    pub mihomo_executable: String,
    /// 内嵌代理内核引擎：`"singbox"`（默认）或 `"mihomo"`（一键热切换，共用同一份订阅）
    #[serde(default = "default_proxy_kernel_engine")]
    pub proxy_kernel_engine: String,
    /// 可选自定义内嵌 sing-box 内核路径；留空自动查找同目录或 `<data_dir>/singbox/`
    #[serde(default)]
    pub singbox_executable: String,
    /// 内嵌内核选作「内置前置跳板」(:11899) 的订阅 ID（空表示未配置）
    #[serde(default)]
    pub mihomo_hop_sub_id: String,
    /// 内嵌内核选作「内置前置跳板」(:11899) 的节点名称（空表示未配置）
    #[serde(default)]
    pub mihomo_hop_node_name: String,
    /// 前置跳板离线自动接管（检测到外部本机代理如 Clash 7890 退出后，自动切入内置前置或直连，防止反重力断网重启）
    #[serde(default = "default_true")]
    pub auto_hop_failover: bool,
    /// 内置全局前置 (:11899) 自动测活开关（主节点失活自动切其他已加为账号出口的节点，主节点恢复后自动切回）
    #[serde(default = "default_true")]
    pub mihomo_hop_health_check_enabled: bool,
    /// 内置全局前置测活间隔秒数（默认 30s，范围 10..=300）
    #[serde(default = "default_mihomo_hop_health_check_interval_secs")]
    pub mihomo_hop_health_check_interval_secs: u64,
    /// 启动后静默联网检查新版本（延迟 15 秒，不阻塞冷启动）
    #[serde(default = "default_true")]
    pub auto_check_update: bool,
    /// 软件更新源 URL（支持 GitHub Releases API 或任意自建静态服务器 `latest.json`）
    #[serde(default = "default_update_feed_url")]
    pub update_feed_url: String,
    /// GitHub 下载镜像策略：`""`/`"auto"`=默认原站直连、过慢或失败自动切镜像；`"direct"`=仅原站；或填自定义镜像前缀（如 `https://ghfast.top/`）
    #[serde(default)]
    pub github_download_mirror: String,
    /// 自定义反代 / 自建固定公网 HTTPS Origin（如 https://mcp.example.com，完全脱离 cloudflared）
    #[serde(default)]
    pub gemini_bridge_custom_origin: String,
    /// 自定义反代模式下，是否由本机托管一条纯客户端 `ssh -N -R` 反向转发隧道（绝不修改远端 VPS 文件）
    #[serde(default)]
    pub gemini_bridge_ssh_tunnel_enabled: bool,
    /// 本机 SSH 反向隧道目标（支持 ~/.ssh/config 别名或 user@host）
    #[serde(default)]
    pub gemini_bridge_ssh_target: String,
    /// 本机 SSH 反向隧道端口（默认 22）
    #[serde(default = "default_gemini_bridge_ssh_port")]
    pub gemini_bridge_ssh_port: u16,
    /// 远端 VPS 回环转发监听端口（默认 14764，仅绑定 127.0.0.1，供 VPS Caddy/Nginx 反代）
    #[serde(default = "default_gemini_bridge_ssh_remote_port")]
    pub gemini_bridge_ssh_remote_port: u16,
    /// 可选 SSH 私钥路径（留空则自动复用系统默认私钥或 ~/.ssh/config）
    #[serde(default)]
    pub gemini_bridge_ssh_identity_file: String,
    #[serde(default)]
    pub extra: HashMap<String, String>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            default_local_hop: DEFAULT_LOCAL_HOP.to_string(),
            browser_registry_path: DEFAULT_BROWSER_REGISTRY_PATH.to_string(),
            hub_version: DEFAULT_HUB_VERSION.to_string(),
            hub_cl: DEFAULT_HUB_CL.to_string(),
            agy_executable: String::new(),
            antigravity_classic_executable: String::new(),
            antigravity_ide_executable: String::new(),
            camoufox_executable: String::new(),
            browser_profiles_dir: String::new(),
            default_workspace_dir: String::new(),
            sync_agy_file_fallback: false,
            cli_override_agy: false,
            close_action: "tray".to_string(),
            theme: "light".to_string(),
            privacy_mask_accounts: false,
            switch_cooldown_minutes: 30,
            control_port: 18920,
            proxy_egress_enabled: true,
            ide_router_port: DEFAULT_IDE_ROUTER_PORT,
            ide_force_http1: true,
            auto_switch_enabled: false,
            auto_switch_quota_group: default_auto_switch_group(),
            auto_switch_cooldown_secs: DEFAULT_AUTO_SWITCH_COOLDOWN_SECS,
            auto_switch_min_pct: DEFAULT_AUTO_SWITCH_MIN_PCT,
            auto_switch_trigger_pct: DEFAULT_AUTO_SWITCH_TRIGGER_PCT,
            auto_switch_mode: default_auto_switch_mode(),
            auto_switch_order: Vec::new(),
            auto_switch_fallback_pool: true,
            auto_switch_idle_grace_secs: DEFAULT_AUTO_SWITCH_IDLE_GRACE_SECS,
            mcp_expose_mode: default_mcp_expose_mode(),
            mcp_allowed_accounts: Vec::new(),
            mcp_quota_floor_pct: DEFAULT_MCP_QUOTA_FLOOR_PCT,
            mcp_allow_write_mode: true,
            acp_enabled: true,
            acp_expose_mode: default_acp_expose_mode(),
            acp_allowed_accounts: Vec::new(),
            acp_quota_floor_pct: DEFAULT_ACP_QUOTA_FLOOR_PCT,
            acp_strategy: default_acp_strategy(),
            acp_auto_failover: true,
            acp_default_account: default_acp_default_account(),
            acp_dangerously_skip_permissions: false,
            ide_enhance_enabled: true,
            ide_i18n_enabled: true,
            ide_compact_enabled: true,
            quota_auto_refresh_enabled: true,
            quota_auto_refresh_interval_mins: DEFAULT_QUOTA_AUTO_REFRESH_INTERVAL_MINS,
            quota_auto_refresh_scope: default_quota_auto_refresh_scope(),
            ide_route_mode: default_ide_route_mode(),
            ide_split_fallback: default_ide_split_fallback(),
            ide_split_extra_account_domains: String::new(),
            ide_split_hop_domains: String::new(),
            ide_split_direct_domains: String::new(),
            ide_split_bypass_domains: String::new(),
            onboarding_completed: false,
            gemini_bridge_port: DEFAULT_GEMINI_BRIDGE_PORT,
            gemini_bridge_approval_wait_secs: DEFAULT_GEMINI_BRIDGE_APPROVAL_WAIT_SECS,
            gemini_bridge_auto_inject_addon: true,
            gemini_bridge_use_proxy_for_tunnel: false,
            gemini_bridge_tunnel_mode: GeminiBridgeTunnelMode::CloudflareQuick,
            gemini_bridge_named_origin: String::new(),
            gemini_bridge_tunnel_token: String::new(),
            mihomo_executable: String::new(),
            proxy_kernel_engine: default_proxy_kernel_engine(),
            singbox_executable: String::new(),
            mihomo_hop_sub_id: String::new(),
            mihomo_hop_node_name: String::new(),
            auto_hop_failover: true,
            mihomo_hop_health_check_enabled: true,
            mihomo_hop_health_check_interval_secs: DEFAULT_MIHOMO_HOP_HEALTH_CHECK_INTERVAL_SECS,
            auto_check_update: true,
            update_feed_url: default_update_feed_url(),
            github_download_mirror: String::new(),
            gemini_bridge_custom_origin: String::new(),
            gemini_bridge_ssh_tunnel_enabled: false,
            gemini_bridge_ssh_target: String::new(),
            gemini_bridge_ssh_port: DEFAULT_GEMINI_BRIDGE_SSH_PORT,
            gemini_bridge_ssh_remote_port: DEFAULT_GEMINI_BRIDGE_SSH_REMOTE_PORT,
            gemini_bridge_ssh_identity_file: String::new(),
            extra: HashMap::new(),
        }
    }
}

impl AppSettings {
    /// 与 Antigravity 2.38+ / CPA 对齐的控制面 User-Agent（含 `aidev_client` 客户端标识，
    /// 确保 `v1internal:retrieveUserQuotaSummary` 对满血 Pro 正常返回完整 Gemini 4 + 5H + 周限额双组），
    /// 并对低于 4.3.0 的历史版本配置自动保底升级至 4.3.0。
    pub fn hub_user_agent(&self) -> String {
        let configured = self.hub_version.trim();
        let ver = if configured.is_empty() || version_lt_4_3_0(configured) {
            DEFAULT_HUB_VERSION
        } else {
            configured
        };
        let os_type = match std::env::consts::OS {
            "macos" => "darwin",
            "windows" => "windows",
            "linux" => "linux",
            other => other,
        };
        let arch = match std::env::consts::ARCH {
            "x86_64" => "amd64",
            "aarch64" => "arm64",
            other => other,
        };
        format!("antigravity/hub/{ver} (aidev_client; os_type={os_type}; arch={arch})")
    }

    /// 当前是否选用内嵌 `sing-box` 代理内核（否则为默认 `Mihomo`）。
    pub fn is_singbox_engine(&self) -> bool {
        self.proxy_kernel_engine
            .trim()
            .eq_ignore_ascii_case("singbox")
    }

    /// 当前启用内置内核的规范显示名（`Mihomo` 或 `sing-box`）。
    pub fn active_kernel_display_name(&self) -> &'static str {
        if self.is_singbox_engine() {
            "sing-box"
        } else {
            "Mihomo"
        }
    }

    /// 当前内置前置的简短显示名（`内置Clash` 或 `内置sing-box`）。
    pub fn builtin_hop_short_name(&self) -> &'static str {
        if self.is_singbox_engine() {
            "内置sing-box"
        } else {
            "内置Clash"
        }
    }

    /// 内嵌内核「内置前置跳板」固定本地地址（`127.0.0.1:11899`）。
    pub fn mihomo_hop_addr() -> String {
        format!("127.0.0.1:{MIHOMO_HOP_PORT}")
    }

    /// 是否已选定某个 Mihomo 订阅节点作为「内置前置跳板」。
    pub fn has_mihomo_hop(&self) -> bool {
        !self.mihomo_hop_sub_id.trim().is_empty() && !self.mihomo_hop_node_name.trim().is_empty()
    }

    /// 当前顶栏 `default_local_hop` 是否正指向内嵌 Mihomo 内置前置端口 (`127.0.0.1:11899`)。
    pub fn is_using_mihomo_hop(&self) -> bool {
        let cur = self.default_local_hop.trim();
        let expected = Self::mihomo_hop_addr();
        cur.eq_ignore_ascii_case(&expected)
            || cur.eq_ignore_ascii_case(&format!("socks5://{expected}"))
            || cur.eq_ignore_ascii_case(&format!("http://{expected}"))
            || cur.eq_ignore_ascii_case(&format!("localhost:{MIHOMO_HOP_PORT}"))
    }
}

fn version_lt_4_3_0(v: &str) -> bool {
    let mut parts = v.split('.').map(|s| s.parse::<u32>().unwrap_or(0));
    let maj = parts.next().unwrap_or(0);
    let min = parts.next().unwrap_or(0);
    let pat = parts.next().unwrap_or(0);
    (maj, min, pat) < (4, 3, 0)
}

/// 单个正在运行的 `agy-route-cli acp` 路由实例实时状态快照（经 `<data_dir>/acp-sessions/` 跨进程观测）。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AcpLiveSessionSnapshot {
    pub pid: u32,
    pub client_name: String,
    pub client_version: String,
    pub strategy: String,
    pub account_selector: String,
    pub started_at: i64,
    pub last_active_at: i64,
    pub total_sessions: usize,
    pub active_backends: Vec<AcpLiveBackendEntry>,
}

/// 单个 ACP 路由进程内已拉起的隔离账号后端摘要。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AcpLiveBackendEntry {
    pub account_id: String,
    pub account_email: String,
    pub account_alias: String,
    pub proxy_name: String,
    pub proxy_port: u16,
    pub session_count: usize,
    pub rate_limited: bool,
}

/// 一键 ACP 握手自检结果（零额度消耗：`initialize` + `session/new` + `session/close`）。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AcpSelfTestReport {
    pub ok: bool,
    pub agy_executable: String,
    pub agy_version: String,
    pub account_email: String,
    pub account_alias: String,
    pub proxy_name: String,
    pub proxy_port: u16,
    pub models_count: usize,
    pub sample_models: Vec<String>,
    pub modes: Vec<String>,
    pub latency_ms: u64,
    pub checked_at: i64,
    pub error: Option<String>,
}

/// 内嵌 Mihomo 订阅持久化记录（URL 与节点明细均在 SQLite 中加密存储，不向 UI 直接透传敏感明文）。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct MihomoSubscription {
    pub id: String,
    pub name: String,
    /// 远程订阅链接；本地粘贴/导入时为空字符串
    #[serde(default)]
    pub url: String,
    /// 标准化解析后的 Mihomo proxy JSON 数组字符串（`Vec<serde_json::Value>`）
    #[serde(default)]
    pub raw_proxies_json: String,
    #[serde(default)]
    pub node_count: usize,
    #[serde(default)]
    pub upload_bytes: Option<u64>,
    #[serde(default)]
    pub download_bytes: Option<u64>,
    #[serde(default)]
    pub total_bytes: Option<u64>,
    #[serde(default)]
    pub expire_unix: Option<i64>,
    #[serde(default)]
    pub updated_at: i64,
    #[serde(default)]
    pub last_error: Option<String>,
    /// 节点级链式前置覆盖：`node_name -> 前置节点名`（值为 `MIHOMO_DIALER_DIRECT_SENTINEL` 表示强制清除自带链式改直连）
    #[serde(default)]
    pub dialer_overrides: HashMap<String, String>,
}

/// 供 UI 展示的单条 Mihomo 订阅节点脱敏摘要（严禁包含密码、UUID 等密钥）。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct MihomoNodeSummary {
    pub sub_id: String,
    pub sub_name: String,
    /// 订阅内原始节点名
    pub name: String,
    /// 传入 Mihomo 运行配置的唯一节点名（`<sub_prefix>::<name>`，避免多订阅重名冲突）
    pub runtime_name: String,
    pub protocol: String,
    /// 脱敏地址摘要（如 `example.com:443`）
    pub server_masked: String,
    /// 订阅配置自带的 `dialer-proxy`
    #[serde(default)]
    pub source_dialer: Option<String>,
    /// 用户手动覆盖的链式前置（可为 `MIHOMO_DIALER_DIRECT_SENTINEL`）
    #[serde(default)]
    pub override_dialer: Option<String>,
    /// 最终生效的链式前置节点名（解析后可直接展示）
    #[serde(default)]
    pub effective_dialer: Option<String>,
    /// 若已启用为账号出口，对应的 `ProxyNode.id`
    #[serde(default)]
    pub enabled_proxy_id: Option<String>,
    /// 若已启用为账号出口，对应的 `:109XX` 本地桥接端口
    #[serde(default)]
    pub local_bridge_port: Option<u16>,
    /// 若已启用为账号出口，对应的 `:119XX` Mihomo 内部 SOCKS5 端口
    #[serde(default)]
    pub mihomo_listener_port: Option<u16>,
    /// 最近经 Mihomo REST API 测得的延迟（ms）
    #[serde(default)]
    pub delay_ms: Option<u64>,
    /// 该节点是否当前实际承载「内置前置跳板」(`127.0.0.1:11899`)
    #[serde(default)]
    pub is_hop_node: bool,
    /// 该节点是否为用户手动设定的「主全局前置」节点（故障暂切备用时仍保留标识，主节点恢复后自动切回）
    #[serde(default)]
    pub is_primary_hop_node: bool,
}

/// 供 UI 展示的单条订阅脱敏摘要（隐藏订阅 URL 中的敏感查询串/令牌）。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct MihomoSubscriptionSummary {
    pub id: String,
    pub name: String,
    pub masked_url: String,
    pub has_url: bool,
    pub node_count: usize,
    pub enabled_node_count: usize,
    pub upload_bytes: Option<u64>,
    pub download_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
    pub expire_unix: Option<i64>,
    pub updated_at: i64,
    pub last_error: Option<String>,
    pub nodes: Vec<MihomoNodeSummary>,
}

/// 内嵌代理内核（Mihomo / sing-box）运行态与订阅汇总快照（供 UI 与 CLI 观测）。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct MihomoStatusSnapshot {
    /// 当前选用的内核引擎：`"mihomo"` 或 `"singbox"`
    #[serde(default)]
    pub active_engine: String,
    pub kernel_available: bool,
    pub kernel_path: Option<String>,
    pub kernel_version: Option<String>,
    /// sing-box 内核独立探测状态（便于界面随时展示双核就绪情况）
    #[serde(default)]
    pub singbox_available: bool,
    #[serde(default)]
    pub singbox_path: Option<String>,
    #[serde(default)]
    pub singbox_version: Option<String>,
    /// sing-box 模式下被安全跳过的冷门协议节点数量
    #[serde(default)]
    pub skipped_nodes_count: usize,
    pub running: bool,
    pub pid: Option<u32>,
    pub control_port: Option<u16>,
    pub active_listeners: usize,
    pub total_proxies_loaded: usize,
    /// 内置前置端口 (:11899) 当前是否在运行中的内核中激活监听
    #[serde(default)]
    pub hop_active: bool,
    #[serde(default)]
    pub hop_port: Option<u16>,
    /// 当前实际承载 `:11899` 的订阅 ID（正常态=主节点，暂切态=顶上的备用已加出口节点）
    #[serde(default)]
    pub hop_sub_id: Option<String>,
    /// 当前实际承载 `:11899` 的节点名称
    #[serde(default)]
    pub hop_node_name: Option<String>,
    /// 用户手动设定的主全局前置订阅 ID
    #[serde(default)]
    pub hop_primary_sub_id: Option<String>,
    /// 用户手动设定的主全局前置节点名称
    #[serde(default)]
    pub hop_primary_node_name: Option<String>,
    /// 当前是否正处于「主节点失活、已自动暂切至备用出口」状态
    #[serde(default)]
    pub hop_failover_active: bool,
    /// 当前实际承载 `:11899` 节点的最新测活延迟（ms）
    #[serde(default)]
    pub hop_delay_ms: Option<u64>,
    /// 手动主前置节点的最新测活延迟（ms，`None` 表示未测或失活）
    #[serde(default)]
    pub hop_primary_delay_ms: Option<u64>,
    /// 当前承载 `:11899` 节点最新测活是否存活（`None`=未测）
    #[serde(default)]
    pub hop_alive: Option<bool>,
    /// 上次前置测活时间戳（Unix 秒）
    #[serde(default)]
    pub hop_last_check_at: Option<i64>,
    /// 最近一次测活暂切或异常说明
    #[serde(default)]
    pub hop_failover_reason: Option<String>,
    pub downloading: bool,
    pub last_error: Option<String>,
    pub recent_logs: Vec<String>,
    pub subscriptions: Vec<MihomoSubscriptionSummary>,
}

/// 联网检查到的新版本元数据（兼容 GitHub Releases API 与自建静态 `latest.json`）。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AppUpdateInfo {
    pub current_version: String,
    pub current_build_id: String,
    pub latest_version: String,
    pub latest_tag: String,
    pub latest_build_id: Option<String>,
    pub has_update: bool,
    pub release_notes: String,
    pub published_at: Option<String>,
    pub download_url: Option<String>,
    pub asset_name: Option<String>,
    pub expected_sha256: Option<String>,
    pub release_page_url: Option<String>,
    pub source_label: String,
    pub checked_at: i64,
}

/// 软件更新下载与安装进度快照。
#[derive(Clone, Debug, Default)]
pub struct AppUpdateProgress {
    pub active: bool,
    pub stage: String,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub ready_installer_path: Option<String>,
    pub error: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_settings_legacy_json_deserializes_with_acp_defaults() {
        let legacy = serde_json::json!({
            "default_local_hop": "",
            "hub_version": "4.3.0",
            "hub_cl": "1023160026",
            "close_action": "tray",
            "theme": "light",
            "switch_cooldown_minutes": 30,
            "control_port": 18920
        });
        let s: AppSettings = serde_json::from_value(legacy).expect("legacy AppSettings should deserialize");
        assert!(s.acp_enabled);
        assert_eq!(s.acp_expose_mode, "all");
        assert_eq!(s.acp_quota_floor_pct, 20);
        assert_eq!(s.acp_strategy, "sequential");
        assert!(s.acp_auto_failover);
        assert_eq!(s.acp_default_account, "auto");
        assert!(!s.acp_dangerously_skip_permissions);
        assert!(s.acp_allowed_accounts.is_empty());
    }

    #[test]
    fn hub_user_agent_matches_antigravity_tools_4_3_0_floor() {
        let mut s = AppSettings::default();
        s.hub_version = "2.33.0".into();
        let ua = s.hub_user_agent();
        assert!(ua.starts_with("antigravity/hub/4.3.0 (aidev_client; "));
        #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
        assert_eq!(
            ua,
            "antigravity/hub/4.3.0 (aidev_client; os_type=windows; arch=amd64)"
        );
    }

    #[test]
    fn privacy_mask_setting_defaults_false_and_roundtrips_legacy_json() {
        let legacy_json = r#"{
            "default_local_hop": "",
            "hub_version": "4.3.0",
            "hub_cl": "1023160026",
            "close_action": "tray",
            "theme": "light",
            "switch_cooldown_minutes": 30,
            "control_port": 18920
        }"#;
        let parsed: AppSettings = serde_json::from_str(legacy_json).expect("legacy json");
        assert!(!parsed.privacy_mask_accounts);
        assert!(parsed.proxy_egress_enabled);

        let mut masked = parsed;
        masked.privacy_mask_accounts = true;
        masked.proxy_egress_enabled = false;
        let encoded = serde_json::to_string(&masked).expect("serialize");
        let decoded: AppSettings = serde_json::from_str(&encoded).expect("deserialize");
        assert!(decoded.privacy_mask_accounts);
        assert!(!decoded.proxy_egress_enabled);
    }

    #[test]
    fn quota_snapshot_auth_expired_badge_issue_and_clear() {
        let mut snap = QuotaSnapshot::default();
        assert!(!snap.is_auth_expired());
        assert!(!snap.has_ide_issue());
        assert_eq!(snap.short_issue_badge(), None);

        snap.ineligible_reason_code = Some("AUTH_EXPIRED".into());
        snap.ineligible_reason_message = Some("OAuth Token 已过期".into());
        assert!(snap.is_auth_expired());
        assert!(snap.has_ide_issue());
        assert_eq!(snap.short_issue_badge(), Some("授权失效"));
        assert!(
            snap.issue_summary()
                .as_deref()
                .is_some_and(|s| s.contains("OAuth Token 已过期"))
        );

        snap.clear_auth_expired();
        assert!(!snap.is_auth_expired());
        assert!(!snap.has_ide_issue());
        assert_eq!(snap.short_issue_badge(), None);
    }

    #[test]
    fn quota_issue_classification_covers_location_validation_org_and_ban_precedence() {
        // 1. 纯地区不支持（送中）
        let loc = QuotaSnapshot {
            ide_ineligible: true,
            ineligible_reason_code: Some("UNSUPPORTED_LOCATION".into()),
            ineligible_reason_message: Some(
                "Your current account is not eligible for Antigravity, because it is not currently available in your location."
                    .into(),
            ),
            ..Default::default()
        };
        assert!(loc.is_location_restricted());
        assert!(!loc.is_validation_required());
        assert!(!loc.is_banned());
        assert_eq!(loc.short_issue_badge(), Some("地区受限"));

        // 2. 地区受限 + 需验证双重命中
        let both = QuotaSnapshot {
            ide_ineligible: true,
            validation_required: true,
            ineligible_reason_code: Some("UNSUPPORTED_LOCATION".into()),
            validation_url: Some("https://accounts.google.com/v3/signin/continue".into()),
            ..Default::default()
        };
        assert!(both.is_location_restricted());
        assert!(both.is_validation_required());
        assert_eq!(both.short_issue_badge(), Some("地区受限"));

        // 3. 组织管理员限制（不误判为地区受限）
        let org = QuotaSnapshot {
            ide_ineligible: true,
            ineligible_reason_code: Some("RESTRICTED_BY_ADMIN".into()),
            ..Default::default()
        };
        assert!(org.is_org_restricted());
        assert!(!org.is_location_restricted());
        assert_eq!(org.short_issue_badge(), Some("组织受限"));

        // 4. TOS 封禁优先级最高（压过地区/验证）
        let banned = QuotaSnapshot {
            ide_ineligible: true,
            validation_required: true,
            ineligible_reason_code: Some("UNSUPPORTED_LOCATION".into()),
            ban_probe_status: Some("banned".into()),
            ..Default::default()
        };
        assert!(banned.is_banned());
        assert!(!banned.is_location_restricted());
        assert!(!banned.is_validation_required());
        assert_eq!(banned.short_issue_badge(), Some("TOS封禁"));
    }
}
