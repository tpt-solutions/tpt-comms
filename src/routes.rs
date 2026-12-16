//! HTTP routes for message history, files, presence and health.
//!
//! - GET  /api/health                      no session. Used by `doctor` and by a status check.
//! - GET  /api/channels/{id}/messages      the latest 100 channel messages, oldest first. Members only.
//! - GET  /api/channels/{id}/files         files shared in a channel, newest first. Members only.
//! - POST /api/files?channel=..&name=..    raw body upload, 100 MB limit. Members only. Returns 201 {id}.
//! - GET  /api/files/{id}                  download, SHA-256 checked. Members only.
//! - POST /api/presence/heartbeat          mesh node heartbeat. Only from the mesh address of the session, and only from the bound device (?node=).
//! - GET  /api/channels/{id}/members       roster with online state. Members only.

use crate::api::is_member as channel_member;
use crate::auth::{now, require_bound_session_with_ip, require_session};
use crate::bind::is_mesh_ip;
use crate::chat::ChannelMessage;
use crate::db::Db;
use crate::files::{self, FileError, MAX_FILE_BYTES};
use crate::presence::Presence;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use warp::http::{header, HeaderValue, StatusCode};
use warp::reply::Response;
use warp::{Filter, Reply};

/// How many messages the history route returns.
pub const HISTORY_LIMIT: i64 = 100;

/// How many search results come back at most.
pub const SEARCH_LIMIT: i64 = 50;

#[derive(Deserialize)]
struct SearchQuery {
    q: String,
    channel: Option<String>,
}

#[derive(Deserialize)]
struct UploadQuery {
    channel: String,
    name: String,
}

#[derive(Serialize)]
struct Uploaded {
    id: String,
}

