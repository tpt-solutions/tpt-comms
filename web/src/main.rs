//! The tpt-comms web client: sign in, pick a channel, read its history, send and
//! receive channel messages, see who is online, and share files.
//!
//! Talks to the server on the same origin: POST /api/dev/login, GET /api/workspaces,
//! GET /api/channels/{id}/{messages,members,files}, POST /api/files, GET /api/files/{id},
//! POST /api/presence/heartbeat, GET /api/search, POST /api/invites, POST /api/invites/accept,
//! and the /ws WebSocket. Built with Trunk into web/dist.

use gloo_net::http::Request;
use leptos::mount::mount_to_body;
use leptos::prelude::*;
use leptos::task::spawn_local;
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::Value;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use web_sys::{HtmlInputElement, MessageEvent, WebSocket};

/// How often the browser tells the server it is still here (spec section 4, presence).
const HEARTBEAT_MS: i32 = 10_000;
const NODE_KEY: &str = "tpt-node-id";

/// This browser's device ID (the node ID). Random, made once, kept in local storage. The server
/// keeps only its hash, bound to one user, and the WebSocket and heartbeat need it.
/// None if the browser has no secure random source, so no weak ID is ever used.
fn node_id() -> Option<String> {
    let window = web_sys::window()?;
    let storage = window.local_storage().ok().flatten();
    if let Some(id) = storage.as_ref().and_then(|s| s.get_item(NODE_KEY).ok().flatten()) {
        if id.len() >= 16 {
            return Some(id);
        }
    }
    let mut bytes = [0u8; 16];
    window.crypto().ok()?.get_random_values_with_u8_array(&mut bytes).ok()?;
    let id: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    if let Some(s) = storage {
        let _ = s.set_item(NODE_KEY, &id);
    }
    Some(id)
}

#[derive(Deserialize, Clone, PartialEq)]
struct Channel {
    id: String,
    name: String,
}

#[derive(Deserialize, Clone, PartialEq)]
struct Workspace {
    name: String,
    channels: Vec<Channel>,
}

/// A message as the history route returns it.
#[derive(Deserialize, Clone, PartialEq)]
struct HistoryItem {
    from: String,
    channel: String,
    body: String,
}

#[derive(Deserialize, Clone, PartialEq)]
struct Member {
    id: String,
    email: String,
    online: bool,
}

#[derive(Deserialize, Clone, PartialEq)]
struct SharedFile {
    id: String,
    file_name: String,
    size_bytes: i64,
    uploader_id: String,
}

#[derive(Clone, PartialEq)]
struct ChatLine {
    channel: String,
    from: String,
    body: String,
}

/// The open socket, kept in the reactive arena (WebSocket is not Send).
type Socket = StoredValue<Option<WebSocket>, LocalStorage>;

/// GET a JSON route on this server. Err carries a short message for the status line.
/// Adds this browser's device ID to an API path. Every guarded route needs it (see auth.rs).
fn with_node(path: &str) -> String {
    let node = node_id().unwrap_or_default();
    let sep = if path.contains('?') { '&' } else { '?' };
    format!("{path}{sep}node={node}")
}

async fn get_json<T: DeserializeOwned>(url: &str) -> Result<T, String> {
    let resp = Request::get(&with_node(url)).send().await.map_err(|e| e.to_string())?;
    if !resp.ok() {
        return Err(format!("HTTP {}", resp.status()));
    }
    resp.json::<T>().await.map_err(|e| e.to_string())
}

/// The workspace tree for the signed-in user. Err when there is no valid session.
async fn load_workspaces() -> Result<Vec<Workspace>, String> {
    get_json("/api/workspaces").await.map_err(|_| "not signed in".to_string())
}

async fn dev_login(email: &str) -> Result<(), String> {
    let node = node_id().ok_or("This browser cannot make a device ID.")?;
    let body = serde_json::json!({ "email": email, "node_id": node });
    let resp = Request::post("/api/dev/login")
        .json(&body)
        .map_err(|e| e.to_string())?
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if resp.ok() {
        Ok(())
    } else {
        Err(format!("sign-in failed (HTTP {})", resp.status()))
    }
}

