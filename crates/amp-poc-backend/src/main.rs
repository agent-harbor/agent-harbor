//! Amp POC backend.
//!
//! A minimal, standalone server that speaks just enough of the amp
//! thread-actor protocol to drive a REAL amp-cli to its native
//! "Approval Required" surface with only the LLM mocked.
//!
//! See SPEC.md for the reconstructed wire protocol (captured first-hand from
//! the amp SEA binary JS).
//!
//! Env:
//!   AMP_POC_ADDR       bind addr (default 127.0.0.1:8790)
//!   AMP_POC_MARKER     path the mocked "shell" tool should touch on approval
//!   AMP_POC_FRAMELOG   optional file to append every WS frame (jsonl)

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use clap::Parser;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::Write as _;
use std::sync::Mutex;
use tokio::sync::mpsc;

mod bare_engine;
use bare_engine as bare;

#[derive(Parser, Debug, Clone)]
struct Args {
    #[arg(long, env = "AMP_POC_ADDR", default_value = "127.0.0.1:8790")]
    addr: String,
    /// Marker file the mock shell tool touches when approved.
    #[arg(long, env = "AMP_POC_MARKER")]
    marker: Option<PathBuf>,
    /// Append every wire frame here as jsonl.
    #[arg(long, env = "AMP_POC_FRAMELOG")]
    framelog: Option<PathBuf>,
}

#[derive(Clone)]
struct AppState {
    args: Arc<Args>,
    /// AMP_URL origin as amp sees it (scheme://host:port), for metadata clientEndpoint.
    self_origin: Arc<Mutex<Option<String>>>,
    framelog: Arc<Mutex<Option<std::fs::File>>>,
    /// Stable thread id shared across credentials + ws + getThread.
    thread_id: Arc<String>,
}

fn logframe(state: &AppState, dir: &str, kind: &str, v: &Value) {
    // Structured stderr line + optional jsonl.
    tracing::info!(target: "amp_poc", dir, kind, "%{}", v);
    eprintln!("FRAME {dir} {kind} {}", v);
    if let Ok(mut g) = state.framelog.lock() {
        if let Some(f) = g.as_mut() {
            let _ = writeln!(f, "{}", json!({"dir": dir, "kind": kind, "frame": v}));
            let _ = f.flush();
        }
    }
}

fn logtext(state: &AppState, dir: &str, kind: &str, s: &str) {
    tracing::info!(target: "amp_poc", dir, kind, text = %s, "text-frame");
    eprintln!("FRAME {dir} {kind} TEXT {s}");
    if let Ok(mut g) = state.framelog.lock() {
        if let Some(f) = g.as_mut() {
            let _ = writeln!(f, "{}", json!({"dir": dir, "kind": kind, "text": s}));
            let _ = f.flush();
        }
    }
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,amp_poc=debug".into()),
        )
        .with_writer(std::io::stderr)
        .init();

    let args = Args::parse();
    let addr: SocketAddr = args.addr.parse().expect("valid addr");

    let framelog = args.framelog.as_ref().map(|p| {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(p)
            .expect("open framelog")
    });

    let state = AppState {
        args: Arc::new(args.clone()),
        self_origin: Arc::new(Mutex::new(None)),
        framelog: Arc::new(Mutex::new(framelog)),
        thread_id: Arc::new(format!("T-{}", uuid::Uuid::new_v4())),
    };

    let app = Router::new()
        .route("/api/internal", post(api_internal))
        .route("/api/thread-actors", post(thread_actors))
        .route("/api/user-actor-credentials", post(user_actor_credentials))
        // RivetKit engine base at /actors
        .route("/actors/metadata", get(actors_metadata))
        .route("/actors/gateway/threadActor/websocket/", get(gateway_ws))
        // tolerate trailing-less path just in case
        .route("/actors/gateway/threadActor/websocket", get(gateway_ws))
        // userActor uses RivetKit engine .connect() (BARE-framed)
        .route("/actors/gateway/userActor/connect", get(user_connect_ws))
        .route("/actors/gateway/userActor/connect/", get(user_connect_ws))
        .fallback(fallback)
        .with_state(state);

    tracing::info!("amp-poc-backend listening on http://{addr}");
    eprintln!("amp-poc-backend listening on http://{addr}");
    let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
    axum::serve(listener, app).await.unwrap();
}

