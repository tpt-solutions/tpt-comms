//! Workspaces and channels API with membership checks (spec section 4).
//!
//! Admins create workspaces and channels, and add members to channels.
//! A member sees only channels they belong to. A non-member gets 403.

use crate::auth::require_session;
use crate::db::Db;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::convert::Infallible;
use warp::{http::StatusCode, reply::Response, Filter, Reply};

type ApiResult<T> = Result<T, StatusCode>;

fn db_err(_: rusqlite::Error) -> StatusCode {
    StatusCode::INTERNAL_SERVER_ERROR
}

fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn now_text() -> String {
    crate::clock::now_rfc3339()
}

#[derive(Deserialize)]
struct NameBody {
    name: String,
}

#[derive(Deserialize)]
struct MemberBody {
    user_id: String,
}

#[derive(Serialize)]
pub struct Created {
    id: String,
}

#[derive(Serialize)]
pub struct ChannelNode {
    pub id: String,
    pub name: String,
}

#[derive(Serialize)]
pub struct WorkspaceNode {
    pub id: String,
    pub name: String,
    pub channels: Vec<ChannelNode>,
}

#[derive(Serialize)]
pub struct ChannelInfo {
    pub id: String,
    pub workspace_id: String,
    pub name: String,
}

pub(crate) fn is_admin(conn: &Connection, user_id: &str) -> ApiResult<bool> {
    let role: Option<String> = conn
        .query_row("SELECT role FROM users WHERE id = ?1", params![user_id], |r| r.get(0))
        .optional()
        .map_err(db_err)?;
    Ok(role.as_deref() == Some("admin"))
}

