//! Direct messages over WebSocket, saved to SQLite before delivery (spec section 4).
//!
//! A client sends {"to": "<user id>", "body": "..."} on /ws. The server saves the
//! message, then sends it to every open socket of the sender and of the recipient.
//!
//! The socket traits come from warp (warp::Stream and warp::Sink, which are the
//! futures_util traits). Using them directly keeps the dependency list to the
//! approved manifest, so the StreamExt and SinkExt helpers are not used.

use crate::auth::require_bound_session_with_ip;
use crate::db::Db;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::future::poll_fn;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use warp::reply::Response;
use warp::ws::{Message, WebSocket, Ws};
use warp::{Filter, Reply, Sink, Stream};

/// Open sockets, by user id. Each socket has a channel that the hub pushes text into.
#[derive(Default)]
pub struct Hub {
    clients: Mutex<HashMap<String, Vec<UnboundedSender<String>>>>,
}

impl Hub {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a new socket for the user. Called before the upgrade reply is sent,
    /// so the socket is ready as soon as the client sees the connection open.
    pub fn connect(&self, user: &str) -> UnboundedReceiver<String> {
        let (tx, rx) = unbounded_channel();
        self.clients.lock().unwrap().entry(user.to_string()).or_default().push(tx);
        rx
    }

    /// Sends text to every open socket of the user. Dead sockets are removed.
    pub fn send_to(&self, user: &str, text: &str) {
        if let Some(list) = self.clients.lock().unwrap().get_mut(user) {
            list.retain(|tx| tx.send(text.to_string()).is_ok());
        }
    }
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct DirectMessage {
    pub id: String,
    pub from: String,
    pub to: String,
    pub body: String,
    pub created_at: String,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct ChannelMessage {
    pub id: String,
    pub from: String,
    pub channel: String,
    pub body: String,
    pub created_at: String,
}

/// A client sends either {"to": ...} (direct message) or {"channel": ...} (channel message).
#[derive(Deserialize)]
struct Outgoing {
    #[serde(default)]
    to: Option<String>,
    #[serde(default)]
    channel: Option<String>,
    body: String,
}

/// Saves a channel message. Only a member of the channel may post to it.
pub fn store_channel_message(conn: &Connection, from: &str, channel: &str, body: &str) -> Result<ChannelMessage, String> {
    if body.trim().is_empty() {
        return Err("message is empty".into());
    }
    let member: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM memberships WHERE user_id = ?1 AND channel_id = ?2",
            params![from, channel],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    if member.is_none() {
        return Err("not a member of that channel".into());
    }
    let msg = ChannelMessage {
        id: uuid::Uuid::new_v4().to_string(),
        from: from.to_string(),
        channel: channel.to_string(),
        body: body.to_string(),
        created_at: crate::clock::now_rfc3339(),
    };
    conn.execute(
        "INSERT INTO messages (id, sender_id, channel_id, recipient_id, body, created_at)
         VALUES (?1, ?2, ?3, NULL, ?4, ?5)",
        params![msg.id, msg.from, msg.channel, msg.body, msg.created_at],
    )
    .map_err(|e| e.to_string())?;
    Ok(msg)
}

/// Every user in the channel, for delivery.
pub(crate) fn channel_members(conn: &Connection, channel: &str) -> Result<Vec<String>, String> {
    let mut stmt = conn
        .prepare("SELECT user_id FROM memberships WHERE channel_id = ?1")
        .map_err(|e| e.to_string())?;
    let rows = stmt.query_map(params![channel], |r| r.get(0)).map_err(|e| e.to_string())?;
    rows.collect::<rusqlite::Result<Vec<String>>>().map_err(|e| e.to_string())
}

/// Saves a direct message. Refuses an empty body or an unknown recipient.
pub fn store_direct_message(conn: &Connection, from: &str, to: &str, body: &str) -> Result<DirectMessage, String> {
    if body.trim().is_empty() {
        return Err("message is empty".into());
    }
    let recipient: Option<i64> = conn
        .query_row("SELECT 1 FROM users WHERE id = ?1", params![to], |r| r.get(0))
        .optional()
        .map_err(|e| e.to_string())?;
    if recipient.is_none() {
        return Err("recipient not found".into());
    }
    let msg = DirectMessage {
        id: uuid::Uuid::new_v4().to_string(),
        from: from.to_string(),
        to: to.to_string(),
        body: body.to_string(),
        created_at: crate::clock::now_rfc3339(),
    };
    conn.execute(
        "INSERT INTO messages (id, sender_id, channel_id, recipient_id, body, created_at)
         VALUES (?1, ?2, NULL, ?3, ?4, ?5)",
        params![msg.id, msg.from, msg.to, msg.body, msg.created_at],
    )
    .map_err(|e| e.to_string())?;
    Ok(msg)
}

/// Handles one client message: save it, then deliver it to the sender and the recipient.
fn handle_incoming(db: &Db, hub: &Hub, from: &str, text: &str) -> Result<(), String> {
    let out: Outgoing = serde_json::from_str(text).map_err(|e| format!("bad message: {e}"))?;
    let conn = db.lock().unwrap();
    match (out.channel, out.to) {
        (Some(channel), None) => {
            let saved = store_channel_message(&conn, from, &channel, &out.body)?;
            let members = channel_members(&conn, &channel)?;
            drop(conn);
            let json = serde_json::to_string(&saved).unwrap();
            for member in members {
                hub.send_to(&member, &json);
            }
            Ok(())
        }
        (None, Some(to)) => {
            let saved = store_direct_message(&conn, from, &to, &out.body)?;
            drop(conn);
            let json = serde_json::to_string(&saved).unwrap();
            hub.send_to(from, &json);
            if to != from {
                hub.send_to(&to, &json);
            }
            Ok(())
        }
        _ => Err("send either a direct message (to) or a channel message (channel), not both".into()),
    }
}

async fn send_text(ws: &mut WebSocket, text: String) -> Result<(), warp::Error> {
    poll_fn(|cx| Pin::new(&mut *ws).poll_ready(cx)).await?;
    Pin::new(&mut *ws).start_send(Message::text(text))?;
    poll_fn(|cx| Pin::new(&mut *ws).poll_flush(cx)).await
}

/// Runs one socket until it closes. Reads client messages and writes pushed ones.
async fn run_socket(mut ws: WebSocket, user: String, db: Db, hub: Arc<Hub>, mut inbox: UnboundedReceiver<String>) {
    enum Event {
        Frame(Option<Result<Message, warp::Error>>),
        Push(Option<String>),
    }

    loop {
        let event = tokio::select! {
            frame = poll_fn(|cx| Pin::new(&mut ws).poll_next(cx)) => Event::Frame(frame),
            push = inbox.recv() => Event::Push(push),
        };
        match event {
            Event::Push(Some(text)) => {
                if send_text(&mut ws, text).await.is_err() {
                    break;
                }
            }
            Event::Push(None) | Event::Frame(None) | Event::Frame(Some(Err(_))) => break,
            Event::Frame(Some(Ok(msg))) => {
                if msg.is_close() {
                    break;
                }
                if !msg.is_text() {
                    continue;
                }
                let text = msg.to_str().unwrap_or("");
                if let Err(e) = handle_incoming(&db, &hub, &user, text) {
                    let error = serde_json::json!({ "error": e }).to_string();
                    if send_text(&mut ws, error).await.is_err() {
                        break;
                    }
                }
            }
        }
    }
}

/// The /ws route. The session cookie and the bound device (?node=...) are checked before the
/// upgrade, so an unauthenticated client, or one on another device, never gets a socket.
pub fn ws_route(db: Db, hub: Arc<Hub>) -> warp::filters::BoxedFilter<(Response,)> {
    warp::path!("ws")
        .and(require_bound_session_with_ip(db.clone()).map(|(user, _ip): (String, String)| user))
        .and(warp::ws())
        .map(move |user: String, ws: Ws| {
            let inbox = hub.connect(&user);
            let (db, hub) = (db.clone(), hub.clone());
            ws.on_upgrade(move |socket| run_socket(socket, user, db, hub, inbox)).into_response()
        })
        .boxed()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{bind_node, create_session, handle_rejection, now};
    const NODE_A: &str = "device-chat-test-aaaa";
    const NODE_B: &str = "device-chat-test-bbbb";
    use crate::db;
    use std::path::PathBuf;
    use std::time::Duration;
    use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest, http::HeaderValue, Message as ClientMessage};

    async fn recv_text<S>(ws: &mut S) -> String
    where
        S: Stream<Item = Result<ClientMessage, tungstenite::Error>> + Unpin,
    {
        let msg = poll_fn(|cx| Pin::new(&mut *ws).poll_next(cx)).await.unwrap().unwrap();
        msg.into_text().unwrap()
    }

    async fn send_text_client<S>(ws: &mut S, text: &str)
    where
        S: Sink<ClientMessage, Error = tungstenite::Error> + Unpin,
    {
        poll_fn(|cx| Pin::new(&mut *ws).poll_ready(cx)).await.unwrap();
        Pin::new(&mut *ws).start_send(ClientMessage::text(text)).unwrap();
        poll_fn(|cx| Pin::new(&mut *ws).poll_flush(cx)).await.unwrap();
    }

    #[test]
    fn empty_message_and_unknown_recipient_are_refused() {
        let conn = Connection::open_in_memory().unwrap();
        db::init(&conn).unwrap();
        conn.execute(
            "INSERT INTO users (id, email, role, created_at) VALUES ('alice', 'a@example.test', 'member', 'x')",
            [],
        )
        .unwrap();
        assert!(store_direct_message(&conn, "alice", "alice", "   ").is_err());
        assert_eq!(
            store_direct_message(&conn, "alice", "nobody", "hi"),
            Err("recipient not found".to_string())
        );
    }

    #[test]
    fn channel_message_reaches_members_only() {
        let conn = Connection::open_in_memory().unwrap();
        db::init(&conn).unwrap();
        conn.execute_batch(
            "INSERT INTO users (id, email, role, created_at) VALUES
               ('alice', 'a@example.test', 'member', 'x'),
               ('bob', 'b@example.test', 'member', 'x'),
               ('carol', 'c@example.test', 'member', 'x');
             INSERT INTO workspaces (id, name, created_at) VALUES ('w1', 'TPT', 'x');
             INSERT INTO channels (id, workspace_id, name, created_at) VALUES ('c1', 'w1', 'general', 'x');
             INSERT INTO memberships (user_id, channel_id) VALUES ('alice', 'c1'), ('bob', 'c1');",
        )
        .unwrap();

        // Carol is not in the channel, so her post is refused.
        assert_eq!(
            store_channel_message(&conn, "carol", "c1", "hi"),
            Err("not a member of that channel".to_string())
        );

        // Alice posts; the channel has alice and bob as members.
        let saved = store_channel_message(&conn, "alice", "c1", "hello channel").unwrap();
        assert_eq!(channel_members(&conn, "c1").unwrap().len(), 2);

        let db: Db = Arc::new(Mutex::new(conn));
        let hub = Hub::new();
        let mut alice_rx = hub.connect("alice");
        let mut bob_rx = hub.connect("bob");
        let mut carol_rx = hub.connect("carol");
        handle_incoming(&db, &hub, "alice", r#"{"channel":"c1","body":"hello again"}"#).unwrap();

        let a: serde_json::Value = serde_json::from_str(&alice_rx.try_recv().unwrap()).unwrap();
        let b: serde_json::Value = serde_json::from_str(&bob_rx.try_recv().unwrap()).unwrap();
        assert_eq!(a["body"], "hello again");
        assert_eq!(a["channel"], "c1");
        assert_eq!(a["id"], b["id"]);
        assert!(carol_rx.try_recv().is_err(), "non-member received a channel message");
        assert_ne!(saved.id, a["id"].as_str().unwrap());
    }

    #[tokio::test]
    async fn websocket_without_session_is_refused() {
        let conn = Connection::open_in_memory().unwrap();
        db::init(&conn).unwrap();
        conn.execute(
            "INSERT INTO users (id, email, role, created_at) VALUES ('alice', 'a@example.test', 'member', 'x')",
            [],
        )
        .unwrap();
        let token = create_session(&conn, "alice", "100.64.0.7", now()).unwrap();
        assert!(bind_node(&conn, "alice", NODE_A).unwrap());
        let db: Db = Arc::new(Mutex::new(conn));

        let routes = ws_route(db, Arc::new(Hub::new())).recover(handle_rejection);
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = warp::serve(routes).incoming(listener).run();
        tokio::spawn(server);

        // Upgrade with the given cookie header, or with none.
        let try_connect = |cookie: Option<String>, node: Option<&'static str>| async move {
            let url = match node {
                Some(n) => format!("ws://{addr}/ws?node={n}"),
                None => format!("ws://{addr}/ws"),
            };
            let mut req = url.into_client_request().unwrap();
            if let Some(c) = cookie {
                req.headers_mut().insert("cookie", HeaderValue::from_str(&c).unwrap());
            }
            tokio_tungstenite::connect_async(req).await.map(|(ws, _)| ws)
        };

        // No cookie: refused before the upgrade, with 401.
        match try_connect(None, Some(NODE_A)).await {
            Err(tungstenite::Error::Http(resp)) => assert_eq!(resp.status(), 401),
            other => panic!("expected 401 refusal without a cookie, got {:?}", other.map(|_| "a socket")),
        }

        // A cookie that is not a live session: refused the same way.
        match try_connect(Some("tpt_session=not-a-real-token".into()), Some(NODE_A)).await {
            Err(tungstenite::Error::Http(resp)) => assert_eq!(resp.status(), 401),
            other => panic!("expected 401 refusal for a bad cookie, got {:?}", other.map(|_| "a socket")),
        }

        // Control: the valid session does get a socket, so the refusals above are not a broken route.
        assert!(try_connect(Some(format!("tpt_session={token}")), Some(NODE_A)).await.is_ok());

        // The right cookie from another device, or with no device, is refused the same way.
        for node in [Some(NODE_B), None] {
            match try_connect(Some(format!("tpt_session={token}")), node).await {
                Err(tungstenite::Error::Http(resp)) => assert_eq!(resp.status(), 401),
                other => panic!("expected 401 for node {node:?}, got {:?}", other.map(|_| "a socket")),
            }
        }
    }

    #[tokio::test]
    async fn direct_message_reaches_both_sockets_and_survives_restart() {
        let path: PathBuf = std::env::temp_dir().join(format!("tpt-comms-test-{}.sqlite3", uuid::Uuid::new_v4()));

        // Two members, each with a live session, on a file database.
        let conn = db::open(&path).unwrap();
        for id in ["alice", "bob"] {
            conn.execute(
                "INSERT INTO users (id, email, role, created_at) VALUES (?1, ?2, 'member', 'x')",
                params![id, format!("{id}@example.test")],
            )
            .unwrap();
        }
        let token_a = create_session(&conn, "alice", "100.64.0.7", now()).unwrap();
        assert!(bind_node(&conn, "alice", NODE_A).unwrap());
        let token_b = create_session(&conn, "bob", "100.64.0.8", now()).unwrap();
        assert!(bind_node(&conn, "bob", NODE_B).unwrap());
        let db: Db = Arc::new(Mutex::new(conn));

        let hub = Arc::new(Hub::new());
        let routes = ws_route(db.clone(), hub).recover(handle_rejection);
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = warp::serve(routes).incoming(listener).run();
        let server_task = tokio::spawn(server);

        let connect = |token: String, node: &'static str| async move {
            let mut req = format!("ws://{addr}/ws?node={node}").into_client_request().unwrap();
            req.headers_mut()
                .insert("cookie", HeaderValue::from_str(&format!("tpt_session={token}")).unwrap());
            tokio_tungstenite::connect_async(req).await.unwrap().0
        };
        let mut alice = connect(token_a, NODE_A).await;
        let mut bob = connect(token_b, NODE_B).await;

        send_text_client(&mut alice, r#"{"to":"bob","body":"hi bob"}"#).await;

        let timeout = Duration::from_secs(5);
        let a_json: serde_json::Value =
            serde_json::from_str(&tokio::time::timeout(timeout, recv_text(&mut alice)).await.unwrap()).unwrap();
        let b_json: serde_json::Value =
            serde_json::from_str(&tokio::time::timeout(timeout, recv_text(&mut bob)).await.unwrap()).unwrap();
        assert_eq!(a_json["body"], "hi bob");
        assert_eq!(b_json["body"], "hi bob");
        assert_eq!(a_json["id"], b_json["id"]);
        assert_eq!(b_json["from"], "alice");
        assert_eq!(b_json["to"], "bob");
        let id = b_json["id"].as_str().unwrap().to_string();

        // Restart: stop the server and drop every connection.
        server_task.abort();
        drop(alice);
        drop(bob);
        drop(db);

        // A fresh connection to the same file still has the message.
        let reopened = db::open(&path).unwrap();
        let (body, from, to): (String, String, String) = reopened
            .query_row(
                "SELECT body, sender_id, recipient_id FROM messages WHERE id = ?1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!((body.as_str(), from.as_str(), to.as_str()), ("hi bob", "alice", "bob"));

        drop(reopened);
        let _ = std::fs::remove_file(&path);
    }
}
