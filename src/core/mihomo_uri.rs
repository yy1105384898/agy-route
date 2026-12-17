//! Mihomo (Clash Meta) 订阅与多协议代理链接解析工具。
//! 支持：
//! 1. 标准 Clash / Mihomo YAML 订阅（读取 `proxies:` 数组并保留 `dialer-proxy` 与全部传输层参数）；
//! 2. JSON 数组格式节点列表；
//! 3. Base64 编码或明文多行分享链接（`vless://`、`vmess://`、`trojan://`、`ss://`、`hysteria2://`/`hy2://`、`tuic://`、`socks5://`/`socks://`、`http://`/`https://`）。

use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine as _;
use base64::engine::general_purpose::{
    STANDARD as B64_STD, STANDARD_NO_PAD as B64_STD_NP, URL_SAFE as B64_URL,
    URL_SAFE_NO_PAD as B64_URL_NP,
};
use serde_json::{Map, Value, json};
use url::Url;

use crate::core::models::{
    MIHOMO_DIALER_DIRECT_SENTINEL, MihomoNodeSummary, MihomoSubscription, ProxyNode,
};

/// 订阅 HTTP 响应头 `subscription-userinfo` 解析结果。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SubscriptionUserInfo {
    pub upload_bytes: Option<u64>,
    pub download_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
    pub expire_unix: Option<i64>,
}

/// 解析 Clash 通用响应头 `subscription-userinfo: upload=...; download=...; total=...; expire=...`。
pub fn parse_subscription_userinfo(header_val: &str) -> SubscriptionUserInfo {
    let mut info = SubscriptionUserInfo::default();
    for seg in header_val.split(';') {
        let Some((k, v)) = seg.trim().split_once('=') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val = v.trim();
        match key.as_str() {
            "upload" => info.upload_bytes = val.parse::<u64>().ok(),
            "download" => info.download_bytes = val.parse::<u64>().ok(),
            "total" => info.total_bytes = val.parse::<u64>().ok(),
            "expire" => info.expire_unix = val.parse::<i64>().ok().filter(|&x| x > 0),
            _ => {}
        }
    }
    info
}

/// 构造 Mihomo 运行期唯一节点名（`<sub_id前8位>::<原始名>`），避免多订阅重名冲突。
pub fn runtime_proxy_name(sub_id: &str, raw_name: &str) -> String {
    let prefix: String = sub_id.chars().take(8).collect();
    format!("{prefix}::{raw_name}")
}

/// 脱敏展示订阅 URL（隐藏 query 中的 token/secret/flag 等敏感参数）。
pub fn mask_subscription_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "本地导入 / 粘贴配置".into();
    }
    if let Ok(u) = Url::parse(trimmed) {
        let host = u.host_str().unwrap_or("unknown");
        let port_part = u.port().map(|p| format!(":{p}")).unwrap_or_default();
        let path = u.path();
        let path_short = if path.chars().count() > 28 {
            let p: String = path.chars().take(24).collect();
            format!("{p}...")
        } else {
            path.to_string()
        };
        let has_query = u.query().is_some_and(|q| !q.is_empty());
        if has_query {
            format!("{}://{host}{port_part}{path_short}?***", u.scheme())
        } else {
            format!("{}://{host}{port_part}{path_short}", u.scheme())
        }
    } else {
        "已保存订阅链接（已脱敏）".into()
    }
}

