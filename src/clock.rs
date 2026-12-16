//! Current time helpers, using the `time` crate (MIT OR Apache-2.0, consumed as MIT).
//! Replaces chrono, which is unmaintained (RUSTSEC-2026-0543).

use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

/// Current UTC time as an RFC 3339 string, for example 2026-12-16T01:10:05.179863Z.
pub fn now_rfc3339() -> String {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .expect("RFC 3339 formatting of a valid UTC time cannot fail")
}

/// Current UTC time as seconds since the Unix epoch.
pub fn now_unix() -> i64 {
    OffsetDateTime::now_utc().unix_timestamp()
}
