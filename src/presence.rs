//! Presence from the tpt-mesh heartbeat (spec section 4, "Real-time Presence").
//!
//! A member is online while their mesh node keeps sending heartbeats. The real
//! heartbeat comes from the tpt-mesh status endpoint, which is not built yet.
//! Until then, the caller records heartbeats here (the stub). A member with no
//! heartbeat for more than 30 seconds is offline.

use std::collections::HashMap;
use std::sync::Mutex;

/// Seconds without a heartbeat before a member counts as offline (default from the decisions log).
pub const PRESENCE_TIMEOUT_SECS: i64 = 30;

#[derive(Default)]
pub struct Presence {
    last_heartbeat: Mutex<HashMap<String, i64>>,
}

impl Presence {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a heartbeat for the user at the given time (unix seconds).
    pub fn record_heartbeat(&self, user: &str, now: i64) {
        self.last_heartbeat.lock().unwrap().insert(user.to_string(), now);
    }

    /// True when the user's last heartbeat is no more than 30 seconds old.
    pub fn is_online(&self, user: &str, now: i64) -> bool {
        self.last_heartbeat
            .lock()
            .unwrap()
            .get(user)
            .map(|&last| now - last <= PRESENCE_TIMEOUT_SECS)
            .unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: i64 = 1_800_000_000;

    #[test]
    fn member_goes_offline_after_30s_without_heartbeat() {
        let presence = Presence::new();
        presence.record_heartbeat("alice", T0);

        assert!(presence.is_online("alice", T0));
        assert!(presence.is_online("alice", T0 + 30), "still online at exactly 30 seconds");
        assert!(!presence.is_online("alice", T0 + 31), "offline after 30 seconds with no heartbeat");

        // A new heartbeat brings them back online.
        presence.record_heartbeat("alice", T0 + 40);
        assert!(presence.is_online("alice", T0 + 41));

        // A member who never sent a heartbeat is offline.
        assert!(!presence.is_online("bob", T0));
    }
}