/// 自动识别并解析任意订阅文本（YAML / JSON / Base64 链接 / 明文多行 URI）为标准化 Mihomo 代理对象数组。
pub fn parse_subscription_content(raw: &str) -> Result<Vec<Value>> {
    let cleaned = raw.trim_start_matches('\u{feff}').trim();
    if cleaned.is_empty() {
        bail!("订阅内容为空");
    }

    // 1. 优先尝试 JSON（数组或包含 proxies 字段的对象）
    if cleaned.starts_with('[') || cleaned.starts_with('{') {
        if let Ok(val) = serde_json::from_str::<Value>(cleaned) {
            if let Some(list) = extract_proxies_from_value(&val) {
                let normalized = normalize_proxy_list(list);
                if !normalized.is_empty() {
                    return Ok(normalized);
                }
            }
        }
    }

    // 2. 若包含明文代理协议 URI 且不像完整 YAML，优先按行解析 URI
    let looks_like_yaml = cleaned.lines().any(|l| {
        let t = l.trim_start();
        t.starts_with("proxies:") || t.starts_with("- name:") || t.starts_with("- {name:")
    });

    if looks_like_yaml {
        if let Ok(yaml_val) = serde_yaml_ng::from_str::<serde_yaml_ng::Value>(cleaned) {
            let json_val = yaml_to_json(&yaml_val);
            if let Some(list) = extract_proxies_from_value(&json_val) {
                let normalized = normalize_proxy_list(list);
                if !normalized.is_empty() {
                    return Ok(normalized);
                }
            }
        }
    }

    // 3. 尝试 Base64 整体解码（常见机场通用订阅）
    if let Some(decoded) = try_decode_base64_utf8(cleaned) {
        let dec_trim = decoded.trim_start_matches('\u{feff}').trim();
        if dec_trim.contains("://") {
            let parsed = parse_uri_lines(dec_trim);
            if !parsed.is_empty() {
                return Ok(normalize_proxy_list(parsed));
            }
        }
        if dec_trim.contains("proxies:") {
            if let Ok(yaml_val) = serde_yaml_ng::from_str::<serde_yaml_ng::Value>(dec_trim) {
                let json_val = yaml_to_json(&yaml_val);
                if let Some(list) = extract_proxies_from_value(&json_val) {
                    let normalized = normalize_proxy_list(list);
                    if !normalized.is_empty() {
                        return Ok(normalized);
                    }
                }
            }
        }
    }

    // 4. 明文多行代理链接
    if cleaned.contains("://") {
        let parsed = parse_uri_lines(cleaned);
        if !parsed.is_empty() {
            return Ok(normalize_proxy_list(parsed));
        }
    }

    // 5. 兜底 YAML 解析（例如不以 proxies: 开头的裸数组）
    if let Ok(yaml_val) = serde_yaml_ng::from_str::<serde_yaml_ng::Value>(cleaned) {
        let json_val = yaml_to_json(&yaml_val);
        if let Some(list) = extract_proxies_from_value(&json_val) {
            let normalized = normalize_proxy_list(list);
            if !normalized.is_empty() {
                return Ok(normalized);
            }
        }
    }

    bail!("未能从订阅内容中识别出任何有效 Mihomo 节点（支持 Clash YAML、Base64 订阅及 vless/vmess/trojan/ss/hy2/tuic/socks5/http 链接）")
}

/// 从订阅记录与数据库 `ProxyNode` 列表构建脱敏后的节点摘要（严禁透传任何密码/UUID）。
pub fn build_node_summaries(
    sub: &MihomoSubscription,
    db_proxies: &[ProxyNode],
    delays: &HashMap<String, u64>,
    hop_node_name: Option<&str>,
    primary_hop_node_name: Option<&str>,
) -> Vec<MihomoNodeSummary> {
    let raw_list: Vec<Value> = serde_json::from_str(&sub.raw_proxies_json).unwrap_or_default();
    let valid_names: HashSet<String> = raw_list
        .iter()
        .filter_map(|v| v.get("name").and_then(Value::as_str).map(str::to_string))
        .collect();

    // 建立 (sub_id, node_name) -> &ProxyNode 索引
    let mut enabled_map: HashMap<&str, &ProxyNode> = HashMap::new();
    for p in db_proxies {
        if let Some((sid, nname)) = p.mihomo_ref() {
            if sid == sub.id {
                enabled_map.insert(nname, p);
            }
        }
    }

    let mut out = Vec::with_capacity(raw_list.len());
    for item in &raw_list {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(name) = obj.get("name").and_then(Value::as_str) else {
            continue;
        };
        let protocol = obj
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_ascii_lowercase();
        let server = obj.get("server").and_then(Value::as_str).unwrap_or("-");
        let port = obj.get("port").and_then(value_as_u16).unwrap_or(0);
        let server_masked = if port > 0 {
            format!("{server}:{port}")
        } else {
            server.to_string()
        };

        let source_dialer = obj
            .get("dialer-proxy")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let override_dialer = sub.dialer_overrides.get(name).cloned();
        let effective_dialer = match override_dialer.as_deref() {
            Some(v) if v == MIHOMO_DIALER_DIRECT_SENTINEL => None,
            Some(v) if !v.trim().is_empty() && v != name && valid_names.contains(v) => {
                Some(v.to_string())
            }
            _ => source_dialer
                .as_deref()
                .filter(|d| *d != name && valid_names.contains(*d))
                .map(str::to_string),
        };

        let rname = runtime_proxy_name(&sub.id, name);
        let linked = enabled_map.get(name).copied();
        out.push(MihomoNodeSummary {
            sub_id: sub.id.clone(),
            sub_name: sub.name.clone(),
            name: name.to_string(),
            runtime_name: rname.clone(),
            protocol,
            server_masked,
            source_dialer,
            override_dialer,
            effective_dialer,
            enabled_proxy_id: linked.map(|p| p.id.clone()),
            local_bridge_port: linked.map(|p| p.local_port),
            mihomo_listener_port: linked.and_then(|p| p.mihomo_listener_port()),
            delay_ms: delays.get(&rname).copied(),
            is_hop_node: hop_node_name.is_some_and(|hn| hn == name),
            is_primary_hop_node: primary_hop_node_name.is_some_and(|hn| hn == name),
        });
    }
    out
}

