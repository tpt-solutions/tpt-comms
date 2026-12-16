//! Admin invite links (spec sections 5B and 6). The link goes to the invitee by email.
//!
//! - POST /api/invites {"email", "role"}  admin only. Creates a signed invite, emails the
//!   link, and returns 201 {"sent_to", "delivery", "expires_in_seconds"}. The token and the
//!   link are never returned to the admin. `delivery` is "smtp" or "outbox" (see mail.rs).
//! - POST /api/invites/accept {"token"}   no session. Validates the invite (15 minutes, once),
//!   creates the user if needed, joins #general, and sets the session cookie.
//!
//! Errors: 400 bad email or role, 401 not a valid token, 403 not an admin,
//! 410 expired or already used, 503 the email could not be sent (the invite is revoked).

use crate::api::is_admin;
use crate::auth::{bind_node, create_session, valid_node_id};
use crate::auth::{now, require_session, session_cookie};
use crate::db::Db;
use crate::invite::{issue_token, revoke_token, DbIdentity, IdentityClient, InviteError, INVITE_LIFETIME_SECS};
use crate::mail::Mailer;
use crate::routes::{blocking, json_with, status_only};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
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
    node_id: String,
}

/// What the admin sees after an invite is sent. No token, no link.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Sent {
    pub sent_to: String,
    pub delivery: &'static str,
    pub expires_in_seconds: i64,
}

fn with_db(db: Db) -> impl Filter<Extract = (Db,), Error = Infallible> + Clone {
    warp::any().map(move || db.clone())
}

/// Normalises an email (trimmed, lower case) and rejects anything that is not a plausible address.
/// Whitespace and control characters are refused, since the address goes into mail headers.
fn checked_email(raw: &str) -> Result<String, StatusCode> {
    let email = raw.trim().to_lowercase();
    let plausible = email.len() <= 254
        && !email.chars().any(|c| c.is_control() || c.is_whitespace())
        && email.split_once('@').is_some_and(|(local, domain)| {
            !local.is_empty()
                && !domain.contains('@')
                && domain.contains('.')
                && !domain.starts_with('.')
                && !domain.ends_with('.')
        });
    if plausible {
        Ok(email)
    } else {
        Err(StatusCode::BAD_REQUEST)
    }
}

