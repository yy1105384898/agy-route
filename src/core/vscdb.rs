use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use rusqlite::{Connection, OptionalExtension, params};

use crate::core::fingerprint::storage_json_path;
use crate::core::models::{AccountRecord, SwitchTarget};
use crate::core::oauth::is_gcp_enterprise_client;

// ---------- 最小 Protobuf 编解码器（对齐 Antigravity UnifiedStateSync） ----------

fn encode_varint(mut value: u64) -> Vec<u8> {
    let mut buf = Vec::new();
    while value >= 0x80 {
        buf.push(((value & 0x7F) | 0x80) as u8);
        value >>= 7;
    }
    buf.push(value as u8);
    buf
}

fn read_varint(data: &[u8], mut pos: usize) -> Result<(u64, usize)> {
    let mut result = 0u64;
    let mut shift = 0u32;
    loop {
        if pos >= data.len() {
            return Err(anyhow!("protobuf varint 截断"));
        }
        let b = data[pos];
        pos += 1;
        result |= ((b & 0x7F) as u64) << shift;
        if b & 0x80 == 0 {
            return Ok((result, pos));
        }
        shift += 7;
        if shift >= 64 {
            return Err(anyhow!("protobuf varint 溢出"));
        }
    }
}

fn skip_field(data: &[u8], offset: usize, wire_type: u8) -> Result<usize> {
    match wire_type {
        0 => Ok(read_varint(data, offset)?.1),
        1 => Ok(offset + 8),
        2 => {
            let (len, content_off) = read_varint(data, offset)?;
            Ok(content_off + len as usize)
        }
        5 => Ok(offset + 4),
        other => Err(anyhow!("未知 protobuf wire_type: {other}")),
    }
}

fn encode_len_delim_field(field_num: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = encode_varint(((field_num as u64) << 3) | 2);
    out.extend(encode_varint(payload.len() as u64));
    out.extend_from_slice(payload);
    out
}

fn encode_string_field(field_num: u32, s: &str) -> Vec<u8> {
    encode_len_delim_field(field_num, s.as_bytes())
}

fn encode_varint_field(field_num: u32, val: u64) -> Vec<u8> {
    let mut out = encode_varint((field_num as u64) << 3);
    out.extend(encode_varint(val));
    out
}

fn find_ld_field(data: &[u8], target_field: u32) -> Result<Option<Vec<u8>>> {
    let mut offset = 0;
    while offset < data.len() {
        let (tag, next) = read_varint(data, offset)?;
        let wt = (tag & 7) as u8;
        let fnum = (tag >> 3) as u32;
        if fnum == target_field && wt == 2 {
            let (len, content_off) = read_varint(data, next)?;
            let end = content_off + len as usize;
            if end <= data.len() {
                return Ok(Some(data[content_off..end].to_vec()));
            }
            return Ok(None);
        }
        offset = skip_field(data, next, wt)?;
    }
    Ok(None)
}

/// 构造 `OAuthTokenInfo` 二进制消息（对齐 `v5.0.4` `protobuf::create_oauth_info`）。
pub fn create_oauth_info_proto(
    access_token: &str,
    refresh_token: &str,
    expiry_secs: i64,
    mut is_gcp_tos: bool,
    id_token: Option<&str>,
    email: &str,
) -> Vec<u8> {
    let lower = email.to_ascii_lowercase();
    if lower.ends_with("@gmail.com")
        || lower.ends_with("@outlook.com")
        || lower.ends_with("@hotmail.com")
    {
        is_gcp_tos = false;
    }

    let mut ts = encode_varint_field(1, expiry_secs.max(0) as u64);
    ts.extend(encode_varint_field(2, 0));

    let mut out = Vec::new();
    out.extend(encode_string_field(1, access_token));
    out.extend(encode_string_field(2, "Bearer"));
    out.extend(encode_string_field(3, refresh_token));
    out.extend(encode_len_delim_field(4, &ts));
    if let Some(it) = id_token.filter(|s| !s.is_empty()) {
        out.extend(encode_string_field(5, it));
    }
    if is_gcp_tos {
        out.extend(encode_varint_field(6, 1));
    }
    out
}

