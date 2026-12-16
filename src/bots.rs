//! Bot posts (spec section 5C, tpt-swarm, which will call this later; usable now by any script).
//!
//! A bot is a user with one token. The token is shown once and stored as a hash. It can
//! post only to the one channel it was created for.
//!
//! - POST /api/bots {"name", "channel_id"}          admin. Returns 201 {"user_id", "token"}.
//! - POST /api/bots/{user_id}/revoke                admin. Returns 204.
//! - POST /api/bot/messages {"body"}                header "Authorization: Bearer <token>".
//!                                                  Returns 201 {"id"} and delivers live.
//!
//! Errors: 400 bad name or empty body, 401 missing or revoked token, 403 not an admin, 404 unknown channel.

use crate::api::is_admin;
use crate::auth::{require_session, token_hash};
use crate::chat::{channel_members, store_channel_message, Hub};
use crate::clock::now_rfc3339;
use crate::db::Db;
use crate::routes::{json_with, status_only};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::convert::Infallible;
use std::sync::Arc;
use warp::http::StatusCode;
use warp::reply::Response;
use warp::Filter;

#[derive(Deserialize)]
struct NewBot {
    name: String,
    channel_id: String,
}

#[derive(Deserialize)]
struct BotPost {
    body: String,
}

#[derive(Serialize)]
pub struct CreatedBot {
    user_id: String,
    token: String,
}

#[derive(Serialize)]
struct Posted {
    id: String,
}

fn with_db(db: Db) -> impl Filter<Extract = (Db,), Error = Infallible> + Clone {
    warp::any().map(move || db.clone())
}