fn extract_proxies_from_value(val: &Value) -> Option<Vec<Value>> {
    if let Some(arr) = val.as_array() {
        return Some(arr.clone());
    }
    if let Some(obj) = val.as_object() {
        if let Some(arr) = obj.get("proxies").and_then(Value::as_array) {
            return Some(arr.clone());
        }
    }
    None
}

fn normalize_proxy_list(items: Vec<Value>) -> Vec<Value> {
    let mut out = Vec::new();
    let mut seen_names: HashMap<String, usize> = HashMap::new();

    for item in items {
        let Some(mut obj) = item.as_object().cloned() else {
            continue;
        };
        let raw_type = obj
            .get("type")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_ascii_lowercase();
        let raw_server = obj
            .get("server")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        let Some(port) = obj.get("port").and_then(value_as_u16).filter(|&p| p > 0) else {
            continue;
        };
        if raw_type.is_empty() || raw_server.is_empty() {
            continue;
        }
        // 标准化基础字段类型（避免 YAML 字符串端口导致 Mihomo 校验告警）
        obj.insert("type".into(), Value::String(raw_type));
        obj.insert("server".into(), Value::String(raw_server.clone()));
        obj.insert("port".into(), Value::from(port));

        let base_name = obj
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("{raw_server}:{port}"));

        let cnt = seen_names.entry(base_name.clone()).or_insert(0);
        *cnt += 1;
        let unique_name = if *cnt == 1 {
            base_name
        } else {
            format!("{base_name} #{cnt}")
        };
        obj.insert("name".into(), Value::String(unique_name));
        out.push(Value::Object(obj));
    }
    out
}

fn value_as_u16(v: &Value) -> Option<u16> {
    if let Some(n) = v.as_u64() {
        u16::try_from(n).ok()
    } else if let Some(s) = v.as_str() {
        s.trim().parse::<u16>().ok()
    } else {
        None
    }
}

fn yaml_to_json(v: &serde_yaml_ng::Value) -> Value {
    match v {
        serde_yaml_ng::Value::Null => Value::Null,
        serde_yaml_ng::Value::Bool(b) => Value::Bool(*b),
        serde_yaml_ng::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Value::from(i)
            } else if let Some(u) = n.as_u64() {
                Value::from(u)
            } else if let Some(f) = n.as_f64() {
                serde_json::Number::from_f64(f)
                    .map(Value::Number)
                    .unwrap_or(Value::Null)
            } else {
                Value::Null
            }
        }
        serde_yaml_ng::Value::String(s) => Value::String(s.clone()),
        serde_yaml_ng::Value::Sequence(seq) => {
            Value::Array(seq.iter().map(yaml_to_json).collect())
        }
        serde_yaml_ng::Value::Mapping(map) => {
            let mut m = Map::new();
            for (k, val) in map {
                let key_str = match k {
                    serde_yaml_ng::Value::String(s) => s.clone(),
                    serde_yaml_ng::Value::Number(n) => n.to_string(),
                    serde_yaml_ng::Value::Bool(b) => b.to_string(),
                    _ => continue,
                };
                m.insert(key_str, yaml_to_json(val));
            }
            Value::Object(m)
        }
        serde_yaml_ng::Value::Tagged(t) => yaml_to_json(&t.value),
    }
}