/// Creates a signed invite row. Admins only. Returns the token, which the caller must deliver and never show.
pub fn issue(conn: &Connection, actor: &str, email: &str, role: &str, now: i64) -> Result<String, StatusCode> {
    if !is_admin(conn, actor)? {
        return Err(StatusCode::FORBIDDEN);
    }
    let email = checked_email(email)?;
    if role != "admin" && role != "member" {
        return Err(StatusCode::BAD_REQUEST);
    }
    issue_token(conn, actor, &email, role, now).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

/// Issues an invite and emails the link. Blocks while the mail is sent, so call it from a blocking thread.
/// If the mail cannot be sent, the invite is deleted and 503 is returned.
pub fn issue_and_send(
    db: &Db,
    actor: &str,
    email: &str,
    role: &str,
    now: i64,
    mailer: &Mailer,
    public_url: &str,
) -> Result<Sent, StatusCode> {
    let email = checked_email(email)?;
    // The lock is released before the network send, so a slow relay does not block other requests.
    let token = {
        let conn = db.lock().unwrap();
        issue(&conn, actor, &email, role, now)?
    };
    let link = format!("{}/?invite={token}", public_url.trim_end_matches('/'));
    let body = format!(
        "You have been invited to tpt-comms.\n\n\
         Open this link within 15 minutes. It works once.\n\n\
         {link}\n\n\
         If you did not expect this message, you can ignore it.\n"
    );
    if let Err(e) = mailer.send(&email, "Your tpt-comms invitation", &body) {
        tracing::warn!("invite email not sent via {}: {e}", mailer.label());
        let conn = db.lock().unwrap();
        let _ = revoke_token(&conn, &token);
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(Sent { sent_to: email, delivery: mailer.label(), expires_in_seconds: INVITE_LIFETIME_SECS })
}

/// Accepts an invite. Returns the user's email and the new session token.
/// Admin resets a user's device, for example after a browser's storage was cleared. Ends their
/// sessions, so they must accept a new invite on the new device. Admins only.
pub fn reset_device(conn: &Connection, actor: &str, user_id: &str) -> Result<(), StatusCode> {
    if !is_admin(conn, actor)? {
        return Err(StatusCode::FORBIDDEN);
    }
    let changed = conn
        .execute("UPDATE users SET mesh_node_hash = NULL WHERE id = ?1", params![user_id])
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if changed != 1 {
        return Err(StatusCode::NOT_FOUND);
    }
    conn.execute("DELETE FROM sessions WHERE user_id = ?1", params![user_id])
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(())
}

/// Accepts an invite on this device. Returns the user's email and the new session token.
/// The invite is used up once it validates, even if the device is then refused (403).
pub fn accept(db: &Db, token: &str, node_id: &str, mesh_ip: &str, now: i64) -> Result<(String, String), StatusCode> {
    if !valid_node_id(node_id) {
        return Err(StatusCode::BAD_REQUEST);
    }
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
    let bound = bind_node(&conn, &user_id, node_id).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if !bound {
        return Err(StatusCode::FORBIDDEN);
    }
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
pub fn routes(db: Db, mailer: Arc<Mailer>, public_url: String) -> warp::filters::BoxedFilter<(Response,)> {
    let issue_route = warp::post()
        .and(warp::path!("api" / "invites"))
        .and(require_session(db.clone()))
        .and(warp::body::json::<IssueBody>())
        .and(with_db(db.clone()))
        .and_then(move |uid: String, body: IssueBody, db: Db| {
            let mailer = mailer.clone();
            let public_url = public_url.clone();
            async move {
                let result = match blocking(move || {
                    issue_and_send(&db, &uid, &body.email, &body.role, now(), &mailer, &public_url)
                })
                .await
                {
                    Ok(r) => r,
                    Err(code) => return Ok(status_only(code)),
                };
                Ok::<_, warp::Rejection>(match result {
                    Ok(sent) => json_with(StatusCode::CREATED, &sent),
                    Err(code) => status_only(code),
                })
            }
        })
        .boxed();

    let accept_route = warp::post()
        .and(warp::path!("api" / "invites" / "accept"))
        .and(warp::addr::remote())
        .and(warp::body::json::<AcceptBody>())
        .and(with_db(db.clone()))
        .map(|remote: Option<SocketAddr>, body: AcceptBody, db: Db| {
            let ip = remote.map(|a| a.ip().to_string()).unwrap_or_else(|| "unknown".into());
            if !crate::auth::allow_attempt(&ip, now()) {
                return status_only(StatusCode::TOO_MANY_REQUESTS);
            }
            match accept(&db, &body.token, &body.node_id, &ip, now()) {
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

    let reset_route = warp::post()
        .and(warp::path!("api" / "users" / String / "reset-device"))
        .and(require_session(db.clone()))
        .and(with_db(db.clone()))
        .map(|target: String, actor: String, db: Db| {
            let conn = db.lock().unwrap();
            match reset_device(&conn, &actor, &target) {
                Ok(()) => status_only(StatusCode::NO_CONTENT),
                Err(code) => status_only(code),
            }
        })
        .boxed();

    issue_route
        .or(accept_route)
        .unify()
        .boxed()
        .or(reset_route)
        .unify()
        .boxed()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::session_for_token;
    use crate::db;
    use std::fs;
    use std::sync::Mutex;

    const T0: i64 = 1_800_000_000;
    const NODE_A: &str = "device-aaaaaaaaaaaaaaaa";
    const NODE_B: &str = "device-bbbbbbbbbbbbbbbb";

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

    fn outbox(tag: &str) -> (Mailer, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("tpt-invites-{tag}-{}", uuid::Uuid::new_v4()));
        (Mailer::Outbox { dir: dir.clone(), from: "tpt-comms@localhost".into() }, dir)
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
    fn control_characters_and_spaces_in_the_email_are_refused() {
        assert_eq!(checked_email("a@tpt.local\r\nBcc: x@evil.test"), Err(StatusCode::BAD_REQUEST));
        assert_eq!(checked_email("a b@tpt.local"), Err(StatusCode::BAD_REQUEST));
        assert_eq!(checked_email("a@b@tpt.local"), Err(StatusCode::BAD_REQUEST));
        assert!(checked_email("a@tpt.local.").is_err());
        assert_eq!(checked_email(" A@TPT.local ").unwrap(), "a@tpt.local");
    }

    #[test]
    fn accepting_creates_the_user_joins_general_and_gives_a_session_once() {
        let db = setup();
        let admin = admin_id(&db);
        let token = issue(&db.lock().unwrap(), &admin, "new@tpt.local", "member", T0).unwrap();

        let (email, session) = accept(&db, &token, NODE_A, "100.64.0.20", T0 + 60).unwrap();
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
        assert_eq!(accept(&db, &token, NODE_A, "100.64.0.20", T0 + 62), Err(StatusCode::GONE));
    }

    #[test]
    fn outbox_delivery_returns_no_token_and_the_email_carries_the_link() {
        let db = setup();
        let admin = admin_id(&db);
        let (mailer, dir) = outbox("link");
        let sent = issue_and_send(
            &db,
            &admin,
            " New@TPT.local ",
            "member",
            T0,
            &mailer,
            "http://127.0.0.1:8080/",
        )
        .unwrap();
        assert_eq!(
            sent,
            Sent { sent_to: "new@tpt.local".into(), delivery: "outbox", expires_in_seconds: 900 }
        );

        let file = fs::read_dir(&dir).unwrap().next().unwrap().unwrap().path();
        let text = fs::read_to_string(&file).unwrap();
        let link = text.split_whitespace().find(|w| w.starts_with("http://127.0.0.1:8080/?invite=")).unwrap();
        let token = link.split_once("?invite=").unwrap().1;
        let (email, _) = accept(&db, token, NODE_A, "100.64.0.30", T0 + 1).unwrap();
        assert_eq!(email, "new@tpt.local");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn failed_send_revokes_the_invite() {
        let db = setup();
        let admin = admin_id(&db);
        // Nothing listens on port 1, so the connection is refused.
        let mailer = Mailer::Smtp { addr: "127.0.0.1:1".into(), from: "tpt-comms@localhost".into() };
        assert_eq!(
            issue_and_send(&db, &admin, "lost@tpt.local", "member", T0, &mailer, "http://127.0.0.1:8080"),
            Err(StatusCode::SERVICE_UNAVAILABLE)
        );
        let rows: i64 = db
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM invites WHERE email = 'lost@tpt.local'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 0);
    }

    #[tokio::test]
    async fn accept_route_sets_a_session_cookie_over_http() {
        let db = setup();
        let admin = admin_id(&db);
        let token = issue(&db.lock().unwrap(), &admin, "web@tpt.local", "member", crate::auth::now()).unwrap();
        let (mailer, _dir) = outbox("route");
        let routes = routes(db.clone(), Arc::new(mailer), "http://127.0.0.1:8080".into());
        let r = warp::test::request()
            .method("POST")
            .path("/api/invites/accept")
            .json(&serde_json::json!({ "token": token, "node_id": NODE_A }))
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
        assert_eq!(accept(&db, &token, NODE_A, "100.64.0.21", T0 + 901), Err(StatusCode::GONE));
        assert_eq!(accept(&db, "made-up", NODE_A, "100.64.0.21", T0), Err(StatusCode::UNAUTHORIZED));
    }

    #[test]
    fn a_second_device_is_refused_and_a_bad_device_id_keeps_the_invite() {
        let db = setup();
        let admin = admin_id(&db);
        let first = issue(&db.lock().unwrap(), &admin, "dev@tpt.local", "member", T0).unwrap();
        // A malformed device ID is refused before the invite is used, so the invite still works.
        assert_eq!(accept(&db, &first, "short", "100.64.0.40", T0), Err(StatusCode::BAD_REQUEST));
        accept(&db, &first, NODE_A, "100.64.0.40", T0).unwrap();

        // A second invite for the same person on another device is refused.
        let second = issue(&db.lock().unwrap(), &admin, "dev@tpt.local", "member", T0).unwrap();
        assert_eq!(accept(&db, &second, NODE_B, "100.64.0.41", T0), Err(StatusCode::FORBIDDEN));
        // The first device still signs in: a new invite on NODE_A is accepted.
        let third = issue(&db.lock().unwrap(), &admin, "dev@tpt.local", "member", T0).unwrap();
        assert!(accept(&db, &third, NODE_A, "100.64.0.42", T0).is_ok());
    }

    #[test]
    fn a_device_already_used_by_someone_else_is_refused_for_a_new_person() {
        let db = setup();
        let admin = admin_id(&db);
        let first = issue(&db.lock().unwrap(), &admin, "one@tpt.local", "member", T0).unwrap();
        accept(&db, &first, NODE_A, "100.64.0.43", T0).unwrap();
        let second = issue(&db.lock().unwrap(), &admin, "two@tpt.local", "member", T0).unwrap();
        assert_eq!(accept(&db, &second, NODE_A, "100.64.0.44", T0), Err(StatusCode::FORBIDDEN));
    }

    #[test]
    fn admin_reset_frees_the_device_and_ends_sessions() {
        let db = setup();
        let admin = admin_id(&db);
        let token = issue(&db.lock().unwrap(), &admin, "lost@tpt.local", "member", T0).unwrap();
        let (_, session) = accept(&db, &token, NODE_A, "100.64.0.45", T0).unwrap();
        let user_id: String = db
            .lock()
            .unwrap()
            .query_row("SELECT id FROM users WHERE email = 'lost@tpt.local'", [], |r| r.get(0))
            .unwrap();

        // Only an admin can reset.
        assert_eq!(reset_device(&db.lock().unwrap(), &user_id, &user_id), Err(StatusCode::FORBIDDEN));
        assert_eq!(reset_device(&db.lock().unwrap(), &admin, "nobody"), Err(StatusCode::NOT_FOUND));
        reset_device(&db.lock().unwrap(), &admin, &user_id).unwrap();

        let conn = db.lock().unwrap();
        assert_eq!(session_for_token(&conn, &session, T0 + 1).unwrap(), None);
        assert!(crate::auth::bind_node(&conn, &user_id, NODE_B).unwrap());
    }
}
