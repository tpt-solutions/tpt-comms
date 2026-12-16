//! Server routes and seeding (spec sections 2A, 2B, 2C).
//!
//! The app serves the API, the WebSocket, and the static web client from one
//! address. A dev login route exists only when TPT_COMMS_DEV_LOGIN=1, for testing.
//! People sign in through invite links (invites.rs), which need no external service.

use crate::api;
use crate::auth::{cookie_reply, create_session, handle_rejection, now};
use crate::bots;
use crate::invites;
use crate::chat::{self, Hub};
use crate::db::Db;
use crate::mail::Mailer;
use crate::presence::Presence;
use crate::routes;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Deserialize;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use warp::filters::BoxedFilter;
use warp::{http::StatusCode, reply::Response, Filter, Reply};

#[derive(Deserialize)]
struct DevLogin {
    email: String,
    node_id: String,
}

fn with_db(db: Db) -> impl Filter<Extract = (Db,), Error = Infallible> + Clone {
    warp::any().map(move || db.clone())
}

/// POST /api/dev/login {"email": ...}. Sets the session cookie for an existing user.
/// Returns 404 unless `enabled` is true.
fn dev_login_route(db: Db, enabled: bool) -> BoxedFilter<(Response,)> {
    warp::post()
        .and(warp::path!("api" / "dev" / "login"))
        .and(warp::addr::remote())
        .and(warp::body::json::<DevLogin>())
        .and(with_db(db))
        .map(move |remote: Option<SocketAddr>, body: DevLogin, db: Db| -> Response {
            if !enabled {
                return StatusCode::NOT_FOUND.into_response();
            }
            let ip = remote.map(|a| a.ip().to_string()).unwrap_or_else(|| "unknown".into());
            if !crate::auth::allow_attempt(&ip, now()) {
                return StatusCode::TOO_MANY_REQUESTS.into_response();
            }
            let conn = db.lock().unwrap();
            let user: Option<String> = match conn
                .query_row("SELECT id FROM users WHERE email = ?1", params![body.email], |r| r.get(0))
                .optional()
            {
                Ok(u) => u,
                Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
            };
            let Some(user_id) = user else {
                return StatusCode::UNAUTHORIZED.into_response();
            };
            if !crate::auth::valid_node_id(&body.node_id) {
                return StatusCode::BAD_REQUEST.into_response();
            }
            match crate::auth::bind_node(&conn, &user_id, &body.node_id) {
                Ok(true) => {}
                Ok(false) => return StatusCode::FORBIDDEN.into_response(),
                Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
            }
            match create_session(&conn, &user_id, &ip, now()) {
                Ok(token) => cookie_reply(&token).into_response(),
                Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
            }
        })
        .boxed()
}

/// Settings the app is built from. `files_root` is the folder that holds the files/ tree.
/// `public_url` is the address put in invite emails, for example http://100.64.0.1:8080.
pub struct AppSettings {
    pub web_dir: PathBuf,
    pub files_root: PathBuf,
    pub dev_login: bool,
    pub mailer: Arc<Mailer>,
    pub public_url: String,
}

/// The whole server: API, history, files, presence, WebSocket, invites, dev login, and the
/// static web client at `/`.
pub fn app(db: Db, hub: Arc<Hub>, presence: Arc<Presence>, settings: AppSettings) -> BoxedFilter<(Response,)> {
    let api = api::routes(db.clone());
    let extra = routes::routes(db.clone(), presence, settings.files_root);
    let bot_routes = bots::routes(db.clone(), hub.clone());
    let invite_routes = invites::routes(db.clone(), settings.mailer, settings.public_url);
    let ws = chat::ws_route(db.clone(), hub);
    let login = dev_login_route(db, settings.dev_login);
    let files = warp::get()
        .and(warp::fs::dir(settings.web_dir))
        .map(|file: warp::fs::File| file.into_response())
        .boxed();
    api.or(extra)
        .unify()
        .boxed()
        .or(bot_routes)
        .unify()
        .boxed()
        .or(invite_routes)
        .unify()
        .boxed()
        .or(ws)
        .unify()
        .boxed()
        .or(login)
        .unify()
        .boxed()
        .or(files)
        .unify()
        .boxed()
        .recover(recovered)
        .unify()
        .boxed()
}

