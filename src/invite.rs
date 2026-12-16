//! Magic link token validation (spec section 5B and section 6, "Validation").
//!
//! The real check belongs to tpt-identity: an Ed25519-signed JWT with a
//! 15-minute expiry. Until that exists, invites are issued by an admin on this
//! server and stored in the invites table (see invites.rs). `DbIdentity` checks
//! them against that table. It does not check a signature. The stub used in the
//! tests is kept so the T6 done-when tests still hold.

use crate::auth::{new_token, token_hash};
use crate::db::Db;
use rusqlite::{params, OptionalExtension};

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
        let row: Option<(String, String, i64, Option<i64>)> = conn
            .query_row(
                "SELECT email, role, issued_at, used_at FROM invites WHERE token_hash = ?1",
                params![token_hash(token)],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()
            .ok()
            .flatten();
        let (email, role, issued_at, used_at) = row.ok_or(InviteError::Tampered)?;
        if now - issued_at > INVITE_LIFETIME_SECS {
            return Err(InviteError::Expired);
        }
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

/// Stores a new invite for `email` and returns the token. The token is shown once; only its hash is kept.
pub fn store_invite(
    conn: &rusqlite::Connection,
    issued_by: &str,
    email: &str,
    role: &str,
    now: i64,
) -> rusqlite::Result<String> {
    let token = new_token();
    conn.execute(
        "INSERT INTO invites (token_hash, email, role, issued_by, issued_at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![token_hash(&token), email, role, issued_by, now],
    )?;
    Ok(token)
}

/// Simple in-memory stand-in, used only by the tests in this module.
#[cfg(test)]
mod stub {
    use super::*;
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

        let good = store_invite(&db.lock().unwrap(), "admin", "new@tpt.local", "member", T0).unwrap();
        let expired = store_invite(&db.lock().unwrap(), "admin", "old@tpt.local", "member", T0).unwrap();
        let bad = format!("{good}x");

        assert_eq!(identity.validate(&bad, T0), Err(InviteError::Tampered));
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
