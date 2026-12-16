//! Signed invite tokens, the internal version of the tpt-identity signature (spec 5B).
//!
//! The spec calls for an Ed25519-signed JWT from tpt-identity. Nothing in the approved
//! manifest provides Ed25519, and only this server needs to check these tokens. So the
//! token is HMAC-SHA256 (RFC 2104) over sha2, with a 32-byte key that this server creates
//! once and keeps in the settings table. No new crate.
//!
//! Token text: hex(payload) "." hex(HMAC-SHA256(key, payload)).

use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};

const BLOCK: usize = 64;
const SETTINGS_KEY: &str = "signing_key";

/// HMAC-SHA256 as in RFC 2104.
pub fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut k = [0u8; BLOCK];
    if key.len() > BLOCK {
        k[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let ipad: Vec<u8> = k.iter().map(|b| b ^ 0x36).collect();
    let opad: Vec<u8> = k.iter().map(|b| b ^ 0x5c).collect();
    let mut inner = Sha256::new();
    inner.update(&ipad);
    inner.update(msg);
    let inner_hash = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(&opad);
    outer.update(inner_hash);
    outer.finalize().into()
}

pub fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn from_hex(text: &str) -> Option<Vec<u8>> {
    if text.len() % 2 != 0 || !text.is_ascii() {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok())
        .collect()
}

/// Compares two byte strings without stopping at the first difference.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Signs a payload and returns the token text.
pub fn sign(key: &[u8], payload: &str) -> String {
    let mac = hmac_sha256(key, payload.as_bytes());
    format!("{}.{}", to_hex(payload.as_bytes()), to_hex(&mac))
}

/// Returns the payload when the token's signature is valid under this key. None otherwise.
pub fn open(key: &[u8], token: &str) -> Option<String> {
    let (payload_hex, mac_hex) = token.split_once('.')?;
    let payload = from_hex(payload_hex)?;
    let mac = from_hex(mac_hex)?;
    if !constant_time_eq(&hmac_sha256(key, &payload), &mac) {
        return None;
    }
    String::from_utf8(payload).ok()
}

/// The server's signing key. Created on first use and kept in the settings table.
/// 32 random bytes, from two v4 UUIDs.
pub fn signing_key(conn: &Connection) -> rusqlite::Result<Vec<u8>> {
    let existing: Option<String> = conn
        .query_row("SELECT value FROM settings WHERE key = ?1", params![SETTINGS_KEY], |r| r.get(0))
        .optional()?;
    if let Some(hex) = existing {
        return from_hex(&hex)
            .filter(|k| k.len() == 32)
            .ok_or_else(|| rusqlite::Error::InvalidQuery);
    }
    let mut key = Vec::with_capacity(32);
    key.extend_from_slice(uuid::Uuid::new_v4().as_bytes());
    key.extend_from_slice(uuid::Uuid::new_v4().as_bytes());
    conn.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)",
        params![SETTINGS_KEY, to_hex(&key)],
    )?;
    Ok(key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    #[test]
    fn hmac_matches_rfc4231_test_case_1() {
        let key = [0x0bu8; 20];
        let mac = hmac_sha256(&key, b"Hi There");
        assert_eq!(
            to_hex(&mac),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
    }

    #[test]
    fn hmac_matches_rfc4231_test_case_2() {
        let mac = hmac_sha256(b"Jefe", b"what do ya want for nothing?");
        assert_eq!(
            to_hex(&mac),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn signed_payload_opens_and_tampering_fails() {
        let key = b"0123456789abcdef0123456789abcdef";
        let token = sign(key, "new@tpt.local\nmember\n100\nid");
        assert_eq!(open(key, &token).as_deref(), Some("new@tpt.local\nmember\n100\nid"));

        // Change one hex digit of the payload.
        let (payload, mac) = token.split_once('.').unwrap();
        let mut bad_payload = payload.to_string();
        let first = bad_payload.remove(0);
        bad_payload.insert(0, if first == '0' { '1' } else { '0' });
        assert!(open(key, &format!("{bad_payload}.{mac}")).is_none());

        // Wrong key, and a malformed token.
        assert!(open(b"another key entirely, 32 bytes long", &token).is_none());
        assert!(open(key, "not-a-token").is_none());
        assert!(open(key, "zz.zz").is_none());
    }

    #[test]
    fn key_is_created_once_and_persists() {
        let conn = Connection::open_in_memory().unwrap();
        db::init(&conn).unwrap();
        let first = signing_key(&conn).unwrap();
        let second = signing_key(&conn).unwrap();
        assert_eq!(first.len(), 32);
        assert_eq!(first, second);
    }
}