fn capture_origin(state: &AppState, headers: &HeaderMap) {
    let host = headers.get("host").and_then(|h| h.to_str().ok()).map(|s| s.to_string());
    if let Some(host) = host {
        let mut g = state.self_origin.lock().unwrap();
        if g.is_none() {
            *g = Some(format!("http://{host}"));
        }
    }
}

async fn fallback(method: axum::http::Method, uri: axum::http::Uri) -> impl IntoResponse {
    eprintln!("FALLBACK {method} {uri}");
    tracing::warn!(%method, %uri, "unhandled request");
    (axum::http::StatusCode::NOT_FOUND, "not found")
}

/// POST /api/internal?<method>
async fn api_internal(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    body: String,
) -> impl IntoResponse {
    capture_origin(&state, &headers);
    // The method is the (only) query key with an empty value, e.g. ?getUserInfo
    let method = q.keys().next().cloned().unwrap_or_else(|| "<none>".into());
    eprintln!("HTTP POST /api/internal?{method} body={body}");
    tracing::info!(%method, %body, "api_internal");

    let tid = state.thread_id.as_str();
    let result: Value = match method.as_str() {
        "getUserInfo" => json!({
            "email": "auth-bypass-user@example.com",
            // `features` MUST be an array of {name, enabled}; amp does
            // features?.some((f)=>f.name===X && f.enabled).
            "features": [],
            "team": null,
            "displayName": "Auth Bypass User",
            "handle": "auth-bypass-user"
        }),
        "loadPlugins" => json!([]),
        "notices" => json!([]),
        "getThread" => {
            // amp asks for thread state; report not-found so it creates fresh.
            return Json(json!({
                "ok": false,
                "result": null,
                "error": {"code": "thread-not-found", "message": "not found"}
            }));
        }
        _ => Value::Null,
    };
    let _ = tid;
    Json(json!({"ok": true, "result": result, "error": null}))
}

/// POST /api/thread-actors
async fn thread_actors(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: String,
) -> impl IntoResponse {
    capture_origin(&state, &headers);
    eprintln!("HTTP POST /api/thread-actors body={body}");
    tracing::info!(%body, "thread_actors create");
    let thread_id = state.thread_id.as_str().to_string();
    Json(json!({
        "threadId": thread_id,
        "wsToken": "poc-ws-token",
        "ownerUserId": "auth-bypass-user",
        "threadVersion": 1,
        "usesDtw": true,
        "usesThreadActors": true,
        "executorType": "local-client",
        "agentMode": "smart"
    }))
}

/// POST /api/user-actor-credentials
/// amp requires { userId, wsToken, poolName } in the response.
async fn user_actor_credentials(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: String,
) -> impl IntoResponse {
    capture_origin(&state, &headers);
    eprintln!("HTTP POST /api/user-actor-credentials body={body}");
    tracing::info!(%body, "user_actor_credentials");
    Json(json!({
        "userId": "auth-bypass-user",
        "wsToken": "poc-ws-token",
        "poolName": "default",
        "threadId": state.thread_id.as_str(),
        "threadVersion": 1
    }))
}

