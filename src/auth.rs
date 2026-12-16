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
        params![token, user_id, mesh_ip, now, now + SESSION_LIFETIME_SECS],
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
        params![token, now],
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
pub fn require_session(db: Db) -> impl Filter<Extract = (String,), Error = Rejection> + Clone {
    require_session_with_ip(db).map(|(user, _ip): (String, String)| user)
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

        // The cookie reply carries the HttpOnly Set-Cookie header.
        let login = {
            let token = token.clone();
            warp::any().map(move || cookie_reply(&token))
        };
        let reply = warp::test::request().reply(&login).await;
        let set_cookie = reply.headers().get("set-cookie").unwrap().to_str().unwrap().to_string();
        assert!(set_cookie.contains("HttpOnly"), "set-cookie was {set_cookie}");

        // A request that presents that cookie gets through.
        let res = warp::test::request()
            .header("cookie", format!("tpt_session={token}"))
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