fn try_decode_base64_utf8(raw: &str) -> Option<String> {
    let compact: String = raw.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.len() < 12 {
        return None;
    }
    let decoded = B64_STD
        .decode(&compact)
        .or_else(|_| B64_STD_NP.decode(&compact))
        .or_else(|_| B64_URL.decode(&compact))
        .or_else(|_| B64_URL_NP.decode(&compact))
        .ok()?;
    String::from_utf8(decoded).ok()
}

fn parse_uri_lines(text: &str) -> Vec<Value> {
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Ok(node) = parse_single_uri(trimmed) {
            out.push(node);
        }
    }
    out
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let h1 = (bytes[i + 1] as char).to_digit(16);
            let h2 = (bytes[i + 2] as char).to_digit(16);
            if let (Some(a), Some(b)) = (h1, h2) {
                out.push(((a << 4) | b) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn query_map(u: &Url) -> HashMap<String, String> {
    let mut m = HashMap::new();
    for (k, v) in u.query_pairs() {
        m.insert(k.to_ascii_lowercase(), v.into_owned());
    }
    m
}

fn truthy(s: Option<&String>) -> bool {
    s.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

fn parse_single_uri(raw: &str) -> Result<Value> {
    let lower = raw.to_ascii_lowercase();
    if lower.starts_with("vless://") {
        parse_vless_uri(raw)
    } else if lower.starts_with("vmess://") {
        parse_vmess_uri(raw)
    } else if lower.starts_with("trojan://") {
        parse_trojan_uri(raw)
    } else if lower.starts_with("ss://") {
        parse_ss_uri(raw)
    } else if lower.starts_with("hysteria2://") || lower.starts_with("hy2://") {
        parse_hy2_uri(raw)
    } else if lower.starts_with("tuic://") {
        parse_tuic_uri(raw)
    } else if lower.starts_with("socks5://")
        || lower.starts_with("socks://")
        || lower.starts_with("http://")
        || lower.starts_with("https://")
    {
        parse_basic_proxy_uri(raw)
    } else {
        bail!("不支持的代理链接协议: {raw}")
    }
}

fn parse_vless_uri(raw: &str) -> Result<Value> {
    let u = Url::parse(raw).context("解析 vless:// 链接失败")?;
    let uuid = percent_decode(u.username());
    let server = u
        .host_str()
        .ok_or_else(|| anyhow!("vless 缺少 server"))?
        .trim_matches(['[', ']'])
        .to_string();
    let port = u.port().unwrap_or(443);
    let q = query_map(&u);
    let name = u
        .fragment()
        .map(percent_decode)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("vless-{server}:{port}"));

    let mut obj = Map::new();
    obj.insert("name".into(), Value::String(name));
    obj.insert("type".into(), Value::String("vless".into()));
    obj.insert("server".into(), Value::String(server));
    obj.insert("port".into(), Value::from(port));
    obj.insert("uuid".into(), Value::String(uuid));
    obj.insert("udp".into(), Value::Bool(true));

    let security = q
        .get("security")
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if security == "tls" || security == "reality" {
        obj.insert("tls".into(), Value::Bool(true));
    }
    if let Some(sni) = q.get("sni").or_else(|| q.get("servername")).filter(|s| !s.is_empty()) {
        obj.insert("servername".into(), Value::String(sni.clone()));
    }
    if let Some(fp) = q.get("fp").filter(|s| !s.is_empty()) {
        obj.insert("client-fingerprint".into(), Value::String(fp.clone()));
    }
    if let Some(flow) = q.get("flow").filter(|s| !s.is_empty()) {
        obj.insert("flow".into(), Value::String(flow.clone()));
    }
    if truthy(q.get("allowinsecure")) || truthy(q.get("insecure")) {
        obj.insert("skip-cert-verify".into(), Value::Bool(true));
    }
    if security == "reality" {
        let mut ro = Map::new();
        if let Some(pbk) = q.get("pbk").filter(|s| !s.is_empty()) {
            ro.insert("public-key".into(), Value::String(pbk.clone()));
        }
        if let Some(sid) = q.get("sid").filter(|s| !s.is_empty()) {
            ro.insert("short-id".into(), Value::String(sid.clone()));
        }
        if !ro.is_empty() {
            obj.insert("reality-opts".into(), Value::Object(ro));
        }
    }
    if let Some(alpn) = q.get("alpn").filter(|s| !s.is_empty()) {
        let list: Vec<Value> = alpn
            .split(',')
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(|s| Value::String(s.to_string()))
            .collect();
        if !list.is_empty() {
            obj.insert("alpn".into(), Value::Array(list));
        }
    }

    let net = q
        .get("type")
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_else(|| "tcp".into());
    apply_transport_opts(&mut obj, &net, q.get("path"), q.get("host"), q.get("servicename"));
    Ok(Value::Object(obj))
}

fn parse_vmess_uri(raw: &str) -> Result<Value> {
    let payload = raw
        .trim()
        .strip_prefix("vmess://")
        .or_else(|| raw.trim().strip_prefix("VMESS://"))
        .ok_or_else(|| anyhow!("非法 vmess://"))?;
    let decoded = try_decode_base64_utf8(payload).ok_or_else(|| anyhow!("vmess Base64 解码失败"))?;
    let v: Value = serde_json::from_str(&decoded).context("vmess JSON 解析失败")?;
    let server = v
        .get("add")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("vmess 缺少 add"))?
        .to_string();
    let port = v
        .get("port")
        .and_then(value_as_u16)
        .ok_or_else(|| anyhow!("vmess 缺少 port"))?;
    let uuid = v
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("vmess 缺少 id"))?
        .to_string();
    let aid = v.get("aid").and_then(value_as_u16).unwrap_or(0);
    let cipher = v
        .get("scy")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("auto")
        .to_string();
    let name = v
        .get("ps")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("vmess-{server}:{port}"));

    let mut obj = Map::new();
    obj.insert("name".into(), Value::String(name));
    obj.insert("type".into(), Value::String("vmess".into()));
    obj.insert("server".into(), Value::String(server));
    obj.insert("port".into(), Value::from(port));
    obj.insert("uuid".into(), Value::String(uuid));
    obj.insert("alterId".into(), Value::from(aid));
    obj.insert("cipher".into(), Value::String(cipher));
    obj.insert("udp".into(), Value::Bool(true));

    if v.get("tls")
        .and_then(Value::as_str)
        .is_some_and(|s| s.eq_ignore_ascii_case("tls"))
    {
        obj.insert("tls".into(), Value::Bool(true));
    }
    if let Some(sni) = v
        .get("sni")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        obj.insert("servername".into(), Value::String(sni.to_string()));
    }
    let net = v
        .get("net")
        .and_then(Value::as_str)
        .unwrap_or("tcp")
        .to_ascii_lowercase();
    let path = v.get("path").and_then(Value::as_str).map(str::to_string);
    let host = v.get("host").and_then(Value::as_str).map(str::to_string);
    apply_transport_opts(&mut obj, &net, path.as_ref(), host.as_ref(), path.as_ref());
    Ok(Value::Object(obj))
}

