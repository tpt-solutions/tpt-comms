//! Admin invite links (spec sections 5B and 6), until tpt-identity and tpt-swarm send the email.
//!
//! - POST /api/invites {"email", "role"}  admin only. Returns 201 {"token", "path"}.
//!   The admin sends the link to the person. `path` is "/?invite=<token>".
//! - POST /api/invites/accept {"token"}   no session. Validates the invite (15 minutes, once),
//!   creates the user if needed, joins #general, and sets the session cookie.
//!
//! Errors: 400 bad email or role, 401 not a valid token, 403 not an admin,
//! 410 expired or already used.

use crate::api::is_admin;
use crate::auth::{now, require_session, session_cookie};
use crate::auth::create_session;
use crate::db::Db;
use crate::invite::{store_invite, DbIdentity, IdentityClient, InviteError};
use crate::routes::{json_with, status_only};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::convert::Infallible;
use std::net::SocketAddr;
use warp::http::StatusCode;
use warp::reply::Response;
use warp::{Filter, Reply};

#[derive(Deserialize)]
struct IssueBody {
    email: String,
    role: String,
}

#[derive(Deserialize)]
struct AcceptBody {
    token: String,
}

#[derive(Serialize)]
struct Issued {
    token: String,
    path: String,
}

fn with_db(db: Db) -> impl Filter<Extract = (Db,), Error = Infallible> + Clone {
    warp::any().map(move || db.clone())
}