pub(crate) fn is_member(conn: &Connection, user_id: &str, channel_id: &str) -> ApiResult<bool> {
    let found: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM memberships WHERE user_id = ?1 AND channel_id = ?2",
            params![user_id, channel_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(db_err)?;
    Ok(found.is_some())
}

/// The workspaces and channels this user can see. Admins see everything.
pub fn workspace_tree(conn: &Connection, user_id: &str) -> ApiResult<Vec<WorkspaceNode>> {
    let admin = is_admin(conn, user_id)?;
    let rows: Vec<(String, String, Option<String>, Option<String>)> = if admin {
        let mut stmt = conn
            .prepare(
                "SELECT w.id, w.name, c.id, c.name FROM workspaces w
                 LEFT JOIN channels c ON c.workspace_id = w.id
                 ORDER BY w.name, c.name",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .map_err(db_err)?;
        rows.collect::<rusqlite::Result<_>>().map_err(db_err)?
    } else {
        let mut stmt = conn
            .prepare(
                "SELECT w.id, w.name, c.id, c.name FROM workspaces w
                 JOIN channels c ON c.workspace_id = w.id
                 JOIN memberships m ON m.channel_id = c.id
                 WHERE m.user_id = ?1
                 ORDER BY w.name, c.name",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![user_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .map_err(db_err)?;
        rows.collect::<rusqlite::Result<_>>().map_err(db_err)?
    };

    let mut tree: Vec<WorkspaceNode> = Vec::new();
    for (ws_id, ws_name, ch_id, ch_name) in rows {
        if tree.last().map(|w| w.id != ws_id).unwrap_or(true) {
            tree.push(WorkspaceNode { id: ws_id.clone(), name: ws_name, channels: Vec::new() });
        }
        if let (Some(id), Some(name)) = (ch_id, ch_name) {
            tree.last_mut().unwrap().channels.push(ChannelNode { id, name });
        }
    }
    Ok(tree)
}

pub fn create_workspace(conn: &Connection, actor: &str, name: &str) -> ApiResult<Created> {
    if !is_admin(conn, actor)? {
        return Err(StatusCode::FORBIDDEN);
    }
    let id = new_id();
    conn.execute(
        "INSERT INTO workspaces (id, name, created_at) VALUES (?1, ?2, ?3)",
        params![id, name, now_text()],
    )
    .map_err(db_err)?;
    Ok(Created { id })
}

pub fn create_channel(conn: &Connection, actor: &str, workspace_id: &str, name: &str) -> ApiResult<Created> {
    if !is_admin(conn, actor)? {
        return Err(StatusCode::FORBIDDEN);
    }
    let exists: Option<i64> = conn
        .query_row("SELECT 1 FROM workspaces WHERE id = ?1", params![workspace_id], |r| r.get(0))
        .optional()
        .map_err(db_err)?;
    if exists.is_none() {
        return Err(StatusCode::NOT_FOUND);
    }
    let id = new_id();
    conn.execute(
        "INSERT INTO channels (id, workspace_id, name, created_at) VALUES (?1, ?2, ?3, ?4)",
        params![id, workspace_id, name, now_text()],
    )
    .map_err(db_err)?;
    Ok(Created { id })
}

pub fn add_member(conn: &Connection, actor: &str, channel_id: &str, user_id: &str) -> ApiResult<()> {
    if !is_admin(conn, actor)? {
        return Err(StatusCode::FORBIDDEN);
    }
    conn.execute(
        "INSERT OR IGNORE INTO memberships (user_id, channel_id) VALUES (?1, ?2)",
        params![user_id, channel_id],
    )
    .map_err(db_err)?;
    Ok(())
}

/// A channel's details. Only admins and members may read it.
pub fn channel_info(conn: &Connection, actor: &str, channel_id: &str) -> ApiResult<ChannelInfo> {
    let info: Option<ChannelInfo> = conn
        .query_row(
            "SELECT id, workspace_id, name FROM channels WHERE id = ?1",
            params![channel_id],
            |r| Ok(ChannelInfo { id: r.get(0)?, workspace_id: r.get(1)?, name: r.get(2)? }),
        )
        .optional()
        .map_err(db_err)?;
    let info = info.ok_or(StatusCode::NOT_FOUND)?;
    if !is_admin(conn, actor)? && !is_member(conn, actor, channel_id)? {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(info)
}

fn respond<T: Serialize>(ok: StatusCode, result: ApiResult<T>) -> Response {
    match result {
        Ok(body) => warp::reply::with_status(warp::reply::json(&body), ok).into_response(),
        Err(code) => warp::reply::with_status("", code).into_response(),
    }
}

fn with_db(db: &Db) -> impl Filter<Extract = (Db,), Error = Infallible> + Clone {
    let db = db.clone();
    warp::any().map(move || db.clone())
}

/// All workspace and channel routes. Each one needs a valid session.
pub fn routes(db: Db) -> warp::filters::BoxedFilter<(Response,)> {
    let list_workspaces = warp::get()
        .and(warp::path!("api" / "workspaces"))
        .and(require_session(db.clone()))
        .and(with_db(&db))
        .map(|uid: String, db: Db| respond(StatusCode::OK, workspace_tree(&db.lock().unwrap(), &uid)))
        .boxed();

    let post_workspace = warp::post()
        .and(warp::path!("api" / "workspaces"))
        .and(require_session(db.clone()))
        .and(warp::body::json::<NameBody>())
        .and(with_db(&db))
        .map(|uid: String, body: NameBody, db: Db| {
            respond(StatusCode::CREATED, create_workspace(&db.lock().unwrap(), &uid, &body.name))
        })
        .boxed();

    let post_channel = warp::post()
        .and(warp::path!("api" / "workspaces" / String / "channels"))
        .and(require_session(db.clone()))
        .and(warp::body::json::<NameBody>())
        .and(with_db(&db))
        .map(|ws: String, uid: String, body: NameBody, db: Db| {
            respond(StatusCode::CREATED, create_channel(&db.lock().unwrap(), &uid, &ws, &body.name))
        })
        .boxed();

    let post_member = warp::post()
        .and(warp::path!("api" / "channels" / String / "members"))
        .and(require_session(db.clone()))
        .and(warp::body::json::<MemberBody>())
        .and(with_db(&db))
        .map(|ch: String, uid: String, body: MemberBody, db: Db| {
            respond(
                StatusCode::NO_CONTENT,
                add_member(&db.lock().unwrap(), &uid, &ch, &body.user_id).map(|_| ()),
            )
        })
        .boxed();

    let get_channel = warp::get()
        .and(warp::path!("api" / "channels" / String))
        .and(require_session(db.clone()))
        .and(with_db(&db))
        .map(|ch: String, uid: String, db: Db| respond(StatusCode::OK, channel_info(&db.lock().unwrap(), &uid, &ch)))
        .boxed();

    list_workspaces
        .or(post_workspace)
        .unify()
        .boxed()
        .or(post_channel)
        .unify()
        .boxed()
        .or(post_member)
        .unify()
        .boxed()
        .or(get_channel)
        .unify()
        .boxed()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{create_session, handle_rejection, now};
    use std::sync::{Arc, Mutex};

    fn setup() -> Db {
        let conn = Connection::open_in_memory().unwrap();
        crate::db::init(&conn).unwrap();
        for (id, role) in [("admin1", "admin"), ("member1", "member"), ("outsider", "member")] {
            conn.execute(
                "INSERT INTO users (id, email, role, created_at) VALUES (?1, ?2, ?3, '2026-12-09T00:00:00Z')",
                params![id, format!("{id}@example.test"), role],
            )
            .unwrap();
        }
        Arc::new(Mutex::new(conn))
    }

    fn node_of(user: &str) -> String {
        format!("device-{user}-test-0001")
    }

    fn cookie(db: &Db, user: &str) -> String {
        let token = create_session(&db.lock().unwrap(), user, "100.64.0.7", now()).unwrap();
        assert!(crate::auth::bind_node(&db.lock().unwrap(), user, &node_of(user)).unwrap());
        format!("tpt_session={token}")
    }

    fn id_of(body: &[u8]) -> String {
        let v: serde_json::Value = serde_json::from_slice(body).unwrap();
        v["id"].as_str().unwrap().to_string()
    }

    #[tokio::test]
    async fn admin_creates_workspace_and_channel_and_hierarchy_is_returned() {
        let db = setup();
        let admin = cookie(&db, "admin1");
        let app = routes(db.clone()).recover(handle_rejection);

        let res = warp::test::request()
            .method("POST")
            .path("/api/workspaces")
            .header("cookie", &admin).header("x-tpt-node", node_of("admin1"))
            .json(&serde_json::json!({ "name": "TPT" }))
            .reply(&app)
            .await;
        assert_eq!(res.status(), 201);
        let ws = id_of(res.body());

        let res = warp::test::request()
            .method("POST")
            .path(&format!("/api/workspaces/{ws}/channels"))
            .header("cookie", &admin).header("x-tpt-node", node_of("admin1"))
            .json(&serde_json::json!({ "name": "general" }))
            .reply(&app)
            .await;
        assert_eq!(res.status(), 201);
        let ch = id_of(res.body());

        let res = warp::test::request()
            .method("GET")
            .path("/api/workspaces")
            .header("cookie", &admin).header("x-tpt-node", node_of("admin1"))
            .reply(&app)
            .await;
        assert_eq!(res.status(), 200);
        let tree: serde_json::Value = serde_json::from_slice(res.body()).unwrap();
        assert_eq!(tree[0]["name"], "TPT");
        assert_eq!(tree[0]["channels"][0]["id"], ch.as_str());
        assert_eq!(tree[0]["channels"][0]["name"], "general");
    }

    #[tokio::test]
    async fn non_member_gets_403_until_added() {
        let db = setup();
        let admin = cookie(&db, "admin1");
        let member = cookie(&db, "member1");
        let app = routes(db.clone()).recover(handle_rejection);

        let ws = id_of(
            warp::test::request()
                .method("POST")
                .path("/api/workspaces")
                .header("cookie", &admin).header("x-tpt-node", node_of("admin1"))
                .json(&serde_json::json!({ "name": "TPT" }))
                .reply(&app)
                .await
                .body(),
        );
        let ch = id_of(
            warp::test::request()
                .method("POST")
                .path(&format!("/api/workspaces/{ws}/channels"))
                .header("cookie", &admin).header("x-tpt-node", node_of("admin1"))
                .json(&serde_json::json!({ "name": "general" }))
                .reply(&app)
                .await
                .body(),
        );

        // Not a member: 403, and the tree is empty for them.
        let res = warp::test::request()
            .method("GET")
            .path(&format!("/api/channels/{ch}"))
            .header("cookie", &member).header("x-tpt-node", node_of("member1"))
            .reply(&app)
            .await;
        assert_eq!(res.status(), 403);
        let res = warp::test::request()
            .method("GET")
            .path("/api/workspaces")
            .header("cookie", &member).header("x-tpt-node", node_of("member1"))
            .reply(&app)
            .await;
        assert_eq!(res.body(), "[]");

        // A member cannot add others: 403.
        let res = warp::test::request()
            .method("POST")
            .path(&format!("/api/channels/{ch}/members"))
            .header("cookie", &member).header("x-tpt-node", node_of("member1"))
            .json(&serde_json::json!({ "user_id": "outsider" }))
            .reply(&app)
            .await;
        assert_eq!(res.status(), 403);

        // Admin adds the member: now they can read the channel.
        let res = warp::test::request()
            .method("POST")
            .path(&format!("/api/channels/{ch}/members"))
            .header("cookie", &admin).header("x-tpt-node", node_of("admin1"))
            .json(&serde_json::json!({ "user_id": "member1" }))
            .reply(&app)
            .await;
        assert_eq!(res.status(), 204);
        let res = warp::test::request()
            .method("GET")
            .path(&format!("/api/channels/{ch}"))
            .header("cookie", &member).header("x-tpt-node", node_of("member1"))
            .reply(&app)
            .await;
        assert_eq!(res.status(), 200);
    }
}