/// 构造 `Topic.data` 单条 map entry：`DataEntry(1: sentinel_key, 2: Row(1: base64(payload)))`。
pub fn create_unified_topic_entry(sentinel_key: &str, payload: &[u8]) -> Vec<u8> {
    let row = encode_string_field(1, &STANDARD.encode(payload));
    let mut entry = encode_string_field(1, sentinel_key);
    entry.extend(encode_len_delim_field(2, &row));
    encode_len_delim_field(1, &entry)
}

/// 从 `Topic` 字节流中移除指定 `sentinel_key`，保留其余 entry。
pub fn remove_unified_topic_entry(topic_bytes: &[u8], target_key: &str) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut offset = 0;
    while offset < topic_bytes.len() {
        let start = offset;
        let (tag, next) = match read_varint(topic_bytes, offset) {
            Ok(v) => v,
            Err(_) => break,
        };
        let wt = (tag & 7) as u8;
        let fnum = (tag >> 3) as u32;
        let end = match skip_field(topic_bytes, next, wt) {
            Ok(e) if e <= topic_bytes.len() => e,
            _ => break,
        };
        let mut should_drop = false;
        if fnum == 1 && wt == 2 {
            if let Ok((len, content_off)) = read_varint(topic_bytes, next) {
                let slice_end = content_off + len as usize;
                if slice_end <= topic_bytes.len() {
                    if let Ok(Some(key_bytes)) =
                        find_ld_field(&topic_bytes[content_off..slice_end], 1)
                    {
                        if key_bytes == target_key.as_bytes() {
                            should_drop = true;
                        }
                    }
                }
            }
        }
        if !should_drop {
            out.extend_from_slice(&topic_bytes[start..end]);
        }
        offset = end;
    }
    Ok(out)
}

pub fn state_vscdb_path(target: SwitchTarget) -> Result<PathBuf> {
    let stor = storage_json_path(target)?;
    let dir = stor
        .parent()
        .ok_or_else(|| anyhow!("无法定位 globalStorage 目录"))?;
    Ok(dir.join("state.vscdb"))
}

/// 向 Antigravity 桌面端/IDE 的 `state.vscdb` 注入新格式 `antigravityUnifiedStateSync.oauthToken` 与防引导弹窗标记。
/// 若文件尚不存在则返回 `Ok(false)` 跳过（不破坏未安装桌面端的环境）。
pub fn inject_vscdb_for_target(target: SwitchTarget, account: &AccountRecord) -> Result<bool> {
    let db_path = state_vscdb_path(target)?;
    if !db_path.exists() {
        return Ok(false);
    }
    inject_vscdb_at(&db_path, account)?;
    Ok(true)
}

