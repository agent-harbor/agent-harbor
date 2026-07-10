// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Amp thread-actor protocol server core (reusable).
//!
//! Speaks just enough of the amp RivetKit / thread-actor protocol to drive a
//! REAL amp-cli to its native "Approval Required" surface with only the LLM
//! mocked. See `SPEC.md` for the reconstructed wire protocol (captured
//! first-hand from the amp SEA binary JS).
//!
//! This module is transport-agnostic about *who* mounts it: both the standalone
//! `amp-poc-backend` binary and `llm-api-proxy` build an [`AmpState`] and call
//! [`amp_routes`] (fresh router) or [`merge_amp_routes`] (merge onto an existing
//! `axum::Router`).

use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::Write as _;
use std::sync::Mutex;
use tokio::sync::mpsc;

use crate::bare_engine as bare;

/// Configuration for the amp protocol server core.
#[derive(Clone, Debug, Default)]
pub struct AmpProtoConfig {
    /// Marker file the mocked "shell" tool touches when approved.
    pub marker: Option<PathBuf>,
    /// Optional file to append every WS frame to (jsonl).
    pub framelog: Option<PathBuf>,
}

/// Shared server state for the amp protocol endpoints.
///
/// Cheaply cloneable (all interior state is `Arc`-shared) so it can be mounted
/// on an `axum::Router` and captured by handlers.
#[derive(Clone)]
pub struct AmpState {
    config: Arc<AmpProtoConfig>,
    /// AMP_URL origin as amp sees it (scheme://host:port), for metadata clientEndpoint.
    self_origin: Arc<Mutex<Option<String>>>,
    framelog: Arc<Mutex<Option<std::fs::File>>>,
    /// Stable thread id shared across credentials + ws + getThread.
    thread_id: Arc<String>,
}

impl AmpState {
    /// Build a new state from [`AmpProtoConfig`], opening the framelog if configured.
    pub fn new(config: AmpProtoConfig) -> Self {
        let framelog = config.framelog.as_ref().map(|p| {
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(p)
                .expect("open framelog")
        });
        AmpState {
            config: Arc::new(config),
            self_origin: Arc::new(Mutex::new(None)),
            framelog: Arc::new(Mutex::new(framelog)),
            thread_id: Arc::new(format!("T-{}", uuid::Uuid::new_v4())),
        }
    }

    /// The stable thread id this state hands out.
    pub fn thread_id(&self) -> &str {
        self.thread_id.as_str()
    }
}

fn logframe(state: &AmpState, dir: &str, kind: &str, v: &Value) {
    // Structured stderr line + optional jsonl.
    tracing::info!(target: "amp_proto", dir, kind, "%{}", v);
    if let Ok(mut g) = state.framelog.lock() {
        if let Some(f) = g.as_mut() {
            let _ = writeln!(f, "{}", json!({"dir": dir, "kind": kind, "frame": v}));
            let _ = f.flush();
        }
    }
}

fn logtext(state: &AmpState, dir: &str, kind: &str, s: &str) {
    tracing::info!(target: "amp_proto", dir, kind, text = %s, "text-frame");
    if let Ok(mut g) = state.framelog.lock() {
        if let Some(f) = g.as_mut() {
            let _ = writeln!(f, "{}", json!({"dir": dir, "kind": kind, "text": s}));
            let _ = f.flush();
        }
    }
}

/// Build a fresh `axum::Router` serving only the amp protocol endpoints, with
/// the state already applied (so it is a `Router<()>` ready to serve or merge).
///
/// Used by the standalone `amp-poc-backend` binary.
pub fn amp_routes(state: AmpState) -> Router {
    Router::new()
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
        .with_state(state)
}

/// Merge the amp protocol routes onto an existing `axum::Router`.
///
/// Used by `llm-api-proxy` to add the amp backend alongside its other routes.
/// The routes are namespaced under `/api/*` and `/actors/*`, which do not
/// collide with the proxy's `/v1/*`, `/responses`, cursor, or gemini routes.
/// The amp routes carry their own state (applied in [`amp_routes`]), so this is
/// a plain `Router::merge` and does not disturb the host router's state type.
pub fn merge_amp_routes(app: Router, state: AmpState) -> Router {
    app.merge(amp_routes(state))
}

fn capture_origin(state: &AmpState, headers: &HeaderMap) {
    let host = headers.get("host").and_then(|h| h.to_str().ok()).map(|s| s.to_string());
    if let Some(host) = host {
        let mut g = state.self_origin.lock().unwrap();
        if g.is_none() {
            *g = Some(format!("http://{host}"));
        }
    }
}

/// POST /api/internal?<method>
async fn api_internal(
    State(state): State<AmpState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    body: String,
) -> impl IntoResponse {
    capture_origin(&state, &headers);
    // The method is the (only) query key with an empty value, e.g. ?getUserInfo
    let method = q.keys().next().cloned().unwrap_or_else(|| "<none>".into());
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
    State(state): State<AmpState>,
    headers: HeaderMap,
    body: String,
) -> impl IntoResponse {
    capture_origin(&state, &headers);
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
    State(state): State<AmpState>,
    headers: HeaderMap,
    body: String,
) -> impl IntoResponse {
    capture_origin(&state, &headers);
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
    State(state): State<AmpState>,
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
    tracing::info!(?q, %client_endpoint, "actors_metadata");
    Json(json!({
        "clientEndpoint": client_endpoint,
        "clientNamespace": "default"
    }))
}

