//! Magic link token validation (spec section 5B and section 6, "Validation").
//!
//! The real check belongs to tpt-identity: an Ed25519-signed JWT with a
//! 15-minute expiry. That endpoint is not built yet, and the approved
//! manifest has no signature crate. So this module puts validation behind
//! a trait, and the tests use StubIdentity, an in-memory registry of issued
//! tokens. The stub checks that a token was issued and that it is unused.
//! It does not check a signature.

// No route calls this module yet. It is kept and tested so the tpt-identity client
// can replace the stub without changing callers. Remove this when a route uses it.
#![allow(dead_code)]

use crate::auth::new_token;
use std::collections::HashMap;
use std::sync::Mutex;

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

struct Issued {
    invite: Invite,
    issued_at: i64,
    used: bool,
}

/// Stub for tpt-identity. Holds issued tokens in memory.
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

#[cfg(test)]
mod tests {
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
}