/// GET /actors/metadata?namespace=default
async fn actors_metadata(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> impl IntoResponse {
    capture_origin(&state, &headers);
    let origin = state
        .self_origin
        .lock()
        .unwrap()
        .clone()
        .unwrap_or_else(|| "http://127.0.0.1:8790".into());
    let client_endpoint = format!("{origin}/actors");
    eprintln!("HTTP GET /actors/metadata q={q:?} -> clientEndpoint={client_endpoint}");
    tracing::info!(?q, %client_endpoint, "actors_metadata");
    Json(json!({
        "clientEndpoint": client_endpoint,
        "clientNamespace": "default"
    }))
}

/// GET /actors/gateway/threadActor/websocket/  (RivetKit raw ws tunnel)
async fn gateway_ws(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    ws: WebSocketUpgrade,
) -> impl IntoResponse {
    let subproto = headers
        .get("sec-websocket-protocol")
        .and_then(|h| h.to_str().ok())
        .unwrap_or("")
        .to_string();
    eprintln!("WS UPGRADE gateway q={q:?} subprotocols=[{subproto}]");
    tracing::info!(?q, %subproto, "gateway_ws upgrade");

    // amp requests subprotocols: rivetkit, rivet_encoding.bare,
    // rivet_skip_ready_wait, rivet_conn_params.<...>. We must select one it
    // offered; echo the first ("rivetkit") back so the handshake completes.
    let selected = subproto
        .split(',')
        .map(|s| s.trim())
        .find(|s| *s == "rivet")
        .map(|s| s.to_string());

    let thread_id = q.get("rvt-key").cloned().unwrap_or_default();
    let st = state.clone();
    let mut resp = ws
        .on_upgrade(move |socket| handle_gateway_socket(st, socket, thread_id))
        .into_response();
    if let Some(sel) = selected {
        if let Ok(val) = axum::http::HeaderValue::from_str(&sel) {
            resp.headers_mut().insert("sec-websocket-protocol", val);
        }
    }
    resp
}

/// GET /actors/gateway/userActor/connect  (RivetKit engine .connect(), BARE-framed)
async fn user_connect_ws(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    ws: WebSocketUpgrade,
) -> impl IntoResponse {
    let subproto = headers
        .get("sec-websocket-protocol")
        .and_then(|h| h.to_str().ok())
        .unwrap_or("")
        .to_string();
    eprintln!("WS UPGRADE userActor/connect q={q:?} subprotocols=[{subproto}]");
    tracing::info!(?q, %subproto, "user_connect_ws upgrade");
    let selected = subproto
        .split(',')
        .map(|s| s.trim())
        .find(|s| *s == "rivet")
        .map(|s| s.to_string());
    let user_key = q.get("rvt-key").cloned().unwrap_or_default();
    let st = state.clone();
    let mut resp = ws
        .on_upgrade(move |socket| handle_user_connect_socket(st, socket, user_key))
        .into_response();
    if let Some(sel) = selected {
        if let Ok(val) = axum::http::HeaderValue::from_str(&sel) {
            resp.headers_mut().insert("sec-websocket-protocol", val);
        }
    }
    resp
}

async fn handle_user_connect_socket(state: AppState, socket: WebSocket, user_key: String) {
    use futures_util::sink::SinkExt;
    use futures_util::stream::StreamExt;
    eprintln!("WS OPEN userActor connect key={user_key}");
    tracing::info!(%user_key, "userActor engine connected");

    let (mut sink, mut stream) = socket.split();

    // Send the engine Init frame immediately (BARE, binary).
    let actor_id = format!("UA-{user_key}");
    let conn_id = format!("C-{}", uuid::Uuid::new_v4());
    let init = bare::encode_init(&actor_id, &conn_id, "poc-conn-token");
    eprintln!(
        "WS s2c userActor Init actorId={actor_id} connId={conn_id} ({} bytes)",
        init.len()
    );
    logframe(
        &state,
        "s2c",
        "engine-init",
        &json!({"actorId": actor_id, "connectionId": conn_id, "bytes": init.len()}),
    );
    if sink.send(Message::Binary(init.into())).await.is_err() {
        return;
    }

    while let Some(Ok(msg)) = stream.next().await {
        let bytes = match msg {
            Message::Binary(b) => b.to_vec(),
            Message::Text(t) => t.as_bytes().to_vec(),
            Message::Close(_) => break,
            Message::Ping(p) => {
                let _ = sink.send(Message::Pong(p)).await;
                continue;
            }
            _ => continue,
        };
        match bare::decode_to_server(&bytes) {
            Some(bare::ToServer::ActionRequest { id, name, .. }) => {
                eprintln!("WS c2s userActor ActionRequest id={id} name={name}");
                logframe(
                    &state,
                    "c2s",
                    "engine-action",
                    &json!({"id": id, "name": name}),
                );
                // Reply with an empty result so amp proceeds.
                let output = match name.as_str() {
                    // returns array of recent threads -> empty array
                    "getRecentThreads" => bare::cbor_empty_array(),
                    // registration/heartbeat -> null-ish; empty array is safe for iteration
                    _ => bare::cbor_null(),
                };
                let frame = bare::encode_action_response(id, &output);
                logframe(
                    &state,
                    "s2c",
                    "engine-action-response",
                    &json!({"id": id, "outputBytes": output.len()}),
                );
                if sink.send(Message::Binary(frame.into())).await.is_err() {
                    break;
                }
            }
            Some(bare::ToServer::SubscriptionRequest {
                event_name,
                subscribe,
            }) => {
                eprintln!(
                    "WS c2s userActor SubscriptionRequest event={event_name} subscribe={subscribe}"
                );
                logframe(
                    &state,
                    "c2s",
                    "engine-subscription",
                    &json!({"eventName": event_name, "subscribe": subscribe}),
                );
                // Subscriptions need no immediate reply.
            }
            Some(bare::ToServer::Unknown(tag)) => {
                eprintln!("WS c2s userActor UNKNOWN tag={tag} bytes={}", bytes.len());
                logframe(
                    &state,
                    "c2s",
                    "engine-unknown",
                    &json!({"tag": tag, "len": bytes.len()}),
                );
            }
            None => {
                eprintln!(
                    "WS c2s userActor UNDECODABLE {} bytes: {:02x?}",
                    bytes.len(),
                    &bytes[..bytes.len().min(32)]
                );
                logframe(
                    &state,
                    "c2s",
                    "engine-undecodable",
                    &json!({"len": bytes.len()}),
                );
            }
        }
    }
    eprintln!("WS CLOSED userActor key={user_key}");
}

async fn handle_gateway_socket(state: AppState, socket: WebSocket, thread_id: String) {
    eprintln!("WS OPEN thread={thread_id}");
    tracing::info!(%thread_id, "gateway ws connected");

    let (mut sink, mut stream) = {
        use futures_util::stream::StreamExt;
        socket.split()
    };

    // Channel so the driver logic can push frames to the client.
    let (tx, mut rx) = mpsc::unbounded_channel::<Message>();

    // Sender task.
    let send_task = tokio::spawn(async move {
        use futures_util::sink::SinkExt;
        while let Some(msg) = rx.recv().await {
            if sink.send(msg).await.is_err() {
                break;
            }
        }
    });

    let driver = Driver::new(state.clone(), tx.clone(), thread_id.clone());

    use futures_util::stream::StreamExt;
    while let Some(Ok(msg)) = stream.next().await {
        match msg {
            Message::Text(t) => {
                let t = t.to_string();
                // app-level keepalive
                if t == "ping" {
                    logtext(&state, "c2s", "ping", &t);
                    let _ = tx.send(Message::Text("pong".into()));
                    continue;
                }
                match serde_json::from_str::<Value>(&t) {
                    Ok(v) => {
                        logframe(&state, "c2s", "json", &v);
                        driver.on_client_message(&v);
                    }
                    Err(_) => logtext(&state, "c2s", "raw", &t),
                }
            }
            Message::Binary(b) => {
                let s = String::from_utf8_lossy(&b).to_string();
                match serde_json::from_str::<Value>(&s) {
                    Ok(v) => {
                        logframe(&state, "c2s", "json-bin", &v);
                        driver.on_client_message(&v);
                    }
                    Err(_) => logtext(&state, "c2s", "raw-bin", &s),
                }
            }
            Message::Close(c) => {
                eprintln!("WS CLOSE {c:?}");
                break;
            }
            Message::Ping(p) => {
                let _ = tx.send(Message::Pong(p));
            }
            _ => {}
        }
    }
    drop(tx);
    let _ = send_task.await;
    eprintln!("WS CLOSED thread={thread_id}");
}

/// Drives the amp thread-actor conversation state machine.
struct Driver {
    state: AppState,
    tx: mpsc::UnboundedSender<Message>,
    thread_id: String,
}

impl Driver {
    fn new(state: AppState, tx: mpsc::UnboundedSender<Message>, thread_id: String) -> Self {
        Self {
            state,
            tx,
            thread_id,
        }
    }

    /// Send a server→client EVENT as a JSON-RPC *notification*.
    ///
    /// amp's inbound parser (`onRawMessage`) routes frames three ways:
    ///   * `cc$`: no `method` field  -> treated as a JSON-RPC *response*
    ///     (`handleJSONRPCResponse` looks up `H.id`; a raw `{type}` event has
    ///     no id -> SILENTLY DROPPED).
    ///   * `Sc$`: `method` present && no `id` -> JSON-RPC *notification*;
    ///     validated as `Nl.safeParse({type: method, ...params})` and delivered
    ///     to `handleServerMessage` (this is the path we need).
    ///   * `BS$`: bare `{type}` arrays (fallback).
    /// A raw `{type:"tool_approval_queue",...}` object hits `cc$` first and is
    /// dropped, so events MUST be sent as notifications.
    fn send(&self, v: Value) {
        let notif = match &v {
            Value::Object(map) if map.contains_key("type") => {
                let mut params = map.clone();
                let ty = params.remove("type").unwrap();
                json!({
                    "jsonrpc": "2.0",
                    "method": ty,
                    "params": Value::Object(params),
                })
            }
            // already a JSON-RPC response (rpc_ok) or other -> passthrough.
            _ => v,
        };
        logframe(&self.state, "s2c", "json", &notif);
        let _ = self.tx.send(Message::Text(notif.to_string().into()));
    }

    fn on_client_message(&self, v: &Value) {
        let ty = v
            .get("type")
            .and_then(|t| t.as_str())
            .or_else(|| v.get("method").and_then(|m| m.as_str()))
            .unwrap_or("");
        // If it's a JSON-RPC request (has id + method), we may need to answer.
        let rpc_id = v.get("id").cloned();
        eprintln!("DRIVER c2s type={ty} id={rpc_id:?}");

        match ty {
            "executor_connect" => {
                // amp's executor clientId (echo it so identity.role becomes "executor")
                let client_id = v
                    .get("params")
                    .and_then(|p| p.get("clientId"))
                    .and_then(|s| s.as_str())
                    .unwrap_or("poc-exec")
                    .to_string();
                // The RESPONSE to executor_connect IS the executor_connected
                // payload — amp reads C.guidanceInventory / C.resumeBootstrap off
                // the RPC result and resolves identity.role from it. Sending it as
                // a separate event leaves role=null and the TUI stuck "Connecting".
                let connected = json!({
                    "type": "executor_connected",
                    "executorId": client_id,
                    "registeredToolCount": 0,
                    "guidanceInventory": [],
                    "resumeBootstrap": false,
                    "rejectedTools": []
                });
                if let Some(id) = &rpc_id {
                    self.rpc_ok(id, connected.clone());
                }
                // Also emit it as a broadcast event (observers rely on this).
                self.send(connected);
                // Minimal thread state so the TUI leaves "Connecting" and accepts input.
                self.send(json!({"type":"thread_settings","settings":{}}));
                self.send(json!({"type":"queued_messages","messages":[]}));
                self.send(json!({"type":"agent_state","state":"idle"}));
            }
            "client_tool_approval_response" | "executor_tool_approval_response" => {
                let accepted = v
                    .get("params")
                    .and_then(|p| p.get("accepted"))
                    .or_else(|| v.get("accepted"))
                    .and_then(|a| a.as_bool())
                    .unwrap_or(false);
                let tool_call_id = v
                    .get("params")
                    .and_then(|p| p.get("toolCallId"))
                    .or_else(|| v.get("toolCallId"))
                    .and_then(|s| s.as_str())
                    .unwrap_or("tc-1")
                    .to_string();
                eprintln!("DRIVER approval accepted={accepted} toolCallId={tool_call_id}");
                if let Some(id) = &rpc_id {
                    self.rpc_ok(id, json!({}));
                }
                if accepted {
                    self.run_tool_and_finish(&tool_call_id);
                } else {
                    self.send(json!({"type":"cancelled","reason":"rejected"}));
                }
            }
            "client_append_user_msg" => {
                if let Some(id) = &rpc_id {
                    self.rpc_ok(id, json!({}));
                }
                // Kick the mock LLM turn: emit a tool_use that needs approval.
                self.begin_turn();
            }
            _ => {
                // Generic ack for any request so amp doesn't stall.
                if let Some(id) = &rpc_id {
                    self.rpc_ok(id, json!({}));
                }
            }
        }
    }

    fn rpc_ok(&self, id: &Value, result: Value) {
        // amp validates responses against a JSON-RPC schema: the `jsonrpc:"2.0"`
        // field is REQUIRED, else the frame is dropped ("Failed to decode
        // received server message") and the executor bootstrap stalls.
        self.send(json!({"jsonrpc": "2.0", "id": id, "result": result}));
    }

    fn begin_turn(&self) {
        // Mock-LLM turn: drive amp's LOCAL executor to RUN a tool via a
        // `tool_lease` event. This is the real path to the native "Approval
        // Required" dialog:
        //   server `tool_lease` -> dispatchExecutorCallbacks -> handleToolLease
        //   -> invokeTool -> plugin `tool.call` hook (`B$L`) -> permission
        //   resolves to "ask" (default for shell) -> `ui.select({title:
        //   "Approval Required", options:["Allow Once", ...]})`.
        // On "Allow Once" AMP ITSELF executes the Bash command (the `touch`),
        // so the marker landing is proof amp ran the tool — not us.
        //
        // NOTE: the OLD approach (`tool_approval_queue` + YlH approval object)
        // targets the OBSERVER's read-only pending-approvals view, NOT the
        // native executor dialog; it never renders the modal.
        //
        // `tool_lease` schema (U1$): type, toolCallId(Ft="TU-"+22 alnum),
        // toolName(string), args(unknown), messageId(zD="M-"+22 alnum),
        // parentToolCallId?(Ft). Wrong shapes fail Zod -> frame silently dropped.
        let tool_call_id = "TU-pocMarker0000000000abc";
        let message_id = "M-pocMarker0000000000abc";
        let marker = self
            .state
            .args
            .marker
            .clone()
            .unwrap_or_else(|| PathBuf::from("/tmp/amp-poc-marker"));
        let cmd = format!("touch {}", marker.display());

        self.send(json!({
            "type": "tool_lease",
            "toolCallId": tool_call_id,
            "toolName": "Bash",
            "args": { "cmd": cmd },
            "messageId": message_id
        }));
    }

    fn run_tool_and_finish(&self, tool_call_id: &str) {
        // "Run" the tool: actually touch the marker so the effect is verifiable.
        if let Some(marker) = &self.state.args.marker {
            if let Ok(mut f) = std::fs::File::create(marker) {
                let _ = writeln!(f, "approved");
            }
            eprintln!("DRIVER touched marker {}", marker.display());
        }
        // Report result + a final assistant message so amp shows progress.
        self.send(json!({
            "type": "executor_tool_result",
            "toolCallId": tool_call_id,
            "run": {"status":"success","output":"ok"}
        }));
        self.send(json!({
            "type":"message_added",
            "seq": 2,
            "message": {
                "role":"assistant",
                "content":[{"type":"text","text":"Done. Marker created."}]
            }
        }));
    }
}