fn parse_trojan_uri(raw: &str) -> Result<Value> {
    let u = Url::parse(raw).context("解析 trojan:// 链接失败")?;
    let password = percent_decode(u.username());
    let server = u
        .host_str()
        .ok_or_else(|| anyhow!("trojan 缺少 server"))?
        .trim_matches(['[', ']'])
        .to_string();
    let port = u.port().unwrap_or(443);
    let q = query_map(&u);
    let name = u
        .fragment()
        .map(percent_decode)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("trojan-{server}:{port}"));

    let mut obj = Map::new();
    obj.insert("name".into(), Value::String(name));
    obj.insert("type".into(), Value::String("trojan".into()));
    obj.insert("server".into(), Value::String(server));
    obj.insert("port".into(), Value::from(port));
    obj.insert("password".into(), Value::String(password));
    obj.insert("udp".into(), Value::Bool(true));

    if let Some(sni) = q.get("sni").or_else(|| q.get("peer")).filter(|s| !s.is_empty()) {
        obj.insert("sni".into(), Value::String(sni.clone()));
    }
    if truthy(q.get("allowinsecure")) || truthy(q.get("insecure")) {
        obj.insert("skip-cert-verify".into(), Value::Bool(true));
    }
    if let Some(fp) = q.get("fp").filter(|s| !s.is_empty()) {
        obj.insert("client-fingerprint".into(), Value::String(fp.clone()));
    }
    let net = q
        .get("type")
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_else(|| "tcp".into());
    apply_transport_opts(&mut obj, &net, q.get("path"), q.get("host"), q.get("servicename"));
    Ok(Value::Object(obj))
}