/// The invite token in the page address (?invite=...), if there is one.
fn invite_from_url() -> Option<String> {
    let search = web_sys::window()?.location().search().ok()?;
    search
        .trim_start_matches('?')
        .split('&')
        .find_map(|kv| kv.strip_prefix("invite="))
        .map(|t| t.to_string())
}

/// Removes the query string from the address bar, so a reload does not try the invite again.
fn clear_query() {
    if let Some(history) = web_sys::window().and_then(|w| w.history().ok()) {
        let _ = history.replace_state_with_url(&JsValue::NULL, "", Some("/"));
    }
}

/// Signs in with an invite link. Err is a message for the status line.
async fn accept_invite(token: &str) -> Result<(), String> {
    let node = node_id().ok_or("This browser cannot make a device ID.")?;
    let body = serde_json::json!({ "token": token, "node_id": node });
    let resp = Request::post("/api/invites/accept")
        .json(&body)
        .map_err(|e| e.to_string())?
        .send()
        .await
        .map_err(|e| e.to_string())?;
    match resp.status() {
        200 => Ok(()),
        410 => Err("This invite has expired or was already used. Ask for a new one.".into()),
        403 => Err("This account is already linked to another device. Ask an admin to reset it.".into()),
        _ => Err("This invite link is not valid.".into()),
    }
}

#[derive(Deserialize)]
struct Sent {
    sent_to: String,
    delivery: String,
}

/// Creates an invite (admins only). The server emails the link. Returns a status line for the admin.
async fn create_invite(email: &str, role: &str) -> Result<String, String> {
    let body = serde_json::json!({ "email": email, "role": role });
    let resp = Request::post(&with_node("/api/invites"))
        .json(&body)
        .map_err(|e| e.to_string())?
        .send()
        .await
        .map_err(|e| e.to_string())?;
    match resp.status() {
        200 | 201 => {}
        403 => return Err("Only admins can invite people.".into()),
        503 => return Err("The invitation email could not be sent. Nothing was created. Try again later.".into()),
        _ => return Err("Invite failed. Check the email address.".into()),
    }
    let sent: Sent = resp.json().await.map_err(|e| e.to_string())?;
    Ok(match sent.delivery.as_str() {
        "smtp" => format!("Invitation emailed to {}. The link works once, for 15 minutes.", sent.sent_to),
        _ => format!(
            "Invitation saved for {} on the server (no mail server is configured, so it is in the outbox folder).",
            sent.sent_to
        ),
    })
}

/// Searches messages in one channel. Empty channel means no channel filter.
async fn run_search(text: &str, channel: &str) -> Result<Vec<HistoryItem>, String> {
    let node = node_id().unwrap_or_default();
    let mut params: Vec<(&str, &str)> = vec![("q", text), ("node", node.as_str())];
    if !channel.is_empty() {
        params.push(("channel", channel));
    }
    let resp = Request::get("/api/search")
        .query(params)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.ok() {
        return Err(format!("Search failed (HTTP {}).", resp.status()));
    }
    resp.json::<Vec<HistoryItem>>().await.map_err(|e| e.to_string())
}

/// Sends a heartbeat every 10 seconds. Before sign-in the server answers 401, which is harmless.
fn start_heartbeat() {
    let tick = Closure::<dyn FnMut()>::new(|| {
        let Some(node) = node_id() else { return };
        spawn_local(async move {
            let _ = Request::post(&format!("/api/presence/heartbeat?node={node}")).send().await;
        });
    });
    if let Some(window) = web_sys::window() {
        let _ = window.set_interval_with_callback_and_timeout_and_arguments_0(
            tick.as_ref().unchecked_ref(),
            HEARTBEAT_MS,
        );
    }
    // The timer lives as long as the page.
    tick.forget();
}