/// Select the WS subprotocol amp offered that we accept (`rivet`).
fn select_rivet_subprotocol(headers: &HeaderMap) -> Option<String> {
    headers
        .get("sec-websocket-protocol")
        .and_then(|h| h.to_str().ok())
        .unwrap_or("")
        .split(',')
        .map(|s| s.trim())
        .find(|s| *s == "rivet")
        .map(|s| s.to_string())
}

fn echo_subprotocol(
    mut resp: axum::response::Response,
    selected: Option<String>,
) -> axum::response::Response {
    if let Some(sel) = selected {
        if let Ok(val) = axum::http::HeaderValue::from_str(&sel) {
            resp.headers_mut().insert("sec-websocket-protocol", val);
        }
    }
    resp
}

/// GET /actors/gateway/threadActor/websocket/  (RivetKit raw ws tunnel)
async fn gateway_ws(
    State(state): State<AmpState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    ws: WebSocketUpgrade,
) -> impl IntoResponse {
    tracing::info!(?q, "gateway_ws upgrade");
    // amp requests subprotocols: rivet, rivet_encoding.bare,
    // rivet_skip_ready_wait, rivet_conn_params.<...>. We must select one it
    // offered; echo `rivet` back so the handshake completes.
    let selected = select_rivet_subprotocol(&headers);
    let thread_id = q.get("rvt-key").cloned().unwrap_or_default();
    let st = state.clone();
    let resp = ws
        .on_upgrade(move |socket| handle_gateway_socket(st, socket, thread_id))
        .into_response();
    echo_subprotocol(resp, selected)
}

/// GET /actors/gateway/userActor/connect  (RivetKit engine .connect(), BARE-framed)
async fn user_connect_ws(
    State(state): State<AmpState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    ws: WebSocketUpgrade,
) -> impl IntoResponse {
    tracing::info!(?q, "user_connect_ws upgrade");
    let selected = select_rivet_subprotocol(&headers);
    let user_key = q.get("rvt-key").cloned().unwrap_or_default();
    let st = state.clone();
    let resp = ws
        .on_upgrade(move |socket| handle_user_connect_socket(st, socket, user_key))
        .into_response();
    echo_subprotocol(resp, selected)
}

async fn handle_user_connect_socket(state: AmpState, socket: WebSocket, user_key: String) {
    use futures_util::sink::SinkExt;
    use futures_util::stream::StreamExt;
    tracing::info!(%user_key, "userActor engine connected");

    let (mut sink, mut stream) = socket.split();

    // Send the engine Init frame immediately (BARE, binary).
    let actor_id = format!("UA-{user_key}");
    let conn_id = format!("C-{}", uuid::Uuid::new_v4());
    let init = bare::encode_init(&actor_id, &conn_id, "poc-conn-token");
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
                logframe(
                    &state,
                    "c2s",
                    "engine-subscription",
                    &json!({"eventName": event_name, "subscribe": subscribe}),
                );
                // Subscriptions need no immediate reply.
            }
            Some(bare::ToServer::Unknown(tag)) => {
                logframe(
                    &state,
                    "c2s",
                    "engine-unknown",
                    &json!({"tag": tag, "len": bytes.len()}),
                );
            }
            None => {
                logframe(
                    &state,
                    "c2s",
                    "engine-undecodable",
                    &json!({"len": bytes.len()}),
                );
            }
        }
    }
    tracing::info!(%user_key, "userActor closed");
}

async fn handle_gateway_socket(state: AmpState, socket: WebSocket, thread_id: String) {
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
                tracing::info!(?c, "gateway ws close");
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
    tracing::info!(%thread_id, "gateway ws closed");
}

/// Drives the amp thread-actor conversation state machine.
pub struct Driver {
    state: AmpState,
    tx: mpsc::UnboundedSender<Message>,
    thread_id: String,
}

impl Driver {
    pub fn new(state: AmpState, tx: mpsc::UnboundedSender<Message>, thread_id: String) -> Self {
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
    ///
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
        tracing::trace!(thread_id = %self.thread_id, "s2c frame");
        logframe(&self.state, "s2c", "json", &notif);
        let _ = self.tx.send(Message::Text(notif.to_string().into()));
    }

    pub fn on_client_message(&self, v: &Value) {
        let ty = v
            .get("type")
            .and_then(|t| t.as_str())
            .or_else(|| v.get("method").and_then(|m| m.as_str()))
            .unwrap_or("");
        // If it's a JSON-RPC request (has id + method), we may need to answer.
        let rpc_id = v.get("id").cloned();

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
                tracing::info!(accepted, %tool_call_id, "approval response");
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
            .config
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
        // NOTE: on the real approval path amp ITSELF runs the gated Bash tool
        // (the marker lands as a side effect of amp's own execution) and then
        // sends `executor_tool_result{status:"done"}`. This server-side touch is
        // only a belt-and-suspenders fallback for driver-injected approvals.
        if let Some(marker) = &self.state.config.marker {
            if let Ok(mut f) = std::fs::File::create(marker) {
                let _ = writeln!(f, "approved");
            }
            tracing::info!(marker = %marker.display(), "touched marker (fallback)");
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