fn parse_ss_uri(raw: &str) -> Result<Value> {
    let rest = raw
        .trim()
        .strip_prefix("ss://")
        .or_else(|| raw.trim().strip_prefix("SS://"))
        .ok_or_else(|| anyhow!("非法 ss://"))?;
    let (main_part, frag) = match rest.split_once('#') {
        Some((m, f)) => (m, Some(percent_decode(f))),
        None => (rest, None),
    };
    let main_no_query = main_part.split('?').next().unwrap_or(main_part);
    let (method, password, server, port) = if let Some((userinfo, hostport)) =
        main_no_query.rsplit_once('@')
    {
        let decoded_ui = try_decode_base64_utf8(userinfo).unwrap_or_else(|| percent_decode(userinfo));
        let (m, p) = decoded_ui
            .split_once(':')
            .ok_or_else(|| anyhow!("ss 缺少 method:password"))?;
        let (h, pt) = split_host_port(hostport)?;
        (m.to_string(), p.to_string(), h, pt)
    } else {
        let decoded =
            try_decode_base64_utf8(main_no_query).ok_or_else(|| anyhow!("ss Base64 解码失败"))?;
        let (userinfo, hostport) = decoded
            .rsplit_once('@')
            .ok_or_else(|| anyhow!("ss 缺少 @"))?;
        let (m, p) = userinfo
            .split_once(':')
            .ok_or_else(|| anyhow!("ss 缺少 method:password"))?;
        let (h, pt) = split_host_port(hostport)?;
        (m.to_string(), p.to_string(), h, pt)
    };

    let name = frag
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("ss-{server}:{port}"));
    Ok(json!({
        "name": name,
        "type": "ss",
        "server": server,
        "port": port,
        "cipher": method,
        "password": password,
        "udp": true
    }))
}

fn parse_hy2_uri(raw: &str) -> Result<Value> {
    let normalized = if raw.to_ascii_lowercase().starts_with("hy2://") {
        format!("hysteria2://{}", &raw[6..])
    } else {
        raw.to_string()
    };
    let u = Url::parse(&normalized).context("解析 hysteria2:// 链接失败")?;
    let password = if let Some(p) = u.password() {
        format!("{}:{}", percent_decode(u.username()), percent_decode(p))
    } else {
        percent_decode(u.username())
    };
    let server = u
        .host_str()
        .ok_or_else(|| anyhow!("hysteria2 缺少 server"))?
        .trim_matches(['[', ']'])
        .to_string();
    let port = u.port().unwrap_or(443);
    let q = query_map(&u);
    let name = u
        .fragment()
        .map(percent_decode)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("hy2-{server}:{port}"));

    let mut obj = Map::new();
    obj.insert("name".into(), Value::String(name));
    obj.insert("type".into(), Value::String("hysteria2".into()));
    obj.insert("server".into(), Value::String(server));
    obj.insert("port".into(), Value::from(port));
    obj.insert("password".into(), Value::String(password));
    if let Some(sni) = q.get("sni").filter(|s| !s.is_empty()) {
        obj.insert("sni".into(), Value::String(sni.clone()));
    }
    if truthy(q.get("insecure")) || truthy(q.get("allowinsecure")) {
        obj.insert("skip-cert-verify".into(), Value::Bool(true));
    }
    if let Some(obfs) = q.get("obfs").filter(|s| !s.is_empty() && *s != "none") {
        obj.insert("obfs".into(), Value::String(obfs.clone()));
        if let Some(op) = q.get("obfs-password").filter(|s| !s.is_empty()) {
            obj.insert("obfs-password".into(), Value::String(op.clone()));
        }
    }
    Ok(Value::Object(obj))
}

