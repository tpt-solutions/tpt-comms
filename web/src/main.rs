//! The tpt-comms web client: sign in, pick a channel, send and receive channel messages.
//!
//! Talks to the server on the same origin: GET /api/workspaces, POST /api/dev/login,
//! and the /ws WebSocket. Built with Trunk into web/dist.

use gloo_net::http::Request;
use leptos::mount::mount_to_body;
use leptos::prelude::*;
use leptos::task::spawn_local;
use serde::Deserialize;
use serde_json::Value;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use web_sys::{MessageEvent, WebSocket};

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

#[derive(Clone, PartialEq)]
struct ChatLine {
    channel: String,
    from: String,
    body: String,
}

/// The open socket, kept in the reactive arena (WebSocket is not Send).
type Socket = StoredValue<Option<WebSocket>, LocalStorage>;

/// The workspace tree for the signed-in user. Err when there is no valid session.
async fn load_workspaces() -> Result<Vec<Workspace>, String> {
    let resp = Request::get("/api/workspaces").send().await.map_err(|e| e.to_string())?;
    if !resp.ok() {
        return Err("not signed in".into());
    }
    resp.json().await.map_err(|e| e.to_string())
}

async fn dev_login(email: &str) -> Result<(), String> {
    let body = serde_json::json!({ "email": email });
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

/// Opens the WebSocket to this server, using wss:// when the page is https.
fn open_socket(messages: RwSignal<Vec<ChatLine>>, status: RwSignal<String>) -> Result<WebSocket, JsValue> {
    let location = web_sys::window().unwrap().location();
    let scheme = if location.protocol()? == "https:" { "wss" } else { "ws" };
    let ws = WebSocket::new(&format!("{scheme}://{}/ws", location.host()?))?;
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

#[component]
fn App() -> impl IntoView {
    let workspaces = RwSignal::new(Vec::<Workspace>::new());
    let signed_in = RwSignal::new(false);
    let email = RwSignal::new(String::new());
    let channel = RwSignal::new(String::new());
    let draft = RwSignal::new(String::new());
    let messages = RwSignal::new(Vec::<ChatLine>::new());
    let status = RwSignal::new(String::new());
    let socket: Socket = StoredValue::new_local(None);

    // Already signed in from an earlier visit?
    spawn_local(start_session(socket, workspaces, signed_in, messages, status));

    let on_login = {
        let socket = socket;
        move |_: leptos::ev::MouseEvent| {
            let address = email.get().trim().to_string();
            spawn_local(async move {
                match dev_login(&address).await {
                    Ok(()) => start_session(socket, workspaces, signed_in, messages, status).await,
                    Err(e) => status.set(e),
                }
            });
        }
    };

    let on_send = {
        let socket = socket;
        move |_: leptos::ev::MouseEvent| {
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
        }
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
                    <button on:click=on_login.clone()>"Sign in"</button>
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
                                                    <button on:click=move |_| channel.set(id.clone())>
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
                    </nav>
                    <section>
                        <ol class="messages">
                            {move || {
                                let current = channel.get();
                                messages
                                    .get()
                                    .into_iter()
                                    .filter(|m| m.channel == current)
                                    .map(|m| view! { <li><b>{m.from}</b>": "{m.body}</li> })
                                    .collect_view()
                            }}
                        </ol>
                        <input
                            type="text"
                            placeholder="message"
                            prop:value=move || draft.get()
                            on:input=move |ev| draft.set(event_target_value(&ev))
                        />
                        <button on:click=on_send.clone()>"Send"</button>
                    </section>
                </div>
            </Show>
        </main>
    }
}

fn main() {
    mount_to_body(App);
}