/// Opens the WebSocket to this server, using wss:// when the page is https.
fn open_socket(messages: RwSignal<Vec<ChatLine>>, status: RwSignal<String>) -> Result<WebSocket, JsValue> {
    let location = web_sys::window().unwrap().location();
    let scheme = if location.protocol()? == "https:" { "wss" } else { "ws" };
    let node = node_id().ok_or_else(|| JsValue::from_str("This browser cannot make a device ID."))?;
    let ws = WebSocket::new(&format!("{scheme}://{}/ws?node={node}", location.host()?))?;
    let on_message = Closure::<dyn FnMut(MessageEvent)>::new(move |event: MessageEvent| {
        let Some(text) = event.data().as_string() else { return };
        let Ok(v) = serde_json::from_str::<Value>(&text) else { return };
        if let Some(err) = v["error"].as_str() {
            status.set(format!("Server: {err}"));
        } else if let (Some(channel), Some(from), Some(body)) =
            (v["channel"].as_str(), v["from"].as_str(), v["body"].as_str())
        {
            messages.update(|m| {
                m.push(ChatLine {
                    channel: channel.into(),
                    from: from.into(),
                    body: body.into(),
                })
            });
        }
    });
    ws.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
    // One socket per page load, so the handler lives as long as the page.
    on_message.forget();
    Ok(ws)
}

/// Loads the channel list and opens the socket. Leaves the page signed out on failure.
async fn start_session(
    socket: Socket,
    workspaces: RwSignal<Vec<Workspace>>,
    signed_in: RwSignal<bool>,
    messages: RwSignal<Vec<ChatLine>>,
    status: RwSignal<String>,
) {
    match load_workspaces().await {
        Ok(list) => {
            workspaces.set(list);
            signed_in.set(true);
            status.set(String::new());
            match open_socket(messages, status) {
                Ok(ws) => socket.set_value(Some(ws)),
                Err(_) => status.set("Could not open the live connection.".into()),
            }
        }
        Err(_) => signed_in.set(false),
    }
}

/// Everything shown for one channel: its history, its members, and its files.
#[derive(Clone, Copy)]
struct ChannelView {
    messages: RwSignal<Vec<ChatLine>>,
    roster: RwSignal<Vec<Member>>,
    files: RwSignal<Vec<SharedFile>>,
    status: RwSignal<String>,
}

async fn load_channel(id: String, view: ChannelView) {
    match get_json::<Vec<HistoryItem>>(&format!("/api/channels/{id}/messages")).await {
        Ok(list) => view.messages.update(|m| {
            m.retain(|x| x.channel != id);
            m.extend(list.into_iter().map(|h| ChatLine {
                channel: h.channel,
                from: h.from,
                body: h.body,
            }));
        }),
        Err(e) => view.status.set(format!("Could not load messages ({e}).")),
    }
    if let Ok(list) = get_json::<Vec<Member>>(&format!("/api/channels/{id}/members")).await {
        view.roster.set(list);
    }
    if let Ok(list) = get_json::<Vec<SharedFile>>(&format!("/api/channels/{id}/files")).await {
        view.files.set(list);
    }
}

/// The member's email for a user id, or the id itself when the roster does not list them.
fn display_name(roster: &[Member], user_id: &str) -> String {
    roster
        .iter()
        .find(|m| m.id == user_id)
        .map(|m| m.email.clone())
        .unwrap_or_else(|| user_id.to_string())
}

fn size_text(bytes: i64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{} KB", (bytes / 1024).max(1))
    }
}