fn parse_tuic_uri(raw: &str) -> Result<Value> {
    let u = Url::parse(raw).context("解析 tuic:// 链接失败")?;
    let uuid = percent_decode(u.username());
    let password = u.password().map(percent_decode).unwrap_or_default();
    let server = u
        .host_str()
        .ok_or_else(|| anyhow!("tuic 缺少 server"))?
        .trim_matches(['[', ']'])
        .to_string();
    let port = u.port().unwrap_or(443);
    let q = query_map(&u);
    let name = u
        .fragment()
        .map(percent_decode)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("tuic-{server}:{port}"));

    let mut obj = Map::new();
    obj.insert("name".into(), Value::String(name));
    obj.insert("type".into(), Value::String("tuic".into()));
    obj.insert("server".into(), Value::String(server));
    obj.insert("port".into(), Value::from(port));
    obj.insert("uuid".into(), Value::String(uuid));
    obj.insert("password".into(), Value::String(password));
    obj.insert("udp".into(), Value::Bool(true));
    if let Some(sni) = q.get("sni").filter(|s| !s.is_empty()) {
        obj.insert("sni".into(), Value::String(sni.clone()));
    }
    if let Some(cc) = q.get("congestion_control").filter(|s| !s.is_empty()) {
        obj.insert("congestion-controller".into(), Value::String(cc.clone()));
    }
    if truthy(q.get("allow_insecure")) || truthy(q.get("insecure")) {
        obj.insert("skip-cert-verify".into(), Value::Bool(true));
    }
    if let Some(alpn) = q.get("alpn").filter(|s| !s.is_empty()) {
        let arr: Vec<Value> = alpn
            .split(',')
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(|s| Value::String(s.to_string()))
            .collect();
        if !arr.is_empty() {
            obj.insert("alpn".into(), Value::Array(arr));
        }
    }
    Ok(Value::Object(obj))
}

fn parse_basic_proxy_uri(raw: &str) -> Result<Value> {
    let u = Url::parse(raw).context("解析代理链接失败")?;
    let scheme = u.scheme().to_ascii_lowercase();
    let ptype = if scheme.starts_with("socks") {
        "socks5"
    } else {
        "http"
    };
    let server = u
        .host_str()
        .ok_or_else(|| anyhow!("代理链接缺少 server"))?
        .trim_matches(['[', ']'])
        .to_string();
    let port = u.port_or_known_default().unwrap_or(1080);
    let name = u
        .fragment()
        .map(percent_decode)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("{ptype}-{server}:{port}"));

    let mut obj = Map::new();
    obj.insert("name".into(), Value::String(name));
    obj.insert("type".into(), Value::String(ptype.into()));
    obj.insert("server".into(), Value::String(server));
    obj.insert("port".into(), Value::from(port));
    if !u.username().is_empty() {
        obj.insert("username".into(), Value::String(percent_decode(u.username())));
    }
    if let Some(p) = u.password() {
        obj.insert("password".into(), Value::String(percent_decode(p)));
    }
    if scheme == "https" {
        obj.insert("tls".into(), Value::Bool(true));
    }
    Ok(Value::Object(obj))
}

fn apply_transport_opts(
    obj: &mut Map<String, Value>,
    net: &str,
    path: Option<&String>,
    host: Option<&String>,
    service_name: Option<&String>,
) {
    match net {
        "ws" => {
            obj.insert("network".into(), Value::String("ws".into()));
            let mut ws = Map::new();
            if let Some(p) = path.filter(|s| !s.is_empty()) {
                ws.insert("path".into(), Value::String(p.clone()));
            }
            if let Some(h) = host.filter(|s| !s.is_empty()) {
                let mut hdrs = Map::new();
                hdrs.insert("Host".into(), Value::String(h.clone()));
                ws.insert("headers".into(), Value::Object(hdrs));
            }
            if !ws.is_empty() {
                obj.insert("ws-opts".into(), Value::Object(ws));
            }
        }
        "grpc" => {
            obj.insert("network".into(), Value::String("grpc".into()));
            let mut g = Map::new();
            if let Some(sn) = service_name.or(path).filter(|s| !s.is_empty()) {
                g.insert(
                    "grpc-service-name".into(),
                    Value::String(sn.trim_start_matches('/').to_string()),
                );
            }
            if !g.is_empty() {
                obj.insert("grpc-opts".into(), Value::Object(g));
            }
        }
        _ => {}
    }
}

