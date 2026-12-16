//! Session cookie and auth guard (spec section 6, "Session Creation" and "Access").
//!
//! The cookie is HttpOnly and lasts 24 hours. A request without a valid,
//! unexpired session gets 401.

use crate::db::Db;
use rusqlite::{params, Connection, OptionalExtension, Result};
use std::convert::Infallible;
use warp::{http::StatusCode, Filter, Rejection, Reply};

pub const COOKIE_NAME: &str = "tpt_session";
pub const SESSION_LIFETIME_SECS: i64 = 24 * 60 * 60;

#[derive(Debug)]
pub struct Unauthorized;

impl warp::reject::Reject for Unauthorized {}

pub fn now() -> i64 {
    crate::clock::now_unix()
}

/// 244 random bits, as two v4 UUIDs without hyphens.
pub fn new_token() -> String {
    format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple())
}

/// SHA-256 of a token, lower-case hex. Invite and bot tokens are stored only in this form.
pub fn token_hash(token: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(token.as_bytes()))
}

/// Stores a new session for the user and returns its token.
pub fn create_session(conn: &Connection, user_id: &str, mesh_ip: &str, now: i64) -> Result<String> {
    let token = new_token();
    conn.execute(
        "INSERT INTO sessions (id, user_id, mesh_ip, created_at, expires_at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![token_hash(&token), user_id, mesh_ip, now, now + SESSION_LIFETIME_SECS],
    )?;
    Ok(token)
}

/// The Set-Cookie value. Secure is not set because the MVP serves plain HTTP over the mesh tunnel.
pub fn session_cookie(token: &str) -> String {
    format!("{COOKIE_NAME}={token}; HttpOnly; SameSite=Strict; Path=/; Max-Age={SESSION_LIFETIME_SECS}")
}

/// A reply that sets the session cookie.
pub fn cookie_reply(token: &str) -> impl Reply {
    warp::reply::with_header(warp::reply(), "set-cookie", session_cookie(token))
}

