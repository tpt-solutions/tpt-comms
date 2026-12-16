//! Magic link token validation (spec section 5B and section 6, "Validation").
//!
//! The spec puts this check in tpt-identity: an Ed25519-signed JWT with a 15-minute
//! expiry. The external repo does not provide that contract, so this server issues
//! and checks its own tokens instead (see decisions.md). A token is
//! `signing::sign(key, "email\nrole\nissued_at\njti")`. `DbIdentity` checks the
//! signature, the expiry, and the invites row. The row makes each token single use
//! and lets an admin's failed send be undone by deleting it. The stub used in the
//! tests is kept so the T6 done-when tests still hold.

use crate::auth::token_hash;
use crate::db::Db;
use crate::signing;
use rusqlite::{params, Connection, OptionalExtension};

/// Magic links expire after 15 minutes (spec section 5B).
pub const INVITE_LIFETIME_SECS: i64 = 15 * 60;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invite {
    pub email: String,
    pub role: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum InviteError {
    /// The token was not issued, or it was changed after issue.
    Tampered,
    /// More than 15 minutes have passed since issue.
    Expired,
    /// The token was already used once. Magic links are single-use.
    Reused,
}

/// Validates a magic link token. Implemented by the real tpt-identity client later.
pub trait IdentityClient {
    fn validate(&self, token: &str, now: i64) -> Result<Invite, InviteError>;
}

/// Validates invites issued by this server, stored in the invites table.
pub struct DbIdentity {
    pub db: Db,
}

impl IdentityClient for DbIdentity {
    fn validate(&self, token: &str, now: i64) -> Result<Invite, InviteError> {
        let conn = self.db.lock().unwrap();
        let key = signing::signing_key(&conn).map_err(|_| InviteError::Tampered)?;
        let payload = signing::open(&key, token).ok_or(InviteError::Tampered)?;
        let (email, role, issued_at) = parse_payload(&payload).ok_or(InviteError::Tampered)?;
        if now - issued_at > INVITE_LIFETIME_SECS {
            return Err(InviteError::Expired);
        }
        // The row must exist: it is deleted if the mail never left, and that makes the token dead.
        let row: Option<Option<i64>> = conn
            .query_row(
                "SELECT used_at FROM invites WHERE token_hash = ?1",
                params![token_hash(token)],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten();
        let used_at = row.ok_or(InviteError::Tampered)?;
        if used_at.is_some() {
            return Err(InviteError::Reused);
        }
        // The WHERE clause makes the claim atomic: a concurrent accept cannot also succeed.
        let claimed = conn
            .execute(
                "UPDATE invites SET used_at = ?1 WHERE token_hash = ?2 AND used_at IS NULL",
                params![now, token_hash(token)],
            )
            .unwrap_or(0);
        if claimed != 1 {
            return Err(InviteError::Reused);
        }
        Ok(Invite { email, role })
    }
}

/// Splits the signed payload into (email, role, issued_at). The jti is kept only to make each token unique.
fn parse_payload(payload: &str) -> Option<(String, String, i64)> {
    let mut parts = payload.splitn(4, '\n');
    let email = parts.next()?.to_string();
    let role = parts.next()?.to_string();
    let issued_at = parts.next()?.parse::<i64>().ok()?;
    parts.next()?; // jti must be present
    Some((email, role, issued_at))
}

/// Creates a signed invite token for `email` and records it as unused. Returns the token.
pub fn issue_token(
    conn: &Connection,
    issued_by: &str,
    email: &str,
    role: &str,
    now: i64,
) -> rusqlite::Result<String> {
    let key = signing::signing_key(conn)?;
    let jti = uuid::Uuid::new_v4().simple().to_string();
    let token = signing::sign(&key, &format!("{email}\n{role}\n{now}\n{jti}"));
    conn.execute(
        "INSERT INTO invites (token_hash, email, role, issued_by, issued_at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![token_hash(&token), email, role, issued_by, now],
    )?;
    Ok(token)
}

/// Deletes an invite row. Used when the mail cannot be sent, so the link never works.
pub fn revoke_token(conn: &Connection, token: &str) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM invites WHERE token_hash = ?1", params![token_hash(token)])?;
    Ok(())
}

/// Simple in-memory stand-in, used only by the tests in this module.
#[cfg(test)]
mod stub {
    use super::*;
    use crate::auth::new_token;
    use std::collections::HashMap;
    use std::sync::Mutex;

    struct Issued {
        invite: Invite,
        issued_at: i64,
        used: bool,
    }

    #[derive(Default)]
    pub struct StubIdentity {
        issued: Mutex<HashMap<String, Issued>>,
    }

    impl StubIdentity {
        pub fn new() -> Self {
            Self::default()
        }

        /// Issues a magic link token for the email and role.
        pub fn issue(&self, email: &str, role: &str, now: i64) -> String {
            let token = new_token();
            self.issued.lock().unwrap().insert(
                token.clone(),
                Issued {
                    invite: Invite { email: email.to_string(), role: role.to_string() },
                    issued_at: now,
                    used: false,
                },
            );
            token
        }
    }

    impl IdentityClient for StubIdentity {
        fn validate(&self, token: &str, now: i64) -> Result<Invite, InviteError> {
            let mut issued = self.issued.lock().unwrap();
            let entry = issued.get_mut(token).ok_or(InviteError::Tampered)?;
            if now - entry.issued_at > INVITE_LIFETIME_SECS {
                return Err(InviteError::Expired);
            }
            if entry.used {
                return Err(InviteError::Reused);
            }
            entry.used = true;
            Ok(entry.invite.clone())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::stub::StubIdentity;
    use super::*;

    const T0: i64 = 1_800_000_000;

    #[test]
    fn valid_token_within_15_minutes_is_accepted() {
        assert_eq!(INVITE_LIFETIME_SECS, 900);
        let stub = StubIdentity::new();
        let token = stub.issue("new@example.test", "member", T0);
        let invite = stub.validate(&token, T0 + INVITE_LIFETIME_SECS).unwrap();
        assert_eq!(invite, Invite { email: "new@example.test".into(), role: "member".into() });
    }

    #[test]
    fn token_expired_rejected() {
        let stub = StubIdentity::new();
        let token = stub.issue("new@example.test", "member", T0);
        assert_eq!(stub.validate(&token, T0 + INVITE_LIFETIME_SECS + 1), Err(InviteError::Expired));
    }

    #[test]
    fn token_tampered_rejected() {
        let stub = StubIdentity::new();
        let token = stub.issue("new@example.test", "member", T0);

        // Change one character. The original must still work afterwards.
        let mut bad = token.clone();
        let last = bad.pop().unwrap();
        bad.push(if last == '0' { '1' } else { '0' });
        assert_eq!(stub.validate(&bad, T0), Err(InviteError::Tampered));
        assert!(stub.validate(&token, T0).is_ok());
    }

    #[test]
    fn token_reused_rejected() {
        let stub = StubIdentity::new();
        let token = stub.issue("new@example.test", "member", T0);
        assert!(stub.validate(&token, T0).is_ok());
        assert_eq!(stub.validate(&token, T0), Err(InviteError::Reused));
    }

    #[test]
    fn db_invites_follow_the_same_rules() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::init(&conn).unwrap();
        conn.execute_batch(
            "INSERT INTO users (id, email, role, created_at) VALUES ('admin', 'admin@tpt.local', 'admin', '2026-12-10T00:00:00Z');",
        )
        .unwrap();
        let db: Db = std::sync::Arc::new(std::sync::Mutex::new(conn));
        let identity = DbIdentity { db: db.clone() };

        let good = issue_token(&db.lock().unwrap(), "admin", "new@tpt.local", "member", T0).unwrap();
        let expired = issue_token(&db.lock().unwrap(), "admin", "old@tpt.local", "member", T0).unwrap();
        let revoked = issue_token(&db.lock().unwrap(), "admin", "gone@tpt.local", "member", T0).unwrap();
        revoke_token(&db.lock().unwrap(), &revoked).unwrap();

        // Changed text fails the signature check.
        let bad = format!("{good}x");
        assert_eq!(identity.validate(&bad, T0), Err(InviteError::Tampered));
        // A correctly signed token that was never recorded (or was revoked) is refused.
        assert_eq!(identity.validate(&revoked, T0), Err(InviteError::Tampered));
        // A token signed with another key is refused.
        let other_key = signing::sign(b"a different key of at least 32 bytes", "x\nmember\n1\nj");
        assert_eq!(identity.validate(&other_key, T0), Err(InviteError::Tampered));

        assert_eq!(identity.validate(&expired, T0 + INVITE_LIFETIME_SECS + 1), Err(InviteError::Expired));
        assert_eq!(
            identity.validate(&good, T0 + 1).unwrap(),
            Invite { email: "new@tpt.local".into(), role: "member".into() }
        );
        assert_eq!(identity.validate(&good, T0 + 2), Err(InviteError::Reused));

        // Only the hash is stored, never the token itself.
        let stored: i64 = db
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM invites WHERE token_hash = ?1", params![good], |r| r.get(0))
            .unwrap();
        assert_eq!(stored, 0);
    }
}