fn split_host_port(hp: &str) -> Result<(String, u16)> {
    let trimmed = hp.trim();
    if let Some(rest) = trimmed.strip_prefix('[') {
        let (h, after) = rest
            .split_once(']')
            .ok_or_else(|| anyhow!("非法 IPv6 地址: {hp}"))?;
        let p = after
            .strip_prefix(':')
            .ok_or_else(|| anyhow!("缺少端口: {hp}"))?
            .parse::<u16>()?;
        Ok((h.to_string(), p))
    } else {
        let (h, p) = trimmed
            .rsplit_once(':')
            .ok_or_else(|| anyhow!("缺少端口: {hp}"))?;
        Ok((h.to_string(), p.parse::<u16>()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_clash_yaml_with_dialer_proxy_and_deduplicates_names() {
        let yaml = r#"
proxies:
  - name: JP-Relay
    type: hysteria2
    server: relay.example.com
    port: 6578
    password: secret
  - name: JP-Home
    type: vless
    server: home.example.com
    port: 443
    uuid: 11111111-2222-3333-4444-555555555555
    dialer-proxy: JP-Relay
  - name: JP-Home
    type: vless
    server: home2.example.com
    port: 443
    uuid: 11111111-2222-3333-4444-555555555556
"#;
        let nodes = parse_subscription_content(yaml).expect("parse yaml");
        assert_eq!(nodes.len(), 3);
        assert_eq!(nodes[0]["name"], "JP-Relay");
        assert_eq!(nodes[1]["name"], "JP-Home");
        assert_eq!(nodes[1]["dialer-proxy"], "JP-Relay");
        assert_eq!(nodes[2]["name"], "JP-Home #2");
    }

    #[test]
    fn parses_base64_multi_protocol_subscription() {
        let lines = [
            "vless://11111111-2222-3333-4444-555555555555@us.example.com:443?security=reality&sni=www.apple.com&pbk=pub123&sid=ab&fp=chrome&flow=xtls-rprx-vision#US%20Reality",
            "hy2://pass123@jp.example.com:8443?sni=jp.example.com&insecure=1#JP-HY2",
            "trojan://trpass@sg.example.com:443?sni=sg.example.com&type=ws&path=%2Fws&host=cdn.example.com#SG-WS",
        ]
        .join("\n");
        let b64 = B64_STD.encode(lines.as_bytes());
        let nodes = parse_subscription_content(&b64).expect("parse b64 sub");
        assert_eq!(nodes.len(), 3);
        assert_eq!(nodes[0]["type"], "vless");
        assert_eq!(nodes[0]["name"], "US Reality");
        assert_eq!(nodes[0]["reality-opts"]["public-key"], "pub123");
        assert_eq!(nodes[1]["type"], "hysteria2");
        assert_eq!(nodes[1]["skip-cert-verify"], true);
        assert_eq!(nodes[2]["type"], "trojan");
        assert_eq!(nodes[2]["network"], "ws");
        assert_eq!(nodes[2]["ws-opts"]["path"], "/ws");
    }

    #[test]
    fn parses_subscription_userinfo_header_and_masks_url() {
        let info = parse_subscription_userinfo(
            "upload=1024; download=2048; total=1048576; expire=1800000000",
        );
        assert_eq!(info.upload_bytes, Some(1024));
        assert_eq!(info.download_bytes, Some(2048));
        assert_eq!(info.total_bytes, Some(1048576));
        assert_eq!(info.expire_unix, Some(1800000000));

        let masked = mask_subscription_url("https://sub.example.com/api/v1/sub?token=SUPERSECRET");
        assert!(!masked.contains("SUPERSECRET"));
        assert!(masked.contains("sub.example.com"));
    }
}