/// The user id and mesh IP for a live session, or None when the token is unknown or expired.
pub fn session_for_token(conn: &Connection, token: &str, now: i64) -> Result<Option<(String, String)>> {
    conn.query_row(
        "SELECT user_id, mesh_ip FROM sessions WHERE id = ?1 AND expires_at > ?2",
        params![token_hash(token), now],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .optional()
}

/// Extracts the user id and the mesh IP the session was issued to.
/// Rejects with Unauthorized when there is no live session.
pub fn require_session_with_ip(db: Db) -> impl Filter<Extract = ((String, String),), Error = Rejection> + Clone {
    warp::cookie::optional::<String>(COOKIE_NAME).and_then(move |token: Option<String>| {
        let db = db.clone();
        async move {
            let token = token.ok_or_else(|| warp::reject::custom(Unauthorized))?;
            let conn = db.lock().unwrap();
            session_for_token(&conn, &token, now())
                .ok()
                .flatten()
                .ok_or_else(|| warp::reject::custom(Unauthorized))
        }
    })
}

/// Extracts the user id from the session cookie. Rejects with Unauthorized otherwise.
/// Every guarded HTTP route needs the session cookie and the bound device (?node= or x-tpt-node).
pub fn require_session(db: Db) -> impl Filter<Extract = (String,), Error = Rejection> + Clone {
    require_bound_session_with_ip(db).map(|(user, _ip): (String, String)| user)
}

/// Failed sign-in attempts are counted per client address in a sliding window.
/// Accept and dev login refuse further tries once the limit is reached.
const ATTEMPT_LIMIT: usize = 20;
const ATTEMPT_WINDOW_SECS: i64 = 15 * 60;

static ATTEMPTS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, Vec<i64>>>> =
    std::sync::OnceLock::new();

/// Records an attempt from `key` (a client address). False when the key is over the limit.
pub fn allow_attempt(key: &str, now: i64) -> bool {
    let map = ATTEMPTS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    let mut map = map.lock().unwrap();
    let hits = map.entry(key.to_string()).or_default();
    hits.retain(|t| now - *t < ATTEMPT_WINDOW_SECS);
    if hits.len() >= ATTEMPT_LIMIT {
        return false;
    }
    hits.push(now);
    true
}

/// Device binding: the internal version of the mesh node check (spec 5A) and the mesh key
/// binding (spec 5B). Each browser keeps a random node ID in local storage. The server keeps
/// only its SHA-256, on one user. A user has one device, and a device belongs to one user.
/// The WebSocket and the heartbeat need the session cookie AND the bound node ID (?node=...).
pub fn valid_node_id(id: &str) -> bool {
    (16..=128).contains(&id.len()) && id.chars().all(|c| c.is_ascii_graphic())
}

/// Binds this device to the user. Returns Ok(false) if the user has a different device, or the
/// device already belongs to another user. Binding the same device again is fine.
pub fn bind_node(conn: &Connection, user_id: &str, node_id: &str) -> Result<bool> {
    let hash = token_hash(node_id);
    let current: Option<String> =
        conn.query_row("SELECT mesh_node_hash FROM users WHERE id = ?1", params![user_id], |r| r.get(0))?;
    match current {
        Some(existing) => Ok(existing == hash),
        None => match conn.execute(
            "UPDATE users SET mesh_node_hash = ?1 WHERE id = ?2 AND mesh_node_hash IS NULL",
            params![hash, user_id],
        ) {
            Ok(n) => Ok(n == 1),
            // The unique index refuses a device that is already bound to another user.
            Err(rusqlite::Error::SqliteFailure(e, _)) if e.code == rusqlite::ErrorCode::ConstraintViolation => Ok(false),
            Err(e) => Err(e),
        },
    }
}

/// True when this device is the one bound to the user.
pub fn node_matches(conn: &Connection, user_id: &str, node_id: &str) -> Result<bool> {
    let current: Option<Option<String>> = conn
        .query_row("SELECT mesh_node_hash FROM users WHERE id = ?1", params![user_id], |r| r.get(0))
        .optional()?;
    Ok(current.flatten() == Some(token_hash(node_id)))
}

/// Reads the device ID: the x-tpt-node header, or ?node=... in the query string (browser
/// downloads cannot set headers). Missing means None. Never rejects.
fn node_query() -> impl Filter<Extract = (Option<String>,), Error = Rejection> + Clone {
    let from_query = warp::query::<std::collections::HashMap<String, String>>()
        .map(|q: std::collections::HashMap<String, String>| q.get("node").cloned())
        .or(warp::any().map(|| None::<String>))
        .unify();
    warp::header::optional::<String>("x-tpt-node")
        .and(from_query)
        .map(|header: Option<String>, query: Option<String>| header.or(query))
}

/// Like require_session_with_ip, and also needs the bound device's node ID in ?node=.
/// Rejects with Unauthorized if the node is missing or is not the one bound to the user.
pub fn require_bound_session_with_ip(db: Db) -> impl Filter<Extract = ((String, String),), Error = Rejection> + Clone {
    require_session_with_ip(db.clone()).and(node_query()).and_then(
        move |(user, ip): (String, String), node: Option<String>| {
            let db = db.clone();
            async move {
                let node = node.ok_or_else(|| warp::reject::custom(Unauthorized))?;
                let conn = db.lock().unwrap();
                match node_matches(&conn, &user, &node) {
                    Ok(true) => Ok((user, ip)),
                    _ => Err(warp::reject::custom(Unauthorized)),
                }
            }
        },
    )
}

/// Turns Unauthorized into 401, an oversized body into 413, a missing route into 404,
/// and anything else from a malformed request into 400.
pub async fn handle_rejection(err: Rejection) -> std::result::Result<impl Reply, Infallible> {
    let code = if err.find::<Unauthorized>().is_some() {
        StatusCode::UNAUTHORIZED
    } else if err.find::<warp::reject::PayloadTooLarge>().is_some() {
        StatusCode::PAYLOAD_TOO_LARGE
    } else if err.is_not_found() {
        StatusCode::NOT_FOUND
    } else {
        StatusCode::BAD_REQUEST
    };
    Ok(warp::reply::with_status("", code))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn setup() -> Db {
        let conn = Connection::open_in_memory().unwrap();
        crate::db::init(&conn).unwrap();
        conn.execute(
            "INSERT INTO users (id, email, role, created_at) VALUES ('u1', 'a@example.test', 'member', '2026-12-09T00:00:00Z')",
            [],
        )
        .unwrap();
        Arc::new(Mutex::new(conn))
    }

    fn app(db: Db) -> impl Filter<Extract = impl Reply, Error = Infallible> + Clone {
        require_session(db)
            .map(|user_id: String| user_id)
            .recover(handle_rejection)
    }

    #[test]
    fn session_cookie_is_http_only() {
        let cookie = session_cookie("abc");
        assert!(cookie.starts_with("tpt_session=abc;"));
        assert!(cookie.contains("HttpOnly"));
        assert!(cookie.contains("SameSite=Strict"));
        assert!(cookie.contains("Max-Age=86400"));
    }

    #[tokio::test]
    async fn valid_session_gets_http_only_cookie_and_is_accepted() {
        let db = setup();
        let token = create_session(&db.lock().unwrap(), "u1", "100.64.0.7", now()).unwrap();
        assert!(bind_node(&db.lock().unwrap(), "u1", "device-auth-test-0001").unwrap());

        // The cookie reply carries the HttpOnly Set-Cookie header.
        let login = {
            let token = token.clone();
            warp::any().map(move || cookie_reply(&token))
        };
        let reply = warp::test::request().reply(&login).await;
        let set_cookie = reply.headers().get("set-cookie").unwrap().to_str().unwrap().to_string();
        assert!(set_cookie.contains("HttpOnly"), "set-cookie was {set_cookie}");

        // The cookie alone is not enough: the device must be bound and sent.
        let res = warp::test::request()
            .header("cookie", format!("tpt_session={token}"))
            .reply(&app(db.clone()))
            .await;
        assert_eq!(res.status(), 401);

        // A request that presents that cookie and the bound device gets through.
        let res = warp::test::request()
            .header("cookie", format!("tpt_session={token}"))
            .header("x-tpt-node", "device-auth-test-0001")
            .reply(&app(db))
            .await;
        assert_eq!(res.status(), 200);
        assert_eq!(res.body(), "u1");
    }

    #[tokio::test]
    async fn request_without_session_gets_401() {
        let db = setup();
        let res = warp::test::request().reply(&app(db)).await;
        assert_eq!(res.status(), 401);
    }

    #[tokio::test]
    async fn unknown_or_expired_session_gets_401() {
        let db = setup();
        let res = warp::test::request()
            .header("cookie", "tpt_session=not-a-real-token")
            .reply(&app(db.clone()))
            .await;
        assert_eq!(res.status(), 401);

        // A session that expired one second ago is refused.
        let expired = create_session(&db.lock().unwrap(), "u1", "100.64.0.7", now() - SESSION_LIFETIME_SECS - 1).unwrap();
        let res = warp::test::request()
            .header("cookie", format!("tpt_session={expired}"))
            .reply(&app(db))
            .await;
        assert_eq!(res.status(), 401);
    }
}

#[cfg(test)]
mod node_tests {
    use super::*;

    fn conn_with_users() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        crate::db::init(&conn).unwrap();
        conn.execute_batch(
            "INSERT INTO users (id, email, role, created_at) VALUES
             ('u1', 'one@tpt.local', 'member', 'x'), ('u2', 'two@tpt.local', 'member', 'x');",
        )
        .unwrap();
        conn
    }

    #[test]
    fn device_ids_must_be_long_enough_and_printable() {
        assert!(valid_node_id("0123456789abcdef"));
        assert!(!valid_node_id("short"));
        assert!(!valid_node_id("0123456789abcdef with a space"));
        assert!(!valid_node_id(&"a".repeat(129)));
    }

    #[test]
    fn a_user_has_one_device_and_a_device_has_one_user() {
        let conn = conn_with_users();
        let dev_a = "device-aaaaaaaaaaaaaaaa";
        let dev_b = "device-bbbbbbbbbbbbbbbb";

        assert!(bind_node(&conn, "u1", dev_a).unwrap());
        assert!(bind_node(&conn, "u1", dev_a).unwrap(), "the same device binds again");
        assert!(!bind_node(&conn, "u1", dev_b).unwrap(), "u1 already has a device");
        assert!(!bind_node(&conn, "u2", dev_a).unwrap(), "dev_a already belongs to u1");

        assert!(node_matches(&conn, "u1", dev_a).unwrap());
        assert!(!node_matches(&conn, "u1", dev_b).unwrap());
        assert!(!node_matches(&conn, "u2", dev_a).unwrap(), "an unbound user matches nothing");
    }

    #[test]
    fn the_stored_value_is_a_hash_not_the_device_id() {
        let conn = conn_with_users();
        let dev = "device-cccccccccccccccc";
        bind_node(&conn, "u1", dev).unwrap();
        let stored: String = conn
            .query_row("SELECT mesh_node_hash FROM users WHERE id = 'u1'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(stored.len(), 64);
        assert!(!stored.contains(dev));
    }

    #[test]
    fn session_tokens_are_stored_hashed() {
        let conn = conn_with_users();
        let token = create_session(&conn, "u1", "100.64.0.7", 1_800_000_000).unwrap();
        let raw: i64 = conn
            .query_row("SELECT COUNT(*) FROM sessions WHERE id = ?1", params![token], |r| r.get(0))
            .unwrap();
        let hashed: i64 = conn
            .query_row("SELECT COUNT(*) FROM sessions WHERE id = ?1", params![token_hash(&token)], |r| r.get(0))
            .unwrap();
        assert_eq!((raw, hashed), (0, 1));
        assert!(session_for_token(&conn, &token, 1_800_000_001).unwrap().is_some());
    }

    #[test]
    fn sign_in_attempts_are_limited_per_address() {
        let key = "198.51.100.77-limit-test";
        for _ in 0..ATTEMPT_LIMIT {
            assert!(allow_attempt(key, 1_800_000_000));
        }
        assert!(!allow_attempt(key, 1_800_000_000), "the 21st attempt in the window is refused");
        assert!(allow_attempt("198.51.100.78-limit-test", 1_800_000_000), "other addresses are not affected");
        assert!(allow_attempt(key, 1_800_000_000 + ATTEMPT_WINDOW_SECS), "the window slides");
    }
}