#[derive(Serialize)]
struct Health {
    status: &'static str,
    version: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MemberPresence {
    pub id: String,
    pub email: String,
    pub online: bool,
}

fn with_db(db: Db) -> impl Filter<Extract = (Db,), Error = Infallible> + Clone {
    warp::any().map(move || db.clone())
}

fn file_status(e: &FileError) -> StatusCode {
    match e {
        FileError::TooLarge { .. } => StatusCode::PAYLOAD_TOO_LARGE,
        FileError::NotFound => StatusCode::NOT_FOUND,
        FileError::Forbidden => StatusCode::FORBIDDEN,
        FileError::HashMismatch | FileError::Io(_) | FileError::Db(_) => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

pub(crate) fn status_only(code: StatusCode) -> Response {
    warp::reply::with_status("", code).into_response()
}

pub(crate) fn json_with<T: Serialize>(code: StatusCode, body: &T) -> Response {
    warp::reply::with_status(warp::reply::json(body), code).into_response()
}

/// The latest messages in a channel, oldest first. Members only.
/// Ordered by rowid, because created_at strings can differ in fractional digits.
pub fn channel_history(conn: &Connection, actor: &str, channel: &str) -> Result<Vec<ChannelMessage>, StatusCode> {
    if !channel_member(conn, actor, channel)? {
        return Err(StatusCode::FORBIDDEN);
    }
    let mut stmt = conn
        .prepare(
            "SELECT id, sender_id, channel_id, body, created_at FROM messages
             WHERE channel_id = ?1 ORDER BY rowid DESC LIMIT ?2",
        )
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let rows = stmt
        .query_map(params![channel, HISTORY_LIMIT], |r| {
            Ok(ChannelMessage {
                id: r.get(0)?,
                from: r.get(1)?,
                channel: r.get(2)?,
                body: r.get(3)?,
                created_at: r.get(4)?,
            })
        })
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let mut out: Vec<ChannelMessage> = rows
        .collect::<rusqlite::Result<_>>()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    out.reverse();
    Ok(out)
}

/// Every member of the channel with an online flag. Members only.
pub fn channel_roster(
    conn: &Connection,
    presence: &Presence,
    actor: &str,
    channel: &str,
    now: i64,
) -> Result<Vec<MemberPresence>, StatusCode> {
    if !channel_member(conn, actor, channel)? {
        return Err(StatusCode::FORBIDDEN);
    }
    let mut stmt = conn
        .prepare(
            "SELECT u.id, u.email FROM memberships m JOIN users u ON u.id = m.user_id
             WHERE m.channel_id = ?1 ORDER BY u.email",
        )
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let rows = stmt
        .query_map(params![channel], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let members: Vec<(String, String)> = rows
        .collect::<rusqlite::Result<_>>()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(members
        .into_iter()
        .map(|(id, email)| {
            let online = presence.is_online(&id, now);
            MemberPresence { id, email, online }
        })
        .collect())
}

/// Turns the user's text into an FTS5 query: every word must match, and each word is quoted,
/// so punctuation in the search box cannot cause a syntax error. None when there are no words.
pub fn fts_query(text: &str) -> Option<String> {
    let terms: Vec<String> = text
        .split_whitespace()
        .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
        .collect();
    (!terms.is_empty()).then(|| terms.join(" "))
}

/// Searches channel messages in the channels this user belongs to. Optionally limited to one channel.
/// Direct messages are not searched.
pub fn search_messages(
    conn: &Connection,
    actor: &str,
    text: &str,
    channel: Option<&str>,
) -> Result<Vec<ChannelMessage>, StatusCode> {
    let Some(query) = fts_query(text) else {
        return Ok(Vec::new());
    };
    let mut stmt = conn
        .prepare(
            "SELECT m.id, m.sender_id, m.channel_id, m.body, m.created_at
             FROM messages_fts JOIN messages m ON m.rowid = messages_fts.rowid
             WHERE messages_fts MATCH ?1
               AND m.channel_id IN (SELECT channel_id FROM memberships WHERE user_id = ?2)
               AND (?3 IS NULL OR m.channel_id = ?3)
             ORDER BY m.rowid DESC LIMIT ?4",
        )
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let rows = stmt
        .query_map(params![query, actor, channel, SEARCH_LIMIT], |r| {
            Ok(ChannelMessage {
                id: r.get(0)?,
                from: r.get(1)?,
                channel: r.get(2)?,
                body: r.get(3)?,
                created_at: r.get(4)?,
            })
        })
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    rows.collect::<rusqlite::Result<_>>().map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

/// Spec 5A (partial check). A heartbeat counts only when the request comes from a mesh
/// address and that address is the one the session was issued to. The full check, against
/// the tpt-mesh node ID, waits for the tpt-mesh status endpoint.
pub fn heartbeat_allowed(remote: Option<IpAddr>, session_ip: &str) -> bool {
    match remote {
        Some(ip) => is_mesh_ip(ip) && ip.to_string() == session_ip,
        None => false,
    }
}

/// A filename safe for the Content-Disposition header: ASCII letters, digits and ._- only.
pub fn content_disposition(name: &str) -> String {
    let safe: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '_' })
        .collect();
    format!("attachment; filename=\"{safe}\"")
}

/// Runs blocking database and disk work off the async runtime.
pub(crate) async fn blocking<T, F>(work: F) -> Result<T, StatusCode>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(work).await.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

/// Every route in this module. Routes that need a session say so in their filter.
pub fn routes(db: Db, presence: Arc<Presence>, files_root: PathBuf) -> warp::filters::BoxedFilter<(Response,)> {
    let health = warp::get()
        .and(warp::path!("api" / "health"))
        .map(|| json_with(StatusCode::OK, &Health { status: "ok", version: env!("CARGO_PKG_VERSION") }))
        .boxed();

    let history = warp::get()
        .and(warp::path!("api" / "channels" / String / "messages"))
        .and(require_session(db.clone()))
        .and(with_db(db.clone()))
        .and_then(|channel: String, uid: String, db: Db| async move {
            let result = match blocking(move || channel_history(&db.lock().unwrap(), &uid, &channel)).await {
                Ok(r) => r,
                Err(code) => return Ok(status_only(code)),
            };
            Ok::<_, warp::Rejection>(match result {
                Ok(list) => json_with(StatusCode::OK, &list),
                Err(code) => status_only(code),
            })
        })
        .boxed();

    let roster = {
        let presence = presence.clone();
        warp::get()
            .and(warp::path!("api" / "channels" / String / "members"))
            .and(require_session(db.clone()))
            .and(with_db(db.clone()))
            .and_then(move |channel: String, uid: String, db: Db| {
                let presence = presence.clone();
                async move {
                    let result = match blocking(move || {
                        channel_roster(&db.lock().unwrap(), &presence, &uid, &channel, now())
                    }).await {
                Ok(r) => r,
                Err(code) => return Ok(status_only(code)),
            };
                    Ok::<_, warp::Rejection>(match result {
                        Ok(list) => json_with(StatusCode::OK, &list),
                        Err(code) => status_only(code),
                    })
                }
            })
            .boxed()
    };

    let file_list = warp::get()
        .and(warp::path!("api" / "channels" / String / "files"))
        .and(require_session(db.clone()))
        .and(with_db(db.clone()))
        .and_then(|channel: String, uid: String, db: Db| async move {
            let result = match blocking(move || files::list_for_channel(&db.lock().unwrap(), &uid, &channel)).await {
                Ok(r) => r,
                Err(code) => return Ok(status_only(code)),
            };
            Ok::<_, warp::Rejection>(match result {
                Ok(list) => json_with(StatusCode::OK, &list),
                Err(e) => status_only(file_status(&e)),
            })
        })
        .boxed();

    let upload = {
        let root = files_root.clone();
        warp::post()
            .and(warp::path!("api" / "files"))
            .and(require_session(db.clone()))
            .and(warp::query::<UploadQuery>())
            .and(warp::body::content_length_limit(MAX_FILE_BYTES))
            .and(warp::body::bytes())
            .and(with_db(db.clone()))
            .and_then(move |uid: String, q: UploadQuery, body: warp::hyper::body::Bytes, db: Db| {
                let root = root.clone();
                async move {
                    let result = match blocking(move || {
                        let conn = db.lock().unwrap();
                        files::store(&conn, &root, &uid, &q.channel, &q.name, &body, &now_text())
                    }).await {
                Ok(r) => r,
                Err(code) => return Ok(status_only(code)),
            };
                    Ok::<_, warp::Rejection>(match result {
                        Ok(id) => json_with(StatusCode::CREATED, &Uploaded { id }),
                        Err(e) => status_only(file_status(&e)),
                    })
                }
            })
            .boxed()
    };

    let download = warp::get()
        .and(warp::path!("api" / "files" / String))
        .and(require_session(db.clone()))
        .and(with_db(db.clone()))
        .and_then(|file_id: String, uid: String, db: Db| async move {
            let result = match blocking(move || files::fetch_named(&db.lock().unwrap(), &uid, &file_id)).await {
                Ok(r) => r,
                Err(code) => return Ok(status_only(code)),
            };
            Ok::<_, warp::Rejection>(match result {
                Ok((name, bytes)) => {
                    let mut resp = Response::new(bytes.into());
                    let headers = resp.headers_mut();
                    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/octet-stream"));
                    headers.insert(
                        header::CONTENT_DISPOSITION,
                        HeaderValue::from_str(&content_disposition(&name)).unwrap_or(HeaderValue::from_static("attachment")),
                    );
                    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
                    resp
                }
                Err(e) => status_only(file_status(&e)),
            })
        })
        .boxed();

    let search = warp::get()
        .and(warp::path!("api" / "search"))
        .and(warp::query::<SearchQuery>())
        .and(require_session(db.clone()))
        .and(with_db(db.clone()))
        .map(|q: SearchQuery, uid: String, db: Db| {
            let conn = db.lock().unwrap();
            match search_messages(&conn, &uid, &q.q, q.channel.as_deref()) {
                Ok(list) => json_with(StatusCode::OK, &list),
                Err(code) => status_only(code),
            }
        })
        .boxed();

    let heartbeat = {
        let presence = presence.clone();
        warp::post()
            .and(warp::path!("api" / "presence" / "heartbeat"))
            .and(require_bound_session_with_ip(db.clone()))
            .and(warp::addr::remote())
            .map(move |(uid, session_ip): (String, String), remote: Option<SocketAddr>| {
                if heartbeat_allowed(remote.map(|a| a.ip()), &session_ip) {
                    presence.record_heartbeat(&uid, now());
                    status_only(StatusCode::NO_CONTENT)
                } else {
                    status_only(StatusCode::FORBIDDEN)
                }
            })
            .boxed()
    };

    health
        .or(history)
        .unify()
        .boxed()
        .or(roster)
        .unify()
        .boxed()
        .or(file_list)
        .unify()
        .boxed()
        .or(upload)
        .unify()
        .boxed()
        .or(download)
        .unify()
        .boxed()
        .or(heartbeat)
        .unify()
        .boxed()
        .or(search)
        .unify()
        .boxed()
}

fn now_text() -> String {
    crate::clock::now_rfc3339()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::create_session;
    use crate::db;
    use std::sync::Mutex;

    /// alice and bob are both in #general. carol is not.
    fn setup() -> (Db, String) {
        let conn = Connection::open_in_memory().unwrap();
        db::init(&conn).unwrap();
        conn.execute_batch(
            "INSERT INTO users (id, email, role, created_at) VALUES
               ('alice', 'alice@tpt.local', 'member', '2026-12-10T00:00:00Z'),
               ('bob', 'bob@tpt.local', 'member', '2026-12-10T00:00:00Z'),
               ('carol', 'carol@tpt.local', 'member', '2026-12-10T00:00:00Z');
             INSERT INTO workspaces (id, name, created_at) VALUES ('w1', 'TPT', '2026-12-10T00:00:00Z');
             INSERT INTO channels (id, workspace_id, name, created_at) VALUES ('c1', 'w1', 'general', '2026-12-10T00:00:00Z');
             INSERT INTO memberships (user_id, channel_id) VALUES ('alice', 'c1'), ('bob', 'c1');",
        )
        .unwrap();
        let alice_token = create_session(&conn, "alice", "100.64.0.7", now()).unwrap();
        assert!(crate::auth::bind_node(&conn, "alice", "device-alice-test-0001").unwrap());
        (Arc::new(Mutex::new(conn)), alice_token)
    }

    fn temp_root() -> PathBuf {
        std::env::temp_dir().join(format!("tpt-comms-routes-{}", uuid::Uuid::new_v4()))
    }

    /// The routes with the same error handling the server uses.
    fn app(db: Db, presence: Arc<Presence>, root: PathBuf) -> warp::filters::BoxedFilter<(Response,)> {
        routes(db, presence, root).recover(crate::server::recovered).unify().boxed()
    }

    #[test]
    fn history_returns_saved_messages_oldest_first_and_members_only() {
        let (db, _) = setup();
        let conn = db.lock().unwrap();
        for body in ["first", "second", "third"] {
            crate::chat::store_channel_message(&conn, "alice", "c1", body).unwrap();
        }
        let history = channel_history(&conn, "bob", "c1").unwrap();
        let bodies: Vec<&str> = history.iter().map(|m| m.body.as_str()).collect();
        assert_eq!(bodies, ["first", "second", "third"]);
        assert_eq!(channel_history(&conn, "carol", "c1"), Err(StatusCode::FORBIDDEN));
    }

    #[test]
    fn roster_shows_online_state_from_heartbeats() {
        let (db, _) = setup();
        let conn = db.lock().unwrap();
        let presence = Presence::new();
        presence.record_heartbeat("alice", 1_800_000_000);
        let roster = channel_roster(&conn, &presence, "bob", "c1", 1_800_000_010).unwrap();
        let online: Vec<(&str, bool)> = roster.iter().map(|m| (m.email.as_str(), m.online)).collect();
        assert_eq!(online, [("alice@tpt.local", true), ("bob@tpt.local", false)]);
        assert_eq!(channel_roster(&conn, &presence, "carol", "c1", 0), Err(StatusCode::FORBIDDEN));
    }

    #[test]
    fn heartbeat_needs_a_mesh_address_matching_the_session() {
        let mesh: IpAddr = "100.64.0.7".parse().unwrap();
        assert!(heartbeat_allowed(Some(mesh), "100.64.0.7"));
        // Right range, but not the address this session was issued to.
        assert!(!heartbeat_allowed(Some("100.64.0.8".parse().unwrap()), "100.64.0.7"));
        // LAN address: refused even when it matches.
        let lan: IpAddr = "192.168.1.10".parse().unwrap();
        assert!(!heartbeat_allowed(Some(lan), "192.168.1.10"));
        // No remote address (for example an in-process test request): refused.
        assert!(!heartbeat_allowed(None, "100.64.0.7"));
    }

    #[test]
    fn search_finds_words_for_members_only_and_survives_punctuation() {
        let (db, _) = setup();
        let conn = db.lock().unwrap();
        crate::chat::store_channel_message(&conn, "alice", "c1", "deploy finished on the mesh").unwrap();
        crate::chat::store_channel_message(&conn, "bob", "c1", "lunch at noon").unwrap();

        let hits = search_messages(&conn, "bob", "deploy mesh", None).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].body, "deploy finished on the mesh");
        assert_eq!(search_messages(&conn, "bob", "deploy", Some("c1")).unwrap().len(), 1);
        // Every word must match.
        assert!(search_messages(&conn, "bob", "deploy lunch", None).unwrap().is_empty());
        // Quotes and operators in the search box are plain text, not syntax errors.
        assert!(search_messages(&conn, "bob", "\"unbalanced AND (OR *", None).is_ok());
        // carol is not in the channel, so she sees nothing.
        assert!(search_messages(&conn, "carol", "deploy", None).unwrap().is_empty());
        assert!(search_messages(&conn, "bob", "   ", None).unwrap().is_empty());
    }

    #[test]
    fn content_disposition_is_ascii_and_quoted() {
        assert_eq!(content_disposition("plan v2.pdf"), "attachment; filename=\"plan_v2.pdf\"");
        assert_eq!(content_disposition("a\"b;c.txt"), "attachment; filename=\"a_b_c.txt\"");
    }

    #[tokio::test]
    async fn upload_then_download_round_trip_with_membership_and_size_limits() {
        let (db, token) = setup();
        let root = temp_root();
        let routes = app(db.clone(), Arc::new(Presence::new()), root.clone());
        let cookie = format!("tpt_session={token}");

        // Upload as a member: 201 with an id.
        let r = warp::test::request()
            .method("POST")
            .path("/api/files?channel=c1&name=hello.txt")
            .header("cookie", &cookie)
            .header("x-tpt-node", "device-alice-test-0001")
            .body("hello file")
            .reply(&routes)
            .await;
        assert_eq!(r.status(), 201);
        let id = serde_json::from_slice::<serde_json::Value>(r.body()).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();

        // Download as the same member: bytes, attachment name, nosniff.
        let r = warp::test::request()
            .path(&format!("/api/files/{id}"))
            .header("cookie", &cookie)
            .header("x-tpt-node", "device-alice-test-0001")
            .reply(&routes)
            .await;
        assert_eq!(r.status(), 200);
        assert_eq!(r.body().as_ref(), b"hello file");
        assert_eq!(r.headers()["content-disposition"], "attachment; filename=\"hello.txt\"");
        assert_eq!(r.headers()["x-content-type-options"], "nosniff");

        // Listing shows the file.
        let r = warp::test::request()
            .path("/api/channels/c1/files")
            .header("cookie", &cookie)
            .header("x-tpt-node", "device-alice-test-0001")
            .reply(&routes)
            .await;
        assert_eq!(r.status(), 200);
        assert!(String::from_utf8_lossy(r.body()).contains("hello.txt"));

        // A non-member session (carol) gets 403 on the channel and on the file.
        let carol = create_session(&db.lock().unwrap(), "carol", "100.64.0.9", now()).unwrap();
        assert!(crate::auth::bind_node(&db.lock().unwrap(), "carol", "device-carol-test-0001").unwrap());
        let carol_cookie = format!("tpt_session={carol}");
        let r = warp::test::request()
            .method("POST")
            .path("/api/files?channel=c1&name=x.txt")
            .header("cookie", &carol_cookie)
            .header("x-tpt-node", "device-carol-test-0001")
            .body("x")
            .reply(&routes)
            .await;
        assert_eq!(r.status(), 403);
        let r = warp::test::request()
            .path(&format!("/api/files/{id}"))
            .header("cookie", &carol_cookie)
            .header("x-tpt-node", "device-carol-test-0001")
            .reply(&routes)
            .await;
        assert_eq!(r.status(), 403);

        // No session: 401.
        let r = warp::test::request().path(&format!("/api/files/{id}")).reply(&routes).await;
        assert_eq!(r.status(), 401);

        // Over 100 MB: refused with 413 before the body is read.
        let too_big = vec![0u8; (MAX_FILE_BYTES + 1) as usize];
        let r = warp::test::request()
            .method("POST")
            .path("/api/files?channel=c1&name=big.bin")
            .header("cookie", &cookie)
            .header("x-tpt-node", "device-alice-test-0001")
            .body(too_big)
            .reply(&routes)
            .await;
        assert_eq!(r.status(), 413);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn health_needs_no_session_and_reports_version() {
        let (db, _) = setup();
        let routes = app(db, Arc::new(Presence::new()), temp_root());
        let r = warp::test::request().path("/api/health").reply(&routes).await;
        assert_eq!(r.status(), 200);
        assert!(String::from_utf8_lossy(r.body()).contains(env!("CARGO_PKG_VERSION")));
    }
}