pub fn inject_vscdb_at(db_path: &Path, account: &AccountRecord) -> Result<()> {
    let mut conn = Connection::open(db_path)
        .with_context(|| format!("打开 state.vscdb 失败: {}", db_path.display()))?;
    conn.busy_timeout(Duration::from_millis(3000))?;

    let email_lower = account.email.trim().to_ascii_lowercase();
    let is_consumer = email_lower.ends_with("@gmail.com")
        || email_lower.ends_with("@outlook.com")
        || email_lower.ends_with("@hotmail.com");
    let is_gcp = if is_consumer {
        false
    } else {
        is_gcp_enterprise_client(account.token.oauth_client_key.as_deref())
    };
    let expiry_secs = if account.token.expiry_timestamp > 0 {
        crate::core::oauth::normalize_expiry_secs(account.token.expiry_timestamp)
    } else {
        chrono::Utc::now().timestamp() + 3500
    };

    let oauth_info = create_oauth_info_proto(
        &account.token.access_token,
        &account.token.refresh_token,
        expiry_secs,
        is_gcp,
        account.token.id_token.as_deref(),
        &account.email,
    );

    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;

    let current_topic: Vec<u8> = tx
        .query_row(
            "SELECT value FROM ItemTable WHERE key = 'antigravityUnifiedStateSync.oauthToken'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .and_then(|b64| STANDARD.decode(b64).ok())
        .unwrap_or_default();

    let mut topic = remove_unified_topic_entry(&current_topic, "oauthTokenInfoSentinelKey")?;
    topic.extend(create_unified_topic_entry(
        "oauthTokenInfoSentinelKey",
        &oauth_info,
    ));
    let topic_b64 = STANDARD.encode(&topic);

    tx.execute(
        "INSERT OR REPLACE INTO ItemTable (key, value) VALUES (?1, ?2)",
        params!["antigravityUnifiedStateSync.oauthToken", topic_b64],
    )?;

    // 同步 userStatus 最小身份（避免客户端身份展示停留在旧账号）
    let mut user_status_payload = encode_string_field(3, &account.email);
    user_status_payload.extend(encode_string_field(7, &account.email));
    let user_status_topic = create_unified_topic_entry("userStatusSentinelKey", &user_status_payload);
    tx.execute(
        "INSERT OR REPLACE INTO ItemTable (key, value) VALUES (?1, ?2)",
        params![
            "antigravityUnifiedStateSync.userStatus",
            STANDARD.encode(&user_status_topic)
        ],
    )?;

    // 对齐 Onboarding 与条款确认标记，消除切号后反复弹窗
    let gcp_str = if is_gcp { "true" } else { "false" };
    for (k, v) in [
        ("antigravityOnboarding", "true"),
        ("agy.onboarding.lastLoginUsername", account.email.as_str()),
        ("agy.onboarding.lastLoginIsGcpTos", gcp_str),
        ("jetski.onboarding.lastLoginUsername", account.email.as_str()),
        ("jetski.onboarding.lastLoginIsGcpTos", gcp_str),
    ] {
        tx.execute(
            "INSERT OR REPLACE INTO ItemTable (key, value) VALUES (?1, ?2)",
            params![k, v],
        )?;
    }

    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::models::{DeviceProfile, OAuthToken};

    #[test]
    fn vscdb_topic_replace_preserves_other_entries() {
        let tmp = std::env::temp_dir().join(format!("ag_vscdb_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let dbp = tmp.join("state.vscdb");
        let conn = Connection::open(&dbp).unwrap();
        conn.execute(
            "CREATE TABLE ItemTable (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB)",
            [],
        )
        .unwrap();

        let existing = [
            create_unified_topic_entry("keepMeKey", b"hello"),
            create_unified_topic_entry("oauthTokenInfoSentinelKey", b"old"),
        ]
        .concat();
        conn.execute(
            "INSERT INTO ItemTable (key, value) VALUES ('antigravityUnifiedStateSync.oauthToken', ?1)",
            params![STANDARD.encode(&existing)],
        )
        .unwrap();
        drop(conn);

        let acc = AccountRecord {
            id: "u1".into(),
            email: "tester@gmail.com".into(),
            name: None,
            token: OAuthToken {
                access_token: "ya29.new".into(),
                refresh_token: "1//newref".into(),
                expiry_timestamp: 1800000000,
                id_token: None,
                project_id: None,
                oauth_client_key: Some("antigravity_enterprise".into()),
            },
            bound_proxy_id: None,
            browser_profile_dir: None,
            device_profile: DeviceProfile::generate(),
            quota: None,
            disabled: false,
            disabled_reason: None,
            created_at: 1700000000,
            last_used_at: None,
            notes: String::new(),
            cli_alias: String::new(),
            starred: false,
        };
        inject_vscdb_at(&dbp, &acc).unwrap();

        let conn2 = Connection::open(&dbp).unwrap();
        let val: String = conn2
            .query_row(
                "SELECT value FROM ItemTable WHERE key = 'antigravityUnifiedStateSync.oauthToken'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let raw = STANDARD.decode(val).unwrap();
        // 旧条目被替换且保留了 keepMeKey
        assert!(raw.windows(9).any(|w| w == b"keepMeKey"));
        assert!(raw.windows(25).any(|w| w == b"oauthTokenInfoSentinelKey"));
        let onboarding: String = conn2
            .query_row(
                "SELECT value FROM ItemTable WHERE key = 'agy.onboarding.lastLoginUsername'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(onboarding, "tester@gmail.com");

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