/// A name of 1 to 40 letters, digits, spaces, hyphens or underscores.
fn valid_name(name: &str) -> bool {
    let n = name.trim();
    !n.is_empty()
        && n.chars().count() <= 40
        && n.chars().all(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'))
}

/// Creates a bot user in the channel and returns its id and one-time token. Admins only.
pub fn create_bot(conn: &Connection, actor: &str, name: &str, channel_id: &str) -> Result<CreatedBot, StatusCode> {
    if !is_admin(conn, actor)? {
        return Err(StatusCode::FORBIDDEN);
    }
    if !valid_name(name) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let channel_exists: Option<i64> = conn
        .query_row("SELECT 1 FROM channels WHERE id = ?1", params![channel_id], |r| r.get(0))
        .optional()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if channel_exists.is_none() {
        return Err(StatusCode::NOT_FOUND);
    }
    let name = name.trim();
    let user_id = uuid::Uuid::new_v4().to_string();
    // The email is only a unique label. It is not a real address.
    let slug: String = name
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let email = format!("bot-{slug}-{}@bots.tpt.invalid", &user_id[..8]);
    let token = crate::auth::new_token();
    let stamp = now_rfc3339();
    conn.execute(
        "INSERT INTO users (id, email, role, created_at) VALUES (?1, ?2, 'member', ?3)",
        params![user_id, email, stamp],
    )
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    conn.execute(
        "INSERT INTO memberships (user_id, channel_id) VALUES (?1, ?2)",
        params![user_id, channel_id],
    )
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    conn.execute(
        "INSERT INTO bot_tokens (token_hash, user_id, channel_id, created_at) VALUES (?1, ?2, ?3, ?4)",
        params![token_hash(&token), user_id, channel_id, stamp],
    )
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(CreatedBot { user_id, token })
}

/// Stops a bot's token from working. Admins only.
pub fn revoke_bot(conn: &Connection, actor: &str, bot_user_id: &str) -> Result<(), StatusCode> {
    if !is_admin(conn, actor)? {
        return Err(StatusCode::FORBIDDEN);
    }
    let changed = conn
        .execute(
            "UPDATE bot_tokens SET revoked_at = ?1 WHERE user_id = ?2 AND revoked_at IS NULL",
            params![now_rfc3339(), bot_user_id],
        )
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if changed == 0 {
        Err(StatusCode::NOT_FOUND)
    } else {
        Ok(())
    }
}

/// Posts a message as the bot that owns `token`, then delivers it live to the channel's members.
pub fn post_as_bot(conn: &Connection, hub: &Hub, token: &str, body: &str) -> Result<String, StatusCode> {
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT user_id, channel_id FROM bot_tokens WHERE token_hash = ?1 AND revoked_at IS NULL",
            params![token_hash(token)],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let (bot_id, channel_id) = row.ok_or(StatusCode::UNAUTHORIZED)?;
    if body.trim().is_empty() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let saved = store_channel_message(conn, &bot_id, &channel_id, body).map_err(|_| StatusCode::FORBIDDEN)?;
    let json = serde_json::to_string(&saved).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    for member in channel_members(conn, &channel_id).unwrap_or_default() {
        hub.send_to(&member, &json);
    }
    Ok(saved.id)
}

fn bearer(header: Option<String>) -> Option<String> {
    header?.strip_prefix("Bearer ").map(|t| t.trim().to_string())
}

/// The bot routes. `hub` is used to deliver bot messages to open sockets.
pub fn routes(db: Db, hub: Arc<Hub>) -> warp::filters::BoxedFilter<(Response,)> {
    let create = warp::post()
        .and(warp::path!("api" / "bots"))
        .and(require_session(db.clone()))
        .and(warp::body::json::<NewBot>())
        .and(with_db(db.clone()))
        .map(|uid: String, body: NewBot, db: Db| {
            let conn = db.lock().unwrap();
            match create_bot(&conn, &uid, &body.name, &body.channel_id) {
                Ok(bot) => json_with(StatusCode::CREATED, &bot),
                Err(code) => status_only(code),
            }
        })
        .boxed();

    let revoke = warp::post()
        .and(warp::path!("api" / "bots" / String / "revoke"))
        .and(require_session(db.clone()))
        .and(with_db(db.clone()))
        .map(|bot: String, uid: String, db: Db| {
            let conn = db.lock().unwrap();
            match revoke_bot(&conn, &uid, &bot) {
                Ok(()) => status_only(StatusCode::NO_CONTENT),
                Err(code) => status_only(code),
            }
        })
        .boxed();

    let post = warp::post()
        .and(warp::path!("api" / "bot" / "messages"))
        .and(warp::header::optional::<String>("authorization"))
        .and(warp::body::json::<BotPost>())
        .and(with_db(db))
        .map(move |auth: Option<String>, body: BotPost, db: Db| {
            let Some(token) = bearer(auth) else {
                return status_only(StatusCode::UNAUTHORIZED);
            };
            let conn = db.lock().unwrap();
            match post_as_bot(&conn, &hub, &token, &body.body) {
                Ok(id) => json_with(StatusCode::CREATED, &Posted { id }),
                Err(code) => status_only(code),
            }
        })
        .boxed();

    create.or(revoke).unify().boxed().or(post).unify().boxed()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;
    use std::sync::Mutex;

    fn setup() -> (Db, String, String) {
        let conn = Connection::open_in_memory().unwrap();
        db::init(&conn).unwrap();
        crate::server::seed(&conn, "admin@tpt.local").unwrap();
        let admin: String = conn
            .query_row("SELECT id FROM users WHERE email = 'admin@tpt.local'", [], |r| r.get(0))
            .unwrap();
        let general: String = conn
            .query_row("SELECT id FROM channels WHERE name = 'general'", [], |r| r.get(0))
            .unwrap();
        (Arc::new(Mutex::new(conn)), admin, general)
    }

    #[test]
    fn bot_posts_to_its_channel_and_reaches_members_live() {
        let (db, admin, general) = setup();
        let hub = Hub::new();
        let conn = db.lock().unwrap();
        let mut admin_rx = hub.connect(&admin);

        let bot = create_bot(&conn, &admin, "Deploy Bot", &general).unwrap();
        assert!(bot.user_id.len() > 0);
        let id = post_as_bot(&conn, &hub, &bot.token, "release 1.4 is live").unwrap();

        let delivered: serde_json::Value = serde_json::from_str(&admin_rx.try_recv().unwrap()).unwrap();
        assert_eq!(delivered["body"], "release 1.4 is live");
        assert_eq!(delivered["id"], id.as_str());
        assert_eq!(delivered["from"], bot.user_id.as_str());
        let stored: i64 = conn
            .query_row("SELECT COUNT(*) FROM messages WHERE sender_id = ?1", params![bot.user_id], |r| r.get(0))
            .unwrap();
        assert_eq!(stored, 1);
    }

    #[test]
    fn only_admins_create_bots_and_names_and_channels_are_checked() {
        let (db, admin, general) = setup();
        let conn = db.lock().unwrap();
        conn.execute(
            "INSERT INTO users (id, email, role, created_at) VALUES ('m1', 'm@tpt.local', 'member', '2026-12-10T00:00:00Z')",
            [],
        )
        .unwrap();
        assert_eq!(create_bot(&conn, "m1", "bot", &general).err(), Some(StatusCode::FORBIDDEN));
        assert_eq!(create_bot(&conn, &admin, "   ", &general).err(), Some(StatusCode::BAD_REQUEST));
        assert_eq!(create_bot(&conn, &admin, "bot<script>", &general).err(), Some(StatusCode::BAD_REQUEST));
        assert_eq!(create_bot(&conn, &admin, "bot", "no-such-channel").err(), Some(StatusCode::NOT_FOUND));
    }

    #[test]
    fn revoked_or_wrong_tokens_cannot_post() {
        let (db, admin, general) = setup();
        let hub = Hub::new();
        let conn = db.lock().unwrap();
        let bot = create_bot(&conn, &admin, "ci", &general).unwrap();
        assert_eq!(post_as_bot(&conn, &hub, "not-a-token", "hi"), Err(StatusCode::UNAUTHORIZED));
        assert_eq!(post_as_bot(&conn, &hub, &bot.token, "  "), Err(StatusCode::BAD_REQUEST));

        revoke_bot(&conn, &admin, &bot.user_id).unwrap();
        assert_eq!(post_as_bot(&conn, &hub, &bot.token, "hi"), Err(StatusCode::UNAUTHORIZED));
        assert_eq!(revoke_bot(&conn, &admin, &bot.user_id), Err(StatusCode::NOT_FOUND));
    }

    #[tokio::test]
    async fn bot_route_needs_a_valid_bearer_token_over_http() {
        let (db, admin, general) = setup();
        let routes = routes(db.clone(), Arc::new(Hub::new()));
        let token = create_bot(&db.lock().unwrap(), &admin, "ci", &general).unwrap().token;

        let r = warp::test::request()
            .method("POST")
            .path("/api/bot/messages")
            .json(&serde_json::json!({ "body": "no header" }))
            .reply(&routes)
            .await;
        assert_eq!(r.status(), 401);

        let r = warp::test::request()
            .method("POST")
            .path("/api/bot/messages")
            .header("authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({ "body": "build 42 passed" }))
            .reply(&routes)
            .await;
        assert_eq!(r.status(), 201);
    }

    #[test]
    fn bearer_header_is_parsed() {
        assert_eq!(bearer(Some("Bearer abc".into())), Some("abc".into()));
        assert_eq!(bearer(Some("Basic abc".into())), None);
        assert_eq!(bearer(None), None);
    }
}