#[component]
fn App() -> impl IntoView {
    let workspaces = RwSignal::new(Vec::<Workspace>::new());
    let signed_in = RwSignal::new(false);
    let email = RwSignal::new(String::new());
    let channel = RwSignal::new(String::new());
    let draft = RwSignal::new(String::new());
    let messages = RwSignal::new(Vec::<ChatLine>::new());
    let status = RwSignal::new(String::new());
    let roster = RwSignal::new(Vec::<Member>::new());
    let files = RwSignal::new(Vec::<SharedFile>::new());
    let socket: Socket = StoredValue::new_local(None);
    let view = ChannelView { messages, roster, files, status };
    let search_text = RwSignal::new(String::new());
    let search_results = RwSignal::new(Vec::<ChatLine>::new());
    let invite_email = RwSignal::new(String::new());
    let invite_role = RwSignal::new("member".to_string());
    let invite_link = RwSignal::new(String::new());

    start_heartbeat();

    // Arriving by an invite link: accept it first. Then sign in, from the new session or an old one.
    let invite = invite_from_url();
    spawn_local(async move {
        if let Some(token) = invite {
            clear_query();
            if let Err(e) = accept_invite(&token).await {
                status.set(e);
            }
        }
        start_session(socket, workspaces, signed_in, messages, status).await;
    });

    let on_login = move |_: leptos::ev::MouseEvent| {
        let address = email.get().trim().to_string();
        spawn_local(async move {
            match dev_login(&address).await {
                Ok(()) => start_session(socket, workspaces, signed_in, messages, status).await,
                Err(e) => status.set(e),
            }
        });
    };

    let on_select = move |id: String| {
        channel.set(id.clone());
        status.set(String::new());
        spawn_local(load_channel(id, view));
    };

    let on_send = move |_: leptos::ev::MouseEvent| {
        let body = draft.get();
        if body.trim().is_empty() {
            return;
        }
        let channel_id = channel.get();
        if channel_id.is_empty() {
            status.set("Pick a channel first.".into());
            return;
        }
        let payload = serde_json::json!({ "channel": channel_id, "body": body }).to_string();
        let sent = socket.with_value(|ws| match ws {
            Some(ws) => ws.send_with_str(&payload).is_ok(),
            None => false,
        });
        if !sent && socket.with_value(|ws| ws.is_none()) {
            status.set("Not connected.".into());
            return;
        }
        if sent {
            draft.set(String::new());
        } else {
            status.set("Send failed.".into());
        }
    };

    let on_file = move |ev: leptos::ev::Event| {
        let input: HtmlInputElement = event_target(&ev);
        let Some(file) = input.files().and_then(|list| list.get(0)) else { return };
        let channel_id = channel.get();
        if channel_id.is_empty() {
            status.set("Pick a channel first.".into());
            input.set_value("");
            return;
        }
        let name = file.name();
        status.set(format!("Uploading {name}..."));
        input.set_value("");
        spawn_local(async move {
            let node = node_id().unwrap_or_default();
            let sent = match Request::post("/api/files")
                .query([("channel", channel_id.as_str()), ("name", name.as_str()), ("node", node.as_str())])
                .body(file)
            {
                Ok(req) => req.send().await.map_err(|e| e.to_string()),
                Err(e) => Err(e.to_string()),
            };
            match sent {
                Ok(resp) if resp.ok() => {
                    status.set(format!("Uploaded {name}."));
                    if let Ok(list) = get_json::<Vec<SharedFile>>(&format!("/api/channels/{channel_id}/files")).await {
                        files.set(list);
                    }
                }
                Ok(resp) => status.set(format!("Upload failed (HTTP {}).", resp.status())),
                Err(e) => status.set(format!("Upload failed: {e}")),
            }
        });
    };

    let on_search = move |_: leptos::ev::MouseEvent| {
        let text = search_text.get();
        if text.trim().is_empty() {
            return;
        }
        let channel_id = channel.get();
        spawn_local(async move {
            match run_search(&text, &channel_id).await {
                Ok(list) => search_results.set(
                    list.into_iter()
                        .map(|h| ChatLine { channel: h.channel, from: h.from, body: h.body })
                        .collect(),
                ),
                Err(e) => status.set(e),
            }
        });
    };

    let on_invite = move |_: leptos::ev::MouseEvent| {
        let (address, role) = (invite_email.get().trim().to_string(), invite_role.get());
        spawn_local(async move {
            match create_invite(&address, &role).await {
                Ok(message) => invite_link.set(message),
                Err(e) => status.set(e),
            }
        });
    };

    view! {
        <main>
            <h1>"tpt-comms"</h1>
            <p class="status">{move || status.get()}</p>
            <Show when=move || !signed_in.get() fallback=|| ()>
                <div class="login">
                    <input
                        type="email"
                        placeholder="your email"
                        prop:value=move || email.get()
                        on:input=move |ev| email.set(event_target_value(&ev))
                    />
                    <button on:click=on_login>"Sign in"</button>
                </div>
            </Show>
            <Show when=move || signed_in.get() fallback=|| ()>
                <div class="chat">
                    <nav>
                        {move || {
                            workspaces
                                .get()
                                .into_iter()
                                .map(|ws| {
                                    let channels = ws
                                        .channels
                                        .into_iter()
                                        .map(|c| {
                                            let id = c.id.clone();
                                            view! {
                                                <li>
                                                    <button on:click=move |_| on_select(id.clone())>
                                                        {format!("#{}", c.name)}
                                                    </button>
                                                </li>
                                            }
                                        })
                                        .collect_view();
                                    view! {
                                        <h2>{ws.name}</h2>
                                        <ul>{channels}</ul>
                                    }
                                })
                                .collect_view()
                        }}
                        <div class="invite">
                            <h3>"Invite someone"</h3>
                            <input
                                type="email"
                                placeholder="their email"
                                prop:value=move || invite_email.get()
                                on:input=move |ev| invite_email.set(event_target_value(&ev))
                            />
                            <select on:change=move |ev| invite_role.set(event_target_value(&ev))>
                                <option value="member">"member"</option>
                                <option value="admin">"admin"</option>
                            </select>
                            <button on:click=on_invite>"Create link"</button>
                            <p class="invite-link">{move || invite_link.get()}</p>
                        </div>
                    </nav>
                    <section>
                        <aside class="members">
                            <h3>"Members"</h3>
                            <ul>
                                {move || {
                                    roster
                                        .get()
                                        .into_iter()
                                        .map(|m| {
                                            let dot = if m.online { "online" } else { "offline" };
                                            view! { <li class=dot>{m.email}</li> }
                                        })
                                        .collect_view()
                                }}
                            </ul>
                        </aside>
                        <ol class="messages">
                            {move || {
                                let current = channel.get();
                                let members = roster.get();
                                messages
                                    .get()
                                    .into_iter()
                                    .filter(|m| m.channel == current)
                                    .map(|m| {
                                        let who = display_name(&members, &m.from);
                                        view! { <li><b>{who}</b>": "{m.body}</li> }
                                    })
                                    .collect_view()
                            }}
                        </ol>
                        <div class="composer">
                            <input
                                type="text"
                                placeholder="message"
                                prop:value=move || draft.get()
                                on:input=move |ev| draft.set(event_target_value(&ev))
                            />
                            <button on:click=on_send>"Send"</button>
                        </div>
                        <div class="search">
                            <h3>"Search this channel"</h3>
                            <input
                                type="text"
                                placeholder="words to find"
                                prop:value=move || search_text.get()
                                on:input=move |ev| search_text.set(event_target_value(&ev))
                            />
                            <button on:click=on_search>"Search"</button>
                            <ol class="results">
                                {move || {
                                    let members = roster.get();
                                    search_results
                                        .get()
                                        .into_iter()
                                        .map(|m| {
                                            let who = display_name(&members, &m.from);
                                            view! { <li><b>{who}</b>": "{m.body}</li> }
                                        })
                                        .collect_view()
                                }}
                            </ol>
                        </div>
                        <div class="files">
                            <h3>"Files"</h3>
                            <input type="file" on:change=on_file />
                            <ul>
                                {move || {
                                    let members = roster.get();
                                    files
                                        .get()
                                        .into_iter()
                                        .map(|f| {
                                            let uploader = display_name(&members, &f.uploader_id);
                                            let href = with_node(&format!("/api/files/{}", f.id));
                                            view! {
                                                <li>
                                                    <a href=href download=f.file_name.clone()>{f.file_name.clone()}</a>
                                                    {format!(" ({}, from {uploader})", size_text(f.size_bytes))}
                                                </li>
                                            }
                                        })
                                        .collect_view()
                                }}
                            </ul>
                        </div>
                    </section>
                </div>
            </Show>
        </main>
    }
}

fn main() {
    mount_to_body(App);
}