/// handle_rejection, with its reply turned into a plain Response.
pub async fn recovered(err: warp::Rejection) -> Result<Response, Infallible> {
    handle_rejection(err).await.map(|reply| reply.into_response())
}

/// Creates an admin user (if missing), a workspace "TPT" with channel "general"
/// (if there is no workspace yet), and makes the user a member of it.
pub fn seed(conn: &Connection, email: &str) -> rusqlite::Result<String> {
    let existing: Option<String> = conn
        .query_row("SELECT id FROM users WHERE email = ?1", params![email], |r| r.get(0))
        .optional()?;
    let user_id = match existing {
        Some(id) => id,
        None => {
            let id = uuid::Uuid::new_v4().to_string();
            conn.execute(
                "INSERT INTO users (id, email, role, created_at) VALUES (?1, ?2, 'admin', ?3)",
                params![id, email, crate::clock::now_rfc3339()],
            )?;
            id
        }
    };
    let workspace_count: i64 = conn.query_row("SELECT COUNT(*) FROM workspaces", [], |r| r.get(0))?;
    if workspace_count == 0 {
        let now_text = crate::clock::now_rfc3339();
        let ws_id = uuid::Uuid::new_v4().to_string();
        let ch_id = uuid::Uuid::new_v4().to_string();
        conn.execute(
            "INSERT INTO workspaces (id, name, created_at) VALUES (?1, 'TPT', ?2)",
            params![ws_id, now_text],
        )?;
        conn.execute(
            "INSERT INTO channels (id, workspace_id, name, created_at) VALUES (?1, ?2, 'general', ?3)",
            params![ch_id, ws_id, now_text],
        )?;
    }
    conn.execute(
        "INSERT OR IGNORE INTO memberships (user_id, channel_id)
         SELECT ?1, id FROM channels WHERE name = 'general'",
        params![user_id],
    )?;
    Ok(format!("seeded {email}: admin, member of #general"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;
    use std::sync::Mutex;

    fn temp_web_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tpt-comms-web-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("index.html"), "<!DOCTYPE html><html><body>tpt-comms</body></html>").unwrap();
        dir
    }

    /// Settings for a test app: the web client in `web`, mail to an outbox under `web`.
    fn test_settings(web: &PathBuf, dev_login: bool) -> AppSettings {
        AppSettings {
            web_dir: web.clone(),
            files_root: web.clone(),
            dev_login,
            mailer: Arc::new(Mailer::Outbox { dir: web.join("outbox"), from: "tpt-comms@localhost".into() }),
            public_url: "http://127.0.0.1:8080".into(),
        }
    }

    #[tokio::test]
    async fn dev_login_is_off_by_default_and_gives_a_working_session_when_on() {
        let conn = Connection::open_in_memory().unwrap();
        db::init(&conn).unwrap();
        seed(&conn, "alice@tpt.local").unwrap();
        let db: Db = Arc::new(Mutex::new(conn));
        let web = temp_web_dir();

        // Off: the route does not exist.
        let off = app(db.clone(), Arc::new(Hub::new()), Arc::new(Presence::new()), test_settings(&web, false));
        let r = warp::test::request()
            .method("POST")
            .path("/api/dev/login")
            .json(&serde_json::json!({ "email": "alice@tpt.local", "node_id": "device-test-0000000000" }))
            .reply(&off)
            .await;
        assert_eq!(r.status(), 404);

        // On: unknown email is refused, known email gets an HttpOnly session cookie.
        let on = app(db, Arc::new(Hub::new()), Arc::new(Presence::new()), test_settings(&web, true));
        let r = warp::test::request()
            .method("POST")
            .path("/api/dev/login")
            .json(&serde_json::json!({ "email": "nobody@tpt.local", "node_id": "device-test-0000000000" }))
            .reply(&on)
            .await;
        assert_eq!(r.status(), 401);

        let r = warp::test::request()
            .method("POST")
            .path("/api/dev/login")
            .json(&serde_json::json!({ "email": "alice@tpt.local", "node_id": "device-test-0000000000" }))
            .reply(&on)
            .await;
        assert_eq!(r.status(), 200);
        let set_cookie = r.headers()["set-cookie"].to_str().unwrap().to_string();
        assert!(set_cookie.contains("HttpOnly"));
        let cookie = set_cookie.split(';').next().unwrap().to_string();

        // The cookie works on the API: alice sees the seeded workspace.
        let r = warp::test::request()
            .path("/api/workspaces")
            .header("cookie", cookie)
            .header("x-tpt-node", "device-test-0000000000")
            .reply(&on)
            .await;
        assert_eq!(r.status(), 200);
        assert!(String::from_utf8_lossy(r.body()).contains("TPT"));

        // Without the cookie, the API still says 401.
        let r = warp::test::request().path("/api/workspaces").reply(&on).await;
        assert_eq!(r.status(), 401);

        // The web client is served at the root.
        let r = warp::test::request().path("/").reply(&on).await;
        assert_eq!(r.status(), 200);
        assert!(String::from_utf8_lossy(r.body()).contains("tpt-comms"));

        let _ = std::fs::remove_dir_all(&web);
    }

    /// Browser-run harness for T13. Not part of `cargo test`. It serves the real app on
    /// 127.0.0.1 (the shipped binary only binds to mesh addresses, so it cannot be used here).
    /// The web client is the one in web/dist. Run it with:
    ///   TPT_COMMS_HARNESS_DB=<file> TPT_COMMS_HARNESS_PORT=8080 cargo test serve_for_browser_run -- --ignored --nocapture
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn serve_for_browser_run() {
        let db_path = std::env::var("TPT_COMMS_HARNESS_DB").expect("set TPT_COMMS_HARNESS_DB");
        let port: u16 = std::env::var("TPT_COMMS_HARNESS_PORT")
            .ok()
            .and_then(|p| p.parse().ok())
            .unwrap_or(8080);
        let db_file = std::path::Path::new(&db_path);
        let conn = db::open(db_file).unwrap();
        seed(&conn, "alice@tpt.local").unwrap();
        let files_root = db_file.parent().unwrap_or(std::path::Path::new(".")).to_path_buf();
        // Invite emails go to an outbox folder next to the database. The harness reads them from there.
        let settings = AppSettings {
            web_dir: PathBuf::from("web/dist"),
            files_root: files_root.clone(),
            dev_login: true,
            mailer: Arc::new(Mailer::Outbox { dir: files_root.join("outbox"), from: "tpt-comms@localhost".into() }),
            public_url: format!("http://127.0.0.1:{port}"),
        };
        let routes = app(Arc::new(Mutex::new(conn)), Arc::new(Hub::new()), Arc::new(Presence::new()), settings);
        println!("serving on http://127.0.0.1:{port}");
        warp::serve(routes).run(std::net::SocketAddr::from(([127, 0, 0, 1], port))).await;
    }

    #[test]
    fn seed_creates_admin_and_general_channel_once() {
        let conn = Connection::open_in_memory().unwrap();
        db::init(&conn).unwrap();
        seed(&conn, "alice@tpt.local").unwrap();
        seed(&conn, "alice@tpt.local").unwrap();
        let channels: i64 = conn.query_row("SELECT COUNT(*) FROM channels", [], |r| r.get(0)).unwrap();
        let members: i64 = conn.query_row("SELECT COUNT(*) FROM memberships", [], |r| r.get(0)).unwrap();
        let role: String = conn
            .query_row("SELECT role FROM users WHERE email = 'alice@tpt.local'", [], |r| r.get(0))
            .unwrap();
        assert_eq!((channels, members, role.as_str()), (1, 1, "admin"));
    }
}