/// Creates an invite. Admins only. The email must look like an address, and the role must be admin or member.
pub fn issue(conn: &Connection, actor: &str, email: &str, role: &str, now: i64) -> Result<String, StatusCode> {
    if !is_admin(conn, actor)? {
        return Err(StatusCode::FORBIDDEN);
    }
    let email = email.trim().to_lowercase();
    let plausible = email.len() <= 254 && email.split_once('@').is_some_and(|(local, domain)| {
        !local.is_empty() && domain.contains('.') && !domain.starts_with('.') && !domain.ends_with('.')
    });
    if !plausible {
        return Err(StatusCode::BAD_REQUEST);
    }
    if role != "admin" && role != "member" {
        return Err(StatusCode::BAD_REQUEST);
    }
    store_invite(conn, actor, &email, role, now).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

/// Accepts an invite. Returns the user's email and the new session token.
pub fn accept(db: &Db, token: &str, mesh_ip: &str, now: i64) -> Result<(String, String), StatusCode> {
    let invite = DbIdentity { db: db.clone() }.validate(token, now).map_err(|e| match e {
        InviteError::Tampered => StatusCode::UNAUTHORIZED,
        InviteError::Expired | InviteError::Reused => StatusCode::GONE,
    })?;
    let conn = db.lock().unwrap();
    let existing: Option<String> = conn
        .query_row("SELECT id FROM users WHERE email = ?1", params![invite.email], |r| r.get(0))
        .optional()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let user_id = match existing {
        Some(id) => id,
        None => {
            let id = uuid::Uuid::new_v4().to_string();
            conn.execute(
                "INSERT INTO users (id, email, role, created_at) VALUES (?1, ?2, ?3, ?4)",
                params![id, invite.email, invite.role, crate::clock::now_rfc3339()],
            )
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
            id
        }
    };
    conn.execute(
        "INSERT OR IGNORE INTO memberships (user_id, channel_id)
         SELECT ?1, id FROM channels WHERE name = 'general'",
        params![user_id],
    )
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let session = create_session(&conn, &user_id, mesh_ip, now).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok((invite.email, session))
}

#[derive(Serialize)]
struct Accepted {
    email: String,
}

/// The invite routes. Issuing needs a session. Accepting needs only the token.
pub fn routes(db: Db) -> warp::filters::BoxedFilter<(Response,)> {
    let issue_route = warp::post()
        .and(warp::path!("api" / "invites"))
        .and(require_session(db.clone()))
        .and(warp::body::json::<IssueBody>())
        .and(with_db(db.clone()))
        .map(|uid: String, body: IssueBody, db: Db| {
            let conn = db.lock().unwrap();
            match issue(&conn, &uid, &body.email, &body.role, now()) {
                Ok(token) => {
                    let path = format!("/?invite={token}");
                    json_with(StatusCode::CREATED, &Issued { token, path })
                }
                Err(code) => status_only(code),
            }
        })
        .boxed();

    let accept_route = warp::post()
        .and(warp::path!("api" / "invites" / "accept"))
        .and(warp::addr::remote())
        .and(warp::body::json::<AcceptBody>())
        .and(with_db(db))
        .map(|remote: Option<SocketAddr>, body: AcceptBody, db: Db| {
            let ip = remote.map(|a| a.ip().to_string()).unwrap_or_else(|| "unknown".into());
            match accept(&db, &body.token, &ip, now()) {
                Ok((email, session)) => {
                    let reply = warp::reply::with_header(
                        json_with(StatusCode::OK, &Accepted { email }),
                        "set-cookie",
                        session_cookie(&session),
                    );
                    reply.into_response()
                }
                Err(code) => status_only(code),
            }
        })
        .boxed();

    issue_route.or(accept_route).unify().boxed()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::session_for_token;
    use crate::db;
    use std::sync::{Arc, Mutex};

    const T0: i64 = 1_800_000_000;

    fn setup() -> Db {
        let conn = Connection::open_in_memory().unwrap();
        db::init(&conn).unwrap();
        crate::server::seed(&conn, "admin@tpt.local").unwrap();
        conn.execute_batch(
            "INSERT INTO users (id, email, role, created_at) VALUES ('m1', 'member@tpt.local', 'member', '2026-12-10T00:00:00Z');",
        )
        .unwrap();
        Arc::new(Mutex::new(conn))
    }

    fn admin_id(db: &Db) -> String {
        db.lock()
            .unwrap()
            .query_row("SELECT id FROM users WHERE email = 'admin@tpt.local'", [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn only_admins_issue_and_the_email_and_role_are_checked() {
        let db = setup();
        let admin = admin_id(&db);
        let conn = db.lock().unwrap();
        assert_eq!(issue(&conn, "m1", "new@tpt.local", "member", T0), Err(StatusCode::FORBIDDEN));
        assert_eq!(issue(&conn, &admin, "not-an-email", "member", T0), Err(StatusCode::BAD_REQUEST));
        assert_eq!(issue(&conn, &admin, "new@tpt.local", "owner", T0), Err(StatusCode::BAD_REQUEST));
        assert!(issue(&conn, &admin, " New@TPT.local ", "member", T0).is_ok());
    }

    #[test]
    fn accepting_creates_the_user_joins_general_and_gives_a_session_once() {
        let db = setup();
        let admin = admin_id(&db);
        let token = issue(&db.lock().unwrap(), &admin, "new@tpt.local", "member", T0).unwrap();

        let (email, session) = accept(&db, &token, "100.64.0.20", T0 + 60).unwrap();
        assert_eq!(email, "new@tpt.local");
        let conn = db.lock().unwrap();
        let (user_id, role): (String, String) = conn
            .query_row("SELECT id, role FROM users WHERE email = 'new@tpt.local'", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!(role, "member");
        let in_general: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM memberships m JOIN channels c ON c.id = m.channel_id
                 WHERE m.user_id = ?1 AND c.name = 'general'",
                params![user_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(in_general, 1);
        assert_eq!(session_for_token(&conn, &session, T0 + 61).unwrap(), Some((user_id, "100.64.0.20".into())));
        drop(conn);

        // The same link cannot be used again.
        assert_eq!(accept(&db, &token, "100.64.0.20", T0 + 62), Err(StatusCode::GONE));
    }

    #[tokio::test]
    async fn accept_route_sets_a_session_cookie_over_http() {
        let db = setup();
        let admin = admin_id(&db);
        let token = issue(&db.lock().unwrap(), &admin, "web@tpt.local", "member", crate::auth::now()).unwrap();
        let routes = routes(db.clone());
        let r = warp::test::request()
            .method("POST")
            .path("/api/invites/accept")
            .json(&serde_json::json!({ "token": token }))
            .reply(&routes)
            .await;
        assert_eq!(r.status(), 200);
        let cookie = r.headers()["set-cookie"].to_str().unwrap();
        assert!(cookie.contains("HttpOnly") && cookie.starts_with("tpt_session="));
    }

    #[test]
    fn expired_and_unknown_tokens_are_refused() {
        let db = setup();
        let admin = admin_id(&db);
        let token = issue(&db.lock().unwrap(), &admin, "late@tpt.local", "member", T0).unwrap();
        assert_eq!(accept(&db, &token, "100.64.0.21", T0 + 901), Err(StatusCode::GONE));
        assert_eq!(accept(&db, "made-up", "100.64.0.21", T0), Err(StatusCode::UNAUTHORIZED));
    }
}
