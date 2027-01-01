// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Transport layer for ACP (SDK-backed).
//!
//! WebSocket transport authenticates using the REST auth config (API key or JWT)
//! passed via `Authorization` header, applies a
//! connection-limit guard/idle timeout, and delegates JSON-RPC handling to the
//! ACP runtime via the vendored SDK dispatcher. UDS and stdio transports reuse
//! the same dispatcher with line-delimited JSON framing.

use crate::{
    acp::{
        notify::Notifier,
        translator::{InitializeLite, JsonRpcTranslator},
    },
    auth::{AuthConfig, Claims},
    config::{AcpAuthPolicy, AcpConfig},
    error::{ServerError, ServerResult},
    services::SessionService,
    state::AppState,
};
use agent_client_protocol::{
    AgentCapabilities, AgentNotification, AuthMethodId, AuthenticateRequest, ClientNotification,
    ClientRequest, ContentBlock, Error, ExtRequest, IncomingMessage, OutgoingMessage,
    ResponseResult, SessionId, SessionNotification, SessionUpdate, Side, TextContent,
    ValueDispatcher, WrappedRequest,
};
use ah_acp_bridge::ensure_uds_parent;
use ah_acp_bridge::{
    notification_envelope, session_event_to_notification, value_to_session_notification,
};
use axum::{
    Json, Router,
    extract::{
        Query, State,
        ws::{Message as WsMessage, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::get,
};
use futures::stream::SplitSink;
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use tokio::io::{self, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::broadcast::Receiver;
use tokio::{
    sync::{Mutex, Semaphore},
    time::{Instant, interval, sleep},
};
use tokio_tungstenite;
use tokio_tungstenite::tungstenite::Message as ClientMessage;
use tracing::warn;
use url::Url;

type AnyWriter = Arc<Mutex<Box<dyn AsyncWrite + Send + Unpin>>>;

static STDIO_BOUND: AtomicBool = AtomicBool::new(false);

#[derive(Debug)]
struct StdioGuard;

impl Drop for StdioGuard {
    fn drop(&mut self) {
        STDIO_BOUND.store(false, Ordering::SeqCst);
    }
}

fn assert_stdio_guard() -> StdioGuard {
    let already = STDIO_BOUND.swap(true, Ordering::SeqCst);
    assert!(
        !already,
        "ACP stdio transport bound twice in the same process; this is a bug"
    );
    StdioGuard
}

use crate::acp::recorder::follower_command;
use ah_core::task_manager_wire::TaskManagerMessage;
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    CreateTaskRequest, FilterQuery, RepoConfig, RepoMode, RuntimeConfig, RuntimeType, Session,
    SessionEvent, SessionStatus, SessionToolStatus,
};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use serde::Deserialize;

/// Conservative context window guardrail for inbound ACP prompts.
/// Matches the per-message cap to keep total user-provided text bounded
/// until the recorder/LLM bridge is wired (Milestone 4 follow-up).
const MAX_CONTEXT_CHARS: usize = 16_000;

#[derive(Default, Clone, Debug, Deserialize)]
struct AuthenticateLite {
    #[serde(rename = "methodId")]
    _method_id: Option<String>,
    #[serde(rename = "_meta", default)]
    meta: Option<Value>,
}

#[derive(Clone)]
struct OutgoingSide;

impl Side for OutgoingSide {
    type InRequest = Value;
    type OutResponse = Value;
    type InNotification = Value;

    fn decode_request(
        _method: &str,
        _params: Option<&serde_json::value::RawValue>,
    ) -> Result<Self::InRequest, Error> {
        Err(Error::method_not_found())
    }

    fn decode_notification(
        _method: &str,
        _params: Option<&serde_json::value::RawValue>,
    ) -> Result<Self::InNotification, Error> {
        Err(Error::method_not_found())
    }
}

#[derive(Clone)]
pub struct AcpTransportState {
    pub auth: AuthConfig,
    pub permits: Arc<Semaphore>,
    pub idle_timeout: Duration,
    pub config: AcpConfig,
    pub app_state: AppState,
    /// The hosted request pool, in a real-hosted deployment: the authority
    /// for live organization membership ([`authenticated_acp_org`]).
    pub hosted_request_pool: Option<sqlx::AnyPool>,
}

/// SDK side that keeps both typed and raw params to avoid losing Harbor-specific fields.
#[derive(Clone)]
struct HarborAgentSide;

impl Side for HarborAgentSide {
    type InRequest = WrappedRequest<agent_client_protocol::ClientRequest>;
    type OutResponse = Value;
    type InNotification = WrappedRequest<agent_client_protocol::ClientNotification>;

    fn decode_request(
        method: &str,
        params: Option<&serde_json::value::RawValue>,
    ) -> Result<Self::InRequest, Error> {
        let mut params_raw = params
            .and_then(|p| serde_json::from_str::<Value>(p.get()).ok())
            .unwrap_or(Value::Null);

        // Backwards compatibility: schema requires fields we historically omitted.
        if method == "initialize" {
            if let Value::Object(obj) = &mut params_raw {
                obj.entry("protocolVersion").or_insert_with(|| Value::String("1.0".to_string()));
            }
        }
        if method == "session/new" {
            if let Value::Object(obj) = &mut params_raw {
                obj.entry("cwd").or_insert_with(|| Value::String("/workspace".to_string()));
                obj.entry("mcpServers").or_insert_with(|| Value::Array(vec![]));
            }
        }
        if method == "session/load" {
            if let Value::Object(obj) = &mut params_raw {
                obj.entry("cwd").or_insert_with(|| Value::String("/workspace".to_string()));
                obj.entry("mcpServers").or_insert_with(|| Value::Array(vec![]));
            }
        }

        let raw_clone = params_raw.clone();

        // For prompt, synthesize the typed schema fields (`prompt` blocks) when only a
        // string message is supplied, keeping `raw` intact for Harbor handlers.
        let mut decode_value = params_raw.clone();
        if method == "session/prompt" {
            if let Some(message) = decode_value
                .get("message")
                .or_else(|| decode_value.get("prompt"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
            {
                let prompt_block = json!([{
                    "type": "text",
                    "text": message
                }]);
                if let Some(obj) = decode_value.as_object_mut() {
                    obj.entry("prompt").or_insert(prompt_block);
                }
            }
        }

        let raw_value =
            serde_json::to_string(&decode_value).map_err(|_| Error::invalid_params())?;
        let raw_val = serde_json::value::RawValue::from_string(raw_value)
            .map_err(|_| Error::invalid_params())?;

        // Extension methods that the SDK schema doesn't currently model (plus
        // legacy request forms such as session/cancel).
        let is_ext = matches!(
            method,
            "session/list"
                | "session/pause"
                | "session/resume"
                | "session/cancel"
                | "ping"
                | "_ah/terminal/follow"
                | "_ah/terminal/write"
                | "_ah/terminal/detach"
        );
        if is_ext {
            return Ok(WrappedRequest {
                typed: ClientRequest::ExtMethodRequest(ExtRequest {
                    method: method.trim_start_matches('_').into(),
                    params: raw_val.into(),
                }),
                raw: raw_clone,
            });
        }

        // Authenticate payloads coming from legacy clients may omit methodId/_meta;
        // fall back to a synthesized request so we can still route while preserving
        // the original params in `raw`.
        let req = if method == "authenticate" {
            match agent_client_protocol::AgentSide::decode_request(method, Some(&raw_val)) {
                Ok(r) => r,
                Err(_) => ClientRequest::AuthenticateRequest(AuthenticateRequest {
                    method_id: AuthMethodId("harbor-api-key".into()),
                    meta: params_raw.get("_meta").cloned(),
                }),
            }
        } else {
            agent_client_protocol::AgentSide::decode_request(method, Some(&raw_val))?
        };
        Ok(WrappedRequest {
            typed: req,
            raw: raw_clone,
        })
    }

    fn decode_notification(
        method: &str,
        params: Option<&serde_json::value::RawValue>,
    ) -> Result<Self::InNotification, Error> {
        let params_raw = params
            .and_then(|p| serde_json::from_str::<Value>(p.get()).ok())
            .unwrap_or(Value::Null);
        let notif = agent_client_protocol::AgentSide::decode_notification(method, params)?;
        Ok(WrappedRequest {
            typed: notif,
            raw: params_raw,
        })
    }
}

/// Query params accepted by the WebSocket endpoint.
///
/// Credentials are intentionally not accepted here. Capability-bearing values
/// in URLs are routinely captured by proxies, logs, browser history, and
/// referrer headers; ACP handshakes must authenticate with headers instead.
#[derive(Debug, Deserialize)]
pub struct AcpQuery {}

#[derive(Debug, Default)]
struct AcpCredentials {
    api_key: Option<String>,
    bearer_token: Option<String>,
}

pub fn router(state: AcpTransportState) -> Router {
    Router::new()
        .route("/acp/v1/connect", get(acp_connect))
        .with_state(Arc::new(state))
}

/// Run ACP over stdio using the same dispatcher that powers WebSocket/UDS.
/// Intended for inline launches (e.g. `ah acp --daemonize=never`).
pub async fn run_stdio(state: AcpTransportState) -> crate::acp::AcpResult<()> {
    let _guard = assert_stdio_guard();

    let reader = BufReader::new(io::stdin());
    let mut lines = reader.lines();
    let writer: AnyWriter = Arc::new(Mutex::new(Box::new(io::stdout())));

    let notifier = Notifier::new_threaded();

    let context = Arc::new(Mutex::new(AcpSessionContext {
        auth_claims: None,
        authenticated: false,
        notifier: notifier.clone(),
        ..Default::default()
    }));
    let (dispatcher, _streams) = ValueDispatcher::<HarborAgentSide, OutgoingSide>::new();
    let driver = Arc::new(Mutex::new(dispatcher));
    let mut incoming_rx = driver.lock().await.take_incoming().fuse();

    if let Some(mut rx) = notifier.subscribe() {
        let writer_clone = writer.clone();
        tokio::spawn(async move {
            while let Ok(payload) = rx.recv().await {
                if send_json_lines(&writer_clone, payload).await.is_err() {
                    break;
                }
            }
        });
    }

    let mut tick = interval(Duration::from_millis(100));
    let idle_timeout = state.idle_timeout;
    let idle_timer = sleep(idle_timeout);
    tokio::pin!(idle_timer);

    loop {
        tokio::select! {
            _ = &mut idle_timer => {
                break;
            }
            _ = tick.tick() => {
                let mut ctx = context.lock().await;
                let notifier = ctx.notifier.clone();
                reverify_subscriptions(&state, &mut ctx).await;
                let flushed_events =
                    flush_session_events_stdio(&mut ctx, &notifier, &state.app_state).await;
                let flushed_pty = flush_pty_events_stdio(&mut ctx, &notifier).await;
                if flushed_events || flushed_pty {
                    idle_timer.as_mut().reset(Instant::now() + idle_timeout);
                }
            }
            maybe_incoming = incoming_rx.next() => {
                if let Some(message) = maybe_incoming {
                    match message {
                        IncomingMessage::Request { id, request } => {
                            let result = route_request_stdio(&state, &context, &driver, &writer, request, &HeaderMap::new()).await;
                            let outgoing = OutgoingMessage::Response {
                                id,
                                result: ResponseResult::from(result),
                            };
                            if send_outgoing_lines(&driver, &writer, &outgoing).await.is_err() {
                                break;
                            }
                            idle_timer.as_mut().reset(Instant::now() + idle_timeout);
                        }
                        IncomingMessage::Notification { notification } => {
                            let _ = route_notification_stdio(&state, &context, &driver, &writer, notification, &HeaderMap::new()).await;
                            idle_timer.as_mut().reset(Instant::now() + idle_timeout);
                        }
                    }
                } else {
                    break;
                }
            }
            maybe_line = lines.next_line() => {
                match maybe_line {
                    Ok(Some(text)) => {
                        match serde_json::from_str::<Value>(&text) {
                            Ok(value) => {
                                let immediate = {
                                    let mut guard = driver.lock().await;
                                    guard.handle_json(value).await
                                };
                                if let Some(payload) = immediate {
                                    if send_json_lines(&writer, payload).await.is_err() {
                                        break;
                                    }
                                }
                                idle_timer.as_mut().reset(Instant::now() + idle_timeout);
                            }
                            Err(_) => {
                                let _ = send_json_lines(&writer, json_error(Value::Null, -32700, "invalid_json")).await;
                            }
                        }
                    }
                    Ok(None) => break, // EOF
                    Err(_) => break,
                }
            }
        }
    }

    Ok(())
}

/// Run ACP over a local IPC socket (Unix domain socket or Windows named pipe)
/// using the same line-based framing as stdio. This allows local clients (and
/// ssh port-forwards) to reuse the ACP gateway without HTTP upgrade when the
/// access point runs as a daemon.
pub async fn run_uds(
    state: AcpTransportState,
    path: std::path::PathBuf,
) -> crate::acp::AcpResult<()> {
    ensure_uds_parent(&path).map_err(|e| crate::acp::errors::AcpError::Internal(e.to_string()))?;
    // Remove stale socket file (no-op on Windows named pipes)
    let _ = std::fs::remove_file(&path);

    // Only this user may connect, from the moment the socket is at `path`.
    let mut listener = ah_ipc::IpcListener::bind_owner_only(&path)?;
    let _cleanup = SocketCleanup(path.clone());
    let shared_state = Arc::new(state);

    loop {
        let stream = listener.accept().await?;
        let state_clone = shared_state.clone();
        tokio::spawn(async move {
            if let Err(err) = handle_uds_stream(stream, state_clone).await {
                tracing::debug!(?err, "UDS ACP connection terminated");
            }
        });
    }
}

/// Removes the socket file when the listener task exits so repeated invocations
/// do not fail on stale paths. On Windows named pipes this is a no-op (no file
/// to remove), and `let _ =` already ignores errors.
struct SocketCleanup(std::path::PathBuf);

impl Drop for SocketCleanup {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

async fn handle_uds_stream(
    stream: ah_ipc::BoxedIpcStream,
    state: Arc<AcpTransportState>,
) -> crate::acp::AcpResult<()> {
    let (reader_half, writer_half) = tokio::io::split(stream);
    let reader = BufReader::new(reader_half);
    let mut lines = reader.lines();
    let writer: AnyWriter = Arc::new(Mutex::new(Box::new(writer_half)));

    let notifier = Notifier::new_threaded();
    let context = Arc::new(Mutex::new(AcpSessionContext {
        auth_claims: None,
        authenticated: false,
        notifier: notifier.clone(),
        ..Default::default()
    }));
    let (dispatcher, _streams) = ValueDispatcher::<HarborAgentSide, OutgoingSide>::new();
    let driver = Arc::new(Mutex::new(dispatcher));
    let mut incoming_rx = driver.lock().await.take_incoming().fuse();

    if let Some(mut rx) = notifier.subscribe() {
        let writer_clone = writer.clone();
        tokio::spawn(async move {
            while let Ok(payload) = rx.recv().await {
                if send_json_lines(&writer_clone, payload).await.is_err() {
                    break;
                }
            }
        });
    }

    let mut tick = interval(Duration::from_millis(100));
    let idle_timeout = state.idle_timeout;
    let idle_timer = sleep(idle_timeout);
    tokio::pin!(idle_timer);

    loop {
        tokio::select! {
            _ = &mut idle_timer => break,
            _ = tick.tick() => {
                let mut ctx = context.lock().await;
                let notifier = ctx.notifier.clone();
                reverify_subscriptions(&state, &mut ctx).await;
                let flushed_events =
                    flush_session_events_stdio(&mut ctx, &notifier, &state.app_state).await;
                let flushed_pty = flush_pty_events_stdio(&mut ctx, &notifier).await;
                if flushed_events || flushed_pty {
                    idle_timer.as_mut().reset(Instant::now() + idle_timeout);
                }
            }
            maybe_incoming = incoming_rx.next() => {
                if let Some(message) = maybe_incoming {
                    match message {
                        IncomingMessage::Request { id, request } => {
                            let result = route_request_stdio(state.as_ref(), &context, &driver, &writer, request, &HeaderMap::new()).await;
                            let outgoing = OutgoingMessage::Response { id, result: ResponseResult::from(result) };
                            if send_outgoing_lines(&driver, &writer, &outgoing).await.is_err() {
                                break;
                            }
                            idle_timer.as_mut().reset(Instant::now() + idle_timeout);
                        }
                        IncomingMessage::Notification { notification } => {
                            let _ = route_notification_stdio(state.as_ref(), &context, &driver, &writer, notification, &HeaderMap::new()).await;
                            idle_timer.as_mut().reset(Instant::now() + idle_timeout);
                        }
                    }
                } else {
                    break;
                }
            }
            maybe_line = lines.next_line() => {
                match maybe_line {
                    Ok(Some(text)) => {
                        match serde_json::from_str::<Value>(&text) {
                            Ok(value) => {
                                let immediate = {
                                    let mut guard = driver.lock().await;
                                    guard.handle_json(value).await
                                };
                                if let Some(payload) = immediate {
                                    if send_json_lines(&writer, payload).await.is_err() {
                                        break;
                                    }
                                }
                                idle_timer.as_mut().reset(Instant::now() + idle_timeout);
                            }
                            Err(_) => {
                                let _ = send_json_lines(&writer, json_error(Value::Null, -32700, "invalid_json")).await;
                            }
                        }
                    }
                    Ok(None) | Err(_) => break,
                }
            }
        }
    }

    Ok(())
}

async fn acp_connect(
    State(state): State<Arc<AcpTransportState>>,
    Query(_query): Query<AcpQuery>,
    ws: WebSocketUpgrade,
    upgrade_activity: Option<axum::Extension<crate::request_activity::UpgradeActivity>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    // Connection limit
    let permit = match state.permits.clone().try_acquire_owned() {
        Ok(p) => p,
        Err(_) => {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                Json(crate::error::ServerError::RateLimited.to_problem()),
            )
                .into_response();
        }
    };

    // Authenticate
    let claims = match authenticate(
        &state.auth,
        state.config.auth_policy,
        &AcpCredentials::default(),
        &headers,
    ) {
        Ok(claims) => claims,
        Err(err) => {
            drop(permit);
            let status = StatusCode::UNAUTHORIZED;
            return (status, Json(err.to_problem())).into_response();
        }
    };

    // A role that only reads opens no WebSocket. A caller whose role
    // does not resolve here is answered by each method, which resolves it again.
    if let Some(claims) = claims.as_ref() {
        if state.app_state.config.deployment_mode == crate::config::DeploymentMode::MultiTenant {
            if let Ok((_, principal)) = resolve_acp_member(&state, claims).await {
                if let Err(refused) = refuse_read_only_role(claims, &principal) {
                    drop(permit);
                    return refused.into_response();
                }
            }
        }
    }

    let header_clone = headers.clone();
    // The upgraded connection is activity of the daemon hosting this server
    // for as long as it is open (`crate::request_activity`).
    let held = crate::request_activity::hold_upgraded(upgrade_activity);
    ws.on_upgrade(move |socket| async move {
        let _held = held;
        handle_socket(socket, state, permit, claims, header_clone).await
    })
}

/// A Bearer token the gateway accepts: one that validates and carries no
/// Manager claim. A Manager acts through the REST API, which checks its
/// credential (the route allowlist, the mandate for what it acts on:
/// `specs/Manager-Agent.md`, the Manager token's allowlist); the gateway
/// applies none of that, so it serves no Manager credential.
fn gateway_jwt(auth: &AuthConfig, token: &str) -> Result<Claims, ServerError> {
    let claims = auth.validate_key_bound_jwt(token)?;
    if claims.manager_session.is_some() {
        return Err(ServerError::Auth(
            "a Manager credential is not served on the ACP gateway; a Manager acts through the \
             REST API"
                .to_string(),
        ));
    }
    Ok(claims.claims)
}

fn authenticate(
    auth: &AuthConfig,
    policy: AcpAuthPolicy,
    credentials: &AcpCredentials,
    headers: &HeaderMap,
) -> Result<Option<Claims>, ServerError> {
    if matches!(policy, AcpAuthPolicy::Anonymous) {
        return Ok(None);
    }

    // Prefer Authorization header
    if let Some(value) = headers.get(axum::http::header::AUTHORIZATION) {
        if let Ok(v) = value.to_str() {
            if v.starts_with("ApiKey ") {
                return match crate::auth::scheme_credential(v, "ApiKey") {
                    Some(key) => auth.validate_api_key(key).map(|_| None),
                    None => Err(ServerError::Auth("Invalid API key".to_string())),
                };
            }
            if crate::auth::is_bearer_scheme(v) {
                return match crate::auth::bearer_token(v) {
                    Some(token) => gateway_jwt(auth, token).map(Some),
                    None => Err(ServerError::Auth("Invalid bearer token".to_string())),
                };
            }
        }
    }

    if let Some(token) = &credentials.bearer_token {
        return gateway_jwt(auth, token).map(Some);
    }

    if let Some(key) = &credentials.api_key {
        return auth.validate_api_key(key).map(|_| None);
    }

    if auth.requires_auth() {
        Err(ServerError::Auth(
            "Missing or invalid authorization header".to_string(),
        ))
    } else {
        Ok(None)
    }
}

async fn handle_socket(
    socket: WebSocket,
    state: Arc<AcpTransportState>,
    _permit: tokio::sync::OwnedSemaphorePermit,
    claims: Option<Claims>,
    headers: HeaderMap,
) {
    let (sender, mut receiver) = socket.split();
    let sender = Arc::new(Mutex::new(sender));
    let notifier = Notifier::new_threaded();
    let context = Arc::new(Mutex::new(AcpSessionContext {
        auth_claims: claims,
        authenticated: true,
        notifier: notifier.clone(),
        ..Default::default()
    }));
    let (dispatcher, _streams) = ValueDispatcher::<HarborAgentSide, OutgoingSide>::new();
    let driver = Arc::new(Mutex::new(dispatcher));
    let mut incoming_rx = driver.lock().await.take_incoming().fuse();

    // Forward SDK-produced notifications to the WebSocket transport.
    if let Some(mut rx) = notifier.subscribe() {
        let sender_clone = sender.clone();
        tokio::spawn(async move {
            while let Ok(payload) = rx.recv().await {
                if send_json(&sender_clone, payload).await.is_err() {
                    break;
                }
            }
        });
    }

    let idle_timer = sleep(state.idle_timeout);
    tokio::pin!(idle_timer);
    let mut tick = interval(Duration::from_millis(100));

    loop {
        tokio::select! {
                _ = &mut idle_timer => {
                    break;
                }
                _ = tick.tick() => {
                let mut ctx_guard = context.lock().await;
                    let notifier = ctx_guard.notifier.clone();
                    reverify_subscriptions(&state, &mut ctx_guard).await;
                    let flushed_events =
                        flush_session_events(&mut ctx_guard, &notifier, &state.app_state).await;
                    let flushed_pty =
                        flush_pty_events(&mut ctx_guard, &notifier).await;
            drop(ctx_guard);
            if flushed_events || flushed_pty {
                idle_timer.as_mut().reset(Instant::now() + state.idle_timeout);
            }
        }
                maybe_incoming = incoming_rx.next() => {
                    if let Some(message) = maybe_incoming {
                        match message {
                            IncomingMessage::Request { id, request } => {
                                let result = route_wrapped_request(&state, &context, &sender, &driver, request, &headers).await;
                                let outgoing = OutgoingMessage::Response {
                                    id,
                                    result: ResponseResult::from(result),
                                };
                                if send_outgoing(&driver, &sender, &outgoing).await.is_err() {
                                    break;
                                }
                                idle_timer.as_mut().reset(Instant::now() + state.idle_timeout);
                            }
                            IncomingMessage::Notification { notification } => {
                                let _ = route_notification(&state, &context, &sender, &driver, notification, &headers).await;
                                idle_timer.as_mut().reset(Instant::now() + state.idle_timeout);
                            }
                        }
                    } else {
                        break;
                    }
                }
                maybe_msg = receiver.next() => {
                    match maybe_msg {
                        Some(Ok(msg)) => {
                            match msg {
                                WsMessage::Text(text) => {
                                    match serde_json::from_str::<Value>(&text) {
                                        Ok(value) => {
                                            let immediate = {
                                                let mut guard = driver.lock().await;
                                                guard.handle_json(value).await
                                            };
                                            if let Some(payload) = immediate {
                                                if send_json(&sender, payload).await.is_err() {
                                                    break;
                                                }
                                            }
                                            idle_timer.as_mut().reset(Instant::now() + state.idle_timeout);
                                        }
                                        Err(_) => {
                                            let _ = send_json(&sender, json_error(Value::Null, -32700, "invalid_json")).await;
                                        }
                                    }
                                }
                                WsMessage::Binary(bin) => {
                                    let mut guard = sender.lock().await;
                                    if guard.send(WsMessage::Binary(bin)).await.is_err() {
                                        break;
                                    }
                                }
                                WsMessage::Close(_) => break,
                                _ => {}
                            }
                        }
                        Some(Err(_)) | None => break,
                    }
                }
            }
    }
}

async fn route_wrapped_request(
    state: &AcpTransportState,
    ctx: &Arc<Mutex<AcpSessionContext>>,
    sender: &Arc<Mutex<SplitSink<WebSocket, WsMessage>>>,
    driver: &Arc<Mutex<ValueDispatcher<HarborAgentSide, OutgoingSide>>>,
    request: WrappedRequest<agent_client_protocol::ClientRequest>,
    headers: &HeaderMap,
) -> Result<Value, Error> {
    let mut guard = ctx.lock().await;
    #[allow(unreachable_patterns)]
    match request.typed {
        ClientRequest::InitializeRequest(_) => {
            let caps = JsonRpcTranslator::negotiate_caps(&state.config);
            guard.negotiated_caps = Some(caps.clone());
            drop(guard);
            let req: InitializeLite =
                serde_json::from_value(request.raw.clone()).unwrap_or_default();
            Ok(JsonRpcTranslator::initialize_response_typed(&caps, &req))
        }
        ClientRequest::AuthenticateRequest(_) => {
            handle_authenticate_with_raw(state, &mut guard, request.raw, headers)
                .await
                .map_err(server_error_to_rpc)
        }
        ClientRequest::NewSessionRequest(_) => {
            require_initialized(&guard)?;
            require_session_caller(state, &guard).await.map_err(server_error_to_rpc)?;
            drop(guard);
            let mut guard = ctx.lock().await;
            handle_session_new(state, &mut guard, driver, sender, request.raw)
                .await
                .map_err(server_error_to_rpc)
        }
        ClientRequest::LoadSessionRequest(_) => {
            require_initialized(&guard)?;
            require_session_caller(state, &guard).await.map_err(server_error_to_rpc)?;
            drop(guard);
            let mut guard = ctx.lock().await;
            handle_session_load(state, &mut guard, request.raw)
                .await
                .map_err(server_error_to_rpc)
        }
        ClientRequest::PromptRequest(_) => {
            require_initialized(&guard)?;
            require_session_caller(state, &guard).await.map_err(server_error_to_rpc)?;
            drop(guard);
            let mut guard = ctx.lock().await;
            handle_session_prompt(state, &mut guard, driver, sender, request.raw)
                .await
                .map_err(server_error_to_rpc)
        }
        ClientRequest::SetSessionModeRequest(_) => Err(Error::method_not_found()),
        ClientRequest::ExtMethodRequest(ext) => {
            let method = ext.method.as_ref();
            if method != "ping" {
                require_session_caller(state, &guard).await.map_err(server_error_to_rpc)?;
            }
            match method {
                "session/list" => handle_session_list(state, request.raw, &guard)
                    .await
                    .map_err(server_error_to_rpc),
                "session/cancel" => {
                    drop(guard);
                    let mut guard = ctx.lock().await;
                    handle_session_cancel(state, &mut guard, driver, sender, request.raw)
                        .await
                        .map_err(server_error_to_rpc)
                }
                "session/pause" => {
                    drop(guard);
                    let mut guard = ctx.lock().await;
                    handle_session_pause(state, &mut guard, driver, sender, request.raw)
                        .await
                        .map_err(server_error_to_rpc)
                }
                "session/resume" => {
                    drop(guard);
                    let mut guard = ctx.lock().await;
                    handle_session_resume(state, &mut guard, driver, sender, request.raw)
                        .await
                        .map_err(server_error_to_rpc)
                }
                "ah/terminal/follow" => {
                    drop(guard);
                    let mut guard = ctx.lock().await;
                    handle_terminal_follow(state, &mut guard, driver, sender, request.raw)
                        .await
                        .map_err(server_error_to_rpc)
                }
                "ah/terminal/write" => {
                    drop(guard);
                    let mut guard = ctx.lock().await;
                    handle_terminal_write(state, &mut guard, driver, sender, request.raw)
                        .await
                        .map_err(server_error_to_rpc)
                }
                "ah/terminal/detach" => {
                    drop(guard);
                    let guard = ctx.lock().await;
                    handle_terminal_detach(state, &guard, driver, sender, request.raw)
                        .await
                        .map_err(server_error_to_rpc)
                }
                "ping" => Ok(request.raw),
                _ => Err(Error::method_not_found()),
            }
        }
        _ => Err(Error::method_not_found()),
    }
}

async fn route_notification(
    state: &AcpTransportState,
    ctx: &Arc<Mutex<AcpSessionContext>>,
    sender: &Arc<Mutex<SplitSink<WebSocket, WsMessage>>>,
    driver: &Arc<Mutex<ValueDispatcher<HarborAgentSide, OutgoingSide>>>,
    notification: WrappedRequest<agent_client_protocol::ClientNotification>,
    _headers: &HeaderMap,
) -> Result<(), Error> {
    match notification.typed {
        ClientNotification::CancelNotification(_) => {
            let mut guard = ctx.lock().await;
            require_session_caller(state, &guard).await.map_err(server_error_to_rpc)?;
            handle_session_cancel(state, &mut guard, driver, sender, notification.raw)
                .await
                .map_err(server_error_to_rpc)?;
        }
        ClientNotification::ExtNotification(_) => {}
    }
    Ok(())
}

fn require_initialized(ctx: &AcpSessionContext) -> Result<(), Error> {
    if ctx.negotiated_caps.is_none() {
        Err(Error::invalid_request()
            .with_data("initialize must be called before session operations"))
    } else {
        Ok(())
    }
}

fn require_authenticated_session(
    state: &AcpTransportState,
    ctx: &AcpSessionContext,
) -> ServerResult<()> {
    if matches!(state.config.auth_policy, AcpAuthPolicy::Anonymous)
        || !state.auth.requires_auth()
        || ctx.authenticated
    {
        Ok(())
    } else {
        Err(ServerError::Auth(
            "ACP authenticate must be called before session operations".to_string(),
        ))
    }
}

/// What every session method asks before it does anything: the connection is
/// authenticated ([`require_authenticated_session`]), and in a multi-tenant
/// deployment its caller resolves to a member whose role may do more than read
/// ([`resolve_acp_caller`]). A credential can also arrive on the open
/// connection (`authenticate`) and a role can change while it is open, so the
/// check at the connection is not enough. A caller without an organization is
/// answered by the method, which says what is missing.
async fn require_session_caller(
    state: &AcpTransportState,
    ctx: &AcpSessionContext,
) -> ServerResult<()> {
    require_authenticated_session(state, ctx)?;
    if state.app_state.config.deployment_mode != crate::config::DeploymentMode::MultiTenant {
        return Ok(());
    }
    if let Some(claims) = ctx.auth_claims.as_ref().filter(|claims| claims.org_id.is_some()) {
        resolve_acp_caller(state, claims).await?;
    }
    Ok(())
}

fn server_error_to_rpc(err: ServerError) -> Error {
    match err {
        ServerError::BadRequest(msg) => Error::invalid_params().with_data(msg),
        ServerError::Validation(_) => Error::invalid_params(),
        ServerError::Auth(msg) | ServerError::Authorization(msg) => {
            Error::auth_required().with_data(msg)
        }
        ServerError::SessionNotFound(id) | ServerError::TaskNotFound(id) => {
            Error::resource_not_found(Some(id))
        }
        _ => Error::internal_error().with_data(err.to_string()),
    }
}

async fn route_request_stdio(
    state: &AcpTransportState,
    ctx: &Arc<Mutex<AcpSessionContext>>,
    driver: &Arc<Mutex<ValueDispatcher<HarborAgentSide, OutgoingSide>>>,
    writer: &AnyWriter,
    request: WrappedRequest<agent_client_protocol::ClientRequest>,
    headers: &HeaderMap,
) -> Result<Value, Error> {
    let mut guard = ctx.lock().await;
    #[allow(unreachable_patterns)]
    match request.typed {
        ClientRequest::InitializeRequest(_) => {
            let caps = JsonRpcTranslator::negotiate_caps(&state.config);
            guard.negotiated_caps = Some(caps.clone());
            drop(guard);
            let req: InitializeLite =
                serde_json::from_value(request.raw.clone()).unwrap_or_default();
            Ok(JsonRpcTranslator::initialize_response_typed(&caps, &req))
        }
        ClientRequest::AuthenticateRequest(_) => {
            handle_authenticate_with_raw(state, &mut guard, request.raw, headers)
                .await
                .map_err(server_error_to_rpc)
        }
        ClientRequest::NewSessionRequest(_) => {
            require_initialized(&guard)?;
            require_session_caller(state, &guard).await.map_err(server_error_to_rpc)?;
            drop(guard);
            let mut guard = ctx.lock().await;
            handle_session_new_stdio(state, &mut guard, driver, writer, request.raw)
                .await
                .map_err(server_error_to_rpc)
        }
        ClientRequest::LoadSessionRequest(_) => {
            require_initialized(&guard)?;
            require_session_caller(state, &guard).await.map_err(server_error_to_rpc)?;
            drop(guard);
            let mut guard = ctx.lock().await;
            handle_session_load_stdio(state, &mut guard, driver, writer, request.raw)
                .await
                .map_err(server_error_to_rpc)
        }
        ClientRequest::PromptRequest(_) => {
            require_initialized(&guard)?;
            require_session_caller(state, &guard).await.map_err(server_error_to_rpc)?;
            drop(guard);
            let mut guard = ctx.lock().await;
            handle_session_prompt_stdio(state, &mut guard, driver, writer, request.raw)
                .await
                .map_err(server_error_to_rpc)
        }
        ClientRequest::SetSessionModeRequest(_) => Err(Error::method_not_found()),
        ClientRequest::ExtMethodRequest(ext) => {
            let method = ext.method.as_ref();
            if method != "ping" {
                require_session_caller(state, &guard).await.map_err(server_error_to_rpc)?;
            }
            match method {
                "session/list" => handle_session_list(state, request.raw, &guard)
                    .await
                    .map_err(server_error_to_rpc),
                "session/cancel" => {
                    drop(guard);
                    let mut guard = ctx.lock().await;
                    handle_session_cancel_stdio(state, &mut guard, driver, writer, request.raw)
                        .await
                        .map_err(server_error_to_rpc)
                }
                "session/pause" => {
                    drop(guard);
                    let mut guard = ctx.lock().await;
                    handle_session_pause_stdio(state, &mut guard, driver, writer, request.raw)
                        .await
                        .map_err(server_error_to_rpc)
                }
                "session/resume" => {
                    drop(guard);
                    let mut guard = ctx.lock().await;
                    handle_session_resume_stdio(state, &mut guard, driver, writer, request.raw)
                        .await
                        .map_err(server_error_to_rpc)
                }
                "ah/terminal/follow" => {
                    drop(guard);
                    let mut guard = ctx.lock().await;
                    handle_terminal_follow_stdio(state, &mut guard, driver, writer, request.raw)
                        .await
                        .map_err(server_error_to_rpc)
                }
                "ah/terminal/write" => {
                    drop(guard);
                    let mut guard = ctx.lock().await;
                    handle_terminal_write_stdio(state, &mut guard, driver, writer, request.raw)
                        .await
                        .map_err(server_error_to_rpc)
                }
                "ah/terminal/detach" => {
                    drop(guard);
                    let guard = ctx.lock().await;
                    handle_terminal_detach_stdio(state, &guard, driver, writer, request.raw)
                        .await
                        .map_err(server_error_to_rpc)
                }
                _ => Err(Error::method_not_found()),
            }
        }
        _ => Err(Error::method_not_found()),
    }
}

async fn route_notification_stdio(
    state: &AcpTransportState,
    ctx: &Arc<Mutex<AcpSessionContext>>,
    driver: &Arc<Mutex<ValueDispatcher<HarborAgentSide, OutgoingSide>>>,
    writer: &AnyWriter,
    notification: WrappedRequest<agent_client_protocol::ClientNotification>,
    _headers: &HeaderMap,
) -> Result<(), Error> {
    match notification.typed {
        ClientNotification::CancelNotification(_) => {
            let mut guard = ctx.lock().await;
            require_session_caller(state, &guard).await.map_err(server_error_to_rpc)?;
            handle_session_cancel_stdio(state, &mut guard, driver, writer, notification.raw)
                .await
                .map_err(server_error_to_rpc)?;
        }
        ClientNotification::ExtNotification(_) => {}
    }
    Ok(())
}

#[derive(Default)]
struct AcpSessionContext {
    negotiated_caps: Option<AgentCapabilities>,
    sessions: HashSet<String>,
    receivers: HashMap<String, Receiver<SessionEvent>>,
    pty_receivers: HashMap<String, tokio::sync::broadcast::Receiver<TaskManagerMessage>>,
    auth_claims: Option<Claims>,
    authenticated: bool,
    /// Cached execution commands derived from recorded tool events to avoid trusting
    /// client-supplied follow commands.
    execution_commands: HashMap<String, HashMap<String, String>>,
    notifier: Notifier,
    /// When the caller's right to the sessions it is subscribed to was last
    /// re-verified ([`reverify_subscriptions`]).
    subscriptions_verified_at: Option<Instant>,
}

fn json_error(id: Value, code: i64, message: &str) -> Value {
    serde_json::json!({
        "id": id,
        "error": { "code": code, "message": message }
    })
}

fn sanitize_command(cmd: &str) -> Option<String> {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.len() > 1024 {
        return None;
    }
    if trimmed.chars().any(|c| c == '\n' || c == '\r') {
        return None;
    }
    Some(trimmed.to_string())
}

/// Derive a human-friendly command string for a tool execution from recorded
/// tool metadata, preferring the tool arguments over the name.
fn tool_event_command(tool_name: &[u8], tool_args: &[u8]) -> Option<String> {
    let args = String::from_utf8_lossy(tool_args).trim().to_string();
    if !args.is_empty() {
        return Some(args);
    }
    let name = String::from_utf8_lossy(tool_name).trim().to_string();
    if !name.is_empty() {
        return Some(name);
    }
    None
}

/// Walk recorded session events (latest first) to find the command associated
/// with an execution id. Only recorder-derived tool metadata is trusted.
async fn resolve_execution_command(
    ctx: &mut AcpSessionContext,
    app_state: &AppState,
    session_id: &str,
    execution_id: &str,
) -> Option<String> {
    if let Some(cmd) = ctx.execution_commands.get(session_id).and_then(|m| m.get(execution_id)) {
        return Some(cmd.clone());
    }
    if let Ok(events) = app_state.session_store.get_session_events(session_id).await {
        if let Some(cmd) = command_from_events(&events, execution_id) {
            ctx.execution_commands
                .entry(session_id.to_string())
                .or_default()
                .insert(execution_id.to_string(), cmd.clone());
            return Some(cmd);
        }
    }
    None
}

fn command_from_events(events: &[SessionEvent], execution_id: &str) -> Option<String> {
    for event in events.iter().rev() {
        match event {
            SessionEvent::ToolUse(ev) if ev.tool_execution_id == execution_id.as_bytes() => {
                if let Some(cmd) = tool_event_command(&ev.tool_name, &ev.tool_args) {
                    return Some(cmd);
                }
            }
            SessionEvent::ToolResult(ev) if ev.tool_execution_id == execution_id.as_bytes() => {
                if let Some(cmd) = tool_event_command(&ev.tool_name, &[]) {
                    return Some(cmd);
                }
            }
            _ => {}
        }
    }
    None
}

async fn session_socket_path_for(app_state: &AppState, session_id: &str) -> Option<String> {
    if let Some(controller) = &app_state.task_controller {
        match controller.session_socket_path(session_id).await {
            Ok(Some(path)) => return Some(path.to_string_lossy().to_string()),
            Ok(None) => {}
            Err(err) => warn!(%session_id, error = %err, "failed to resolve session socket path"),
        }
    }
    None
}

/// When recorder metadata is absent (e.g., synthetic/mock sessions), seed a minimal
/// tool_use event so follower commands can still be derived without trusting the
/// raw client-supplied string forever.
async fn maybe_cache_synthetic_tool_event(
    app_state: &AppState,
    ctx: &mut AcpSessionContext,
    session_id: &str,
    execution_id: &str,
    provided_command: &str,
) {
    if ctx
        .execution_commands
        .get(session_id)
        .and_then(|m| m.get(execution_id))
        .is_some()
    {
        return;
    }
    // Avoid storing obviously invalid commands.
    let Some(cmd) = sanitize_command(provided_command) else {
        return;
    };

    let event = SessionEvent::tool_use(
        "client-supplied".to_string(),
        cmd.clone(),
        execution_id.to_string(),
        SessionToolStatus::Started,
        chrono::Utc::now().timestamp_millis() as u64,
    );
    let _ = app_state.session_store.add_session_event(session_id, event.clone()).await;
    cache_execution_command(&mut ctx.execution_commands, session_id, &event);
}

async fn handle_authenticate_with_raw(
    state: &AcpTransportState,
    ctx: &mut AcpSessionContext,
    raw: Value,
    headers: &HeaderMap,
) -> ServerResult<Value> {
    let req: AuthenticateLite = serde_json::from_value(raw.clone()).unwrap_or_default();
    let meta = req.meta.unwrap_or_default();
    let credentials = AcpCredentials {
        api_key: meta
            .get("apiKey")
            .or_else(|| raw.get("apiKey"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        bearer_token: meta
            .get("token")
            .or_else(|| raw.get("token"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
    };

    let claims = authenticate(&state.auth, state.config.auth_policy, &credentials, headers)?;
    ctx.auth_claims = claims.clone();
    ctx.authenticated = true;

    Ok(json!({
        "authenticated": true,
        "tenantId": claims.as_ref().and_then(|c| c.org_id.clone()),
        "projectId": claims.as_ref().and_then(|c| c.project_id.clone())
    }))
}

/// The organization an ACP request acts in: the authenticated caller's, never
/// one the client names.
///
/// `session/new` used to take `params.tenantId` first and fall back to the JWT
/// claim, so any caller could create a session in another organization by
/// naming it. The client's value is now ignored (and logged when it differs).
/// A multi-tenant deployment requires an authenticated organization: an API
/// key or an anonymous connection carries none, and there is no default
/// organization to fall back to.
///
/// In a real-hosted deployment the claim is re-verified against the caller's
/// live membership on the hosted request pool, exactly as the REST tenant
/// middleware does: a token issued before its user left the organization is
/// refused, rather than acting in it until it expires.
async fn authenticated_acp_org(
    state: &AcpTransportState,
    ctx: &AcpSessionContext,
    client_org: Option<&str>,
) -> ServerResult<Option<String>> {
    let claimed = ctx.auth_claims.as_ref().and_then(|claims| claims.org_id.clone());
    if let Some(client_org) = client_org {
        if claimed.as_deref() != Some(client_org) {
            warn!(
                client_org,
                "ignoring a client-supplied ACP tenantId: the organization comes from the \
                 authenticated identity"
            );
        }
    }
    if claimed.is_none()
        && state.app_state.config.deployment_mode == crate::config::DeploymentMode::MultiTenant
    {
        return Err(ServerError::Auth(
            "ACP sessions in a multi-tenant deployment require an authenticated organization"
                .to_string(),
        ));
    }
    if let (Some(pool), Some(org_id), Some(claims)) = (
        state.hosted_request_pool.as_ref(),
        claimed.as_deref(),
        ctx.auth_claims.as_ref(),
    ) {
        ah_platform_api::middleware::get_member_role(pool, &claims.sub, org_id)
            .await
            .map_err(|error| {
                warn!(org_id, error = %error, "ACP caller is not a live member of its token's organization");
                ServerError::Forbidden(
                    "the authenticated identity is not an active member of its organization"
                        .to_string(),
                )
            })?;
    }
    Ok(claimed)
}

/// The authenticated JWT claims of a multi-tenant ACP caller. An API key or an
/// anonymous connection carries no organization, and a multi-tenant deployment
/// has no default organization to fall back to, so both are refused.
fn authenticated_acp_claims(ctx: &AcpSessionContext) -> ServerResult<&Claims> {
    ctx.auth_claims
        .as_ref()
        .filter(|claims| claims.org_id.is_some())
        .ok_or_else(|| {
            ServerError::Auth(
                "ACP sessions in a multi-tenant deployment require an authenticated organization"
                    .to_string(),
            )
        })
}

/// Resolve the authenticated ACP caller exactly as the REST tenant middleware
/// resolves a Bearer request ([`crate::middleware::tenant::resolve_jwt_caller`]):
/// its organization, its role and live membership (on the hosted request pool,
/// in a real-hosted deployment) and its re-verified active team. In a
/// multi-tenant deployment a role that only reads is refused.
async fn resolve_acp_caller(
    state: &AcpTransportState,
    claims: &Claims,
) -> ServerResult<(
    ah_local_db::TeamContext,
    crate::middleware::tenant::AuthenticatedTenantPrincipal,
)> {
    let (team_ctx, principal) = resolve_acp_member(state, claims).await?;
    if state.app_state.config.deployment_mode == crate::config::DeploymentMode::MultiTenant {
        refuse_read_only_role(claims, &principal)?;
    }
    Ok((team_ctx, principal))
}

/// Refuse a caller whose role only reads (`crate::read_only_roles`).
fn refuse_read_only_role(
    claims: &Claims,
    principal: &crate::middleware::tenant::AuthenticatedTenantPrincipal,
) -> ServerResult<()> {
    let Some(sentence) = crate::read_only_roles::acp_refusal(principal.role.as_deref()) else {
        return Ok(());
    };
    warn!(
        target: "ah_audit",
        event = "read_only_role_refused",
        role = ?principal.role,
        org_id = ?claims.org_id,
        "refused an ACP caller whose role only reads"
    );
    Err(ServerError::Forbidden(sentence))
}

/// [`resolve_acp_caller`] before its role is judged.
async fn resolve_acp_member(
    state: &AcpTransportState,
    claims: &Claims,
) -> ServerResult<(
    ah_local_db::TeamContext,
    crate::middleware::tenant::AuthenticatedTenantPrincipal,
)> {
    crate::middleware::tenant::resolve_jwt_caller(claims, state.hosted_request_pool.as_ref())
        .await
        .map_err(|error| {
            warn!(
                error = ?error,
                "ACP caller is not a live member of its token's organization"
            );
            match error {
                crate::middleware::tenant::TenantError::Unauthorized(message) => {
                    ServerError::Auth(message)
                }
                crate::middleware::tenant::TenantError::Forbidden(_) => ServerError::Forbidden(
                    "the authenticated identity is not an active member of its organization"
                        .to_string(),
                ),
            }
        })
}

/// Resolve the session an ACP method names, for the authenticated caller, or
/// answer exactly as a session that does not exist.
///
/// Every ACP method that takes a session id goes through here before it reads,
/// subscribes to, writes or controls anything (`session/load`, `prompt`,
/// `cancel` as a request and as a notification, `pause`, `resume`, and the
/// `_ah/terminal/*` extensions). The methods used to look the session up by id
/// alone (`SessionStore::get_session`), whose cache hit returns any session
/// this replica holds whatever its organization, so a caller of one
/// organization loaded, prompted, paused, resumed and cancelled another
/// organization's session by naming its id (measured before Batch S1;
/// `specs/Hosted-Tenant-Isolation.md` §ACP tenant binding).
///
/// In a multi-tenant deployment the caller is resolved from the authenticated
/// JWT exactly as the REST tenant middleware resolves a Bearer request
/// ([`crate::middleware::tenant::resolve_jwt_caller`]): the organization from
/// the signed claim, the role and live membership from the hosted request pool,
/// the active team re-verified. The session must then pass the ownership rule
/// of the REST session routes
/// ([`crate::handlers::sessions::caller_may_address_session`]), and it is read
/// through the organization-scoped lookup they use
/// ([`crate::handlers::sessions::require_tenant_session`]). Another
/// organization's session, or one owned by a team the caller has not selected,
/// is answered with the same `SessionNotFound` as a missing one, so the answer
/// says nothing about whether the id exists.
///
/// A single-user deployment has one tenant and keeps the plain lookup.
async fn bind_acp_session(
    state: &AcpTransportState,
    ctx: &AcpSessionContext,
    session_id: &str,
) -> ServerResult<crate::models::InternalSession> {
    let app_state = &state.app_state;
    if app_state.config.deployment_mode != crate::config::DeploymentMode::MultiTenant {
        return app_state
            .session_store
            .get_session(session_id)
            .await?
            .ok_or_else(|| ServerError::SessionNotFound(session_id.to_string()));
    }
    let claims = authenticated_acp_claims(ctx)?;
    let (team_ctx, principal) = resolve_acp_caller(state, claims).await?;
    let request_principal = crate::middleware::tenant::RequestPrincipal(Some(claims.clone()));
    if !crate::handlers::sessions::caller_may_address_session(
        app_state,
        &team_ctx,
        &principal,
        &request_principal,
        session_id,
    )
    .await?
    {
        warn!(
            target: "ah_audit",
            event = "acp_session_not_addressable",
            session_id,
            org_id = %team_ctx.tenant().org_id().as_str(),
            "an ACP caller named a session it may not address; answered as not found"
        );
        return Err(ServerError::SessionNotFound(session_id.to_string()));
    }
    crate::handlers::sessions::require_tenant_session(app_state, team_ctx.tenant(), session_id)
        .await
}

/// Create the session an ACP `session/new` asks for, in the caller's
/// authenticated organization, and return its id.
///
/// In a hosted deployment the session is placed on one of the organization's
/// own executors exactly like `POST /api/v1/sessions`
/// ([`crate::handlers::sessions::place_hosted_session`]); this server never
/// runs it. Elsewhere the session store creates it for the local executor.
async fn create_acp_session(
    state: &AcpTransportState,
    ctx: &AcpSessionContext,
    params: Value,
) -> ServerResult<String> {
    let mut request = translate_create_request(params)?;
    request.org_id = authenticated_acp_org(state, ctx, request.org_id.as_deref()).await?;
    if request.project_id.is_none() {
        request.project_id = ctx.auth_claims.as_ref().and_then(|c| c.project_id.clone());
    }
    let app_state = &state.app_state;
    match crate::hosted_placement::refuse_unavailable_execution(&app_state.config)? {
        crate::hosted_placement::SessionExecution::OrgExecutor => {
            let org_id = request.org_id.clone().ok_or_else(|| {
                ServerError::Auth("ACP session/new requires an authenticated organization".into())
            })?;
            let tenant = ah_local_db::TenantId::new(&org_id)
                .map(ah_local_db::TenantContext::new)
                .map_err(|err| {
                ServerError::Auth(format!("invalid organization claim: {err}"))
            })?;
            let agent =
                request.agents.first().cloned().ok_or_else(|| {
                    ServerError::BadRequest("session/new needs an agent".to_string())
                })?;
            // The session belongs to the caller's selected team, exactly as a
            // `POST /api/v1/sessions` session does: the team scopes the
            // executors it may be placed on, and the session methods address
            // it under the REST session routes' ownership rule
            // (`bind_acp_session`).
            let team = match ctx.auth_claims.as_ref() {
                Some(claims) => resolve_acp_caller(state, claims).await?.0.team().cloned(),
                None => None,
            };
            let session_id = uuid::Uuid::new_v4().to_string();
            let priority =
                crate::models::creation_priority(app_state.session_store.as_ref(), &request)
                    .await
                    .map_err(|error| ServerError::Internal(format!("{error:#}")))?;
            let origin_front_end = crate::models::creation_origin_front_end(
                app_state.session_store.as_ref(),
                &request,
            )
            .await
            .map_err(|error| ServerError::Internal(format!("{error:#}")))?;
            let internal = crate::handlers::tasks::hosted_task_session(
                &session_id,
                &request,
                &agent,
                priority,
                &origin_front_end,
            );
            let record = crate::models::DatabaseSessionStore::record_for_insert(&internal, None)
                .map_err(|err| {
                    ServerError::Internal(format!("failed to create the ACP session: {err}"))
                })?;
            let job = crate::handlers::sessions::place_hosted_session(
                app_state,
                &tenant,
                crate::handlers::sessions::HostedSessionSpec {
                    internal,
                    record,
                    launch_params: Some(crate::handlers::tasks::task_launch_params(
                        &session_id,
                        &request,
                        Some(&agent),
                    )),
                    task_id: None,
                    team,
                    cwd: request.workspace_path.clone(),
                    fs_snapshots: request.working_copy_mode.clone(),
                    owner_user: ctx.auth_claims.as_ref().map(|claims| claims.sub.clone()),
                },
            )
            .await?;
            crate::hosted_placement::spawn_jobs(app_state, &tenant, vec![job]);
            Ok(session_id)
        }
        _ => {
            let service = SessionService::new(Arc::clone(&app_state.session_store));
            let response = service.create_session(&request).await?;
            response
                .session_ids
                .first()
                .cloned()
                .ok_or_else(|| ServerError::Internal("session creation returned no ids".into()))
        }
    }
}

async fn handle_session_new(
    state: &AcpTransportState,
    ctx: &mut AcpSessionContext,
    _driver: &Arc<Mutex<ValueDispatcher<HarborAgentSide, OutgoingSide>>>,
    _sender: &Arc<Mutex<SplitSink<WebSocket, WsMessage>>>,
    params: Value,
) -> ServerResult<Value> {
    let prompt = params.get("prompt").and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let prompt_len = prompt.chars().count();
    if prompt_len > MAX_CONTEXT_CHARS {
        return Ok(json!({
            "accepted": false,
            "stopReason": "context_limit",
            "limitChars": MAX_CONTEXT_CHARS,
            "usedChars": prompt_len,
            "overLimitBy": prompt_len.saturating_sub(MAX_CONTEXT_CHARS),
            "remainingChars": 0
        }));
    }

    let session_id = create_acp_session(state, ctx, params).await?;

    if let Some(session) = state.app_state.session_store.get_session(&session_id).await? {
        subscribe_session(ctx, &state.app_state, &session_id).await;
        let _ = seed_history(&state.app_state, &session_id, &ctx.notifier).await;
        ctx.sessions.insert(session_id.clone());
        let _ = state
            .app_state
            .session_store
            .add_session_event(
                &session_id,
                SessionEvent::status(
                    session.session.status.clone(),
                    chrono::Utc::now().timestamp_millis() as u64,
                ),
            )
            .await;
        let models = session_models_for_agent(&state.app_state, &session.session.agent)
            .unwrap_or(Value::Null);
        let mut resp = json!({
            "sessionId": session_id,
            "status": session.session.status.to_string(),
            "tenantId": session.session.org_id,
            "projectId": session.session.project_id,
            "workspace": session.session.workspace.mount_path,
            "agent": session.session.agent.display_name.clone().unwrap_or_else(|| session.session.agent.model.clone()),
            "models": models,
        });

        // Surface workspace mount path in ACP extension meta so clients can locate the working dir
        // when policy allows. Uses `_meta._ah.workspaceDir` per extension naming guidance.
        if !session.session.workspace.mount_path.is_empty() {
            resp["_meta"] = json!({
                "_ah": {
                    "workspaceDir": session.session.workspace.mount_path.clone()
                }
            });
        }

        Ok(resp)
    } else {
        Err(ServerError::SessionNotFound(session_id))
    }
}

async fn handle_session_new_stdio(
    state: &AcpTransportState,
    ctx: &mut AcpSessionContext,
    _driver: &Arc<Mutex<ValueDispatcher<HarborAgentSide, OutgoingSide>>>,
    _writer: &AnyWriter,
    params: Value,
) -> ServerResult<Value> {
    let prompt = params.get("prompt").and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let prompt_len = prompt.chars().count();
    if prompt_len > MAX_CONTEXT_CHARS {
        return Ok(json!({
            "accepted": false,
            "stopReason": "context_limit",
            "limitChars": MAX_CONTEXT_CHARS,
            "usedChars": prompt_len,
            "overLimitBy": prompt_len.saturating_sub(MAX_CONTEXT_CHARS),
            "remainingChars": 0
        }));
    }

    let session_id = create_acp_session(state, ctx, params).await?;

    if let Some(session) = state.app_state.session_store.get_session(&session_id).await? {
        subscribe_session_stdio(ctx, &state.app_state, &session_id).await;
        let _ = seed_history_stdio(&state.app_state, &session_id, &ctx.notifier).await;
        ctx.sessions.insert(session_id.clone());
        let _ = state
            .app_state
            .session_store
            .add_session_event(
                &session_id,
                SessionEvent::status(
                    session.session.status.clone(),
                    chrono::Utc::now().timestamp_millis() as u64,
                ),
            )
            .await;
        let models = session_models_for_agent(&state.app_state, &session.session.agent)
            .unwrap_or(Value::Null);
        let mut resp = json!({
            "sessionId": session_id,
            "status": session.session.status.to_string(),
            "tenantId": session.session.org_id,
            "projectId": session.session.project_id,
            "workspace": session.session.workspace.mount_path,
            "agent": session.session.agent.display_name.clone().unwrap_or_else(|| session.session.agent.model.clone()),
            "models": models,
        });

        if !session.session.workspace.mount_path.is_empty() {
            resp["_meta"] = json!({
                "_ah": {
                    "workspaceDir": session.session.workspace.mount_path.clone()
                }
            });
        }

        Ok(resp)
    } else {
        Err(ServerError::SessionNotFound(session_id))
    }
}

async fn handle_terminal_write(
    state: &AcpTransportState,
    ctx: &mut AcpSessionContext,
    _driver: &Arc<Mutex<ValueDispatcher<HarborAgentSide, OutgoingSide>>>,
    _sender: &Arc<Mutex<SplitSink<WebSocket, WsMessage>>>,
    params: Value,
) -> ServerResult<Value> {
    let session_id = params
        .get("sessionId")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ServerError::BadRequest("sessionId is required".into()))?;
    bind_acp_session(state, ctx, session_id).await?;
    let data_b64 = params
        .get("data")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ServerError::BadRequest("data is required".into()))?;

    let bytes = B64
        .decode(data_b64)
        .map_err(|_| ServerError::BadRequest("data must be base64".into()))?;

    let controller = state
        .app_state
        .task_controller
        .as_ref()
        .ok_or_else(|| ServerError::NotImplemented("terminal write unavailable".into()))?;
    controller
        .inject_bytes(session_id, &bytes)
        .await
        .map_err(|e| ServerError::Internal(format!("failed to write to terminal: {e}")))?;

    subscribe_session(ctx, &state.app_state, session_id).await;
    Ok(json!({"sessionId": session_id, "accepted": true}))
}

async fn handle_terminal_write_stdio(
    state: &AcpTransportState,
    ctx: &mut AcpSessionContext,
    _driver: &Arc<Mutex<ValueDispatcher<HarborAgentSide, OutgoingSide>>>,
    _writer: &AnyWriter,
    params: Value,
) -> ServerResult<Value> {
    let session_id = params
        .get("sessionId")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ServerError::BadRequest("sessionId is required".into()))?;
    bind_acp_session(state, ctx, session_id).await?;
    let data_b64 = params
        .get("data")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ServerError::BadRequest("data is required".into()))?;

    let bytes = B64
        .decode(data_b64)
        .map_err(|_| ServerError::BadRequest("data must be base64".into()))?;

    let controller = state
        .app_state
        .task_controller
        .as_ref()
        .ok_or_else(|| ServerError::NotImplemented("terminal write unavailable".into()))?;
    controller
        .inject_bytes(session_id, &bytes)
        .await
        .map_err(|e| ServerError::Internal(format!("failed to write to terminal: {e}")))?;

    subscribe_session_stdio(ctx, &state.app_state, session_id).await;
    Ok(json!({"sessionId": session_id, "accepted": true}))
}

async fn handle_terminal_follow(
    state: &AcpTransportState,
    ctx: &mut AcpSessionContext,
    _driver: &Arc<Mutex<ValueDispatcher<HarborAgentSide, OutgoingSide>>>,
    sender: &Arc<Mutex<SplitSink<WebSocket, WsMessage>>>,
    params: Value,
) -> ServerResult<Value> {
    let session_id = params
        .get("sessionId")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ServerError::BadRequest("sessionId is required".into()))?;
    bind_acp_session(state, ctx, session_id).await?;
    let execution_id = params
        .get("executionId")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ServerError::BadRequest("executionId is required".into()))?;
    if let Some(provided) = params.get("command").and_then(|v| v.as_str()) {
        maybe_cache_synthetic_tool_event(&state.app_state, ctx, session_id, execution_id, provided)
            .await;
    }

    let cmd_string = resolve_execution_command(ctx, &state.app_state, session_id, execution_id)
        .await
        .ok_or_else(|| {
            ServerError::BadRequest(
                "executionId has no recorded command (recorder metadata missing)".into(),
            )
        })?;

    let session_socket = session_socket_path_for(&state.app_state, session_id).await;
    let cmd = follower_command(
        execution_id,
        session_id,
        &cmd_string,
        session_socket.as_deref(),
    );

    let notifier = ctx.notifier.clone();
    let update = terminal_follow_params(session_id, execution_id, &cmd, session_socket.as_deref());
    fanout_terminal_update_ws(sender, &notifier, update.clone()).await;

    // Attempt to stream PTY backlog + live updates when available.
    if let Some(controller) = &state.app_state.task_controller {
        match controller.subscribe_pty(session_id).await {
            Ok((backlog, mut rx)) => {
                for msg in backlog {
                    if should_fanout_terminal_message(&msg) {
                        let params = terminal_to_params(session_id, &msg);
                        fanout_terminal_update_ws(sender, &notifier, params).await;
                    }
                }
                let notifier_clone = notifier.clone();
                let sender_clone = Arc::clone(sender);
                let session = session_id.to_string();
                tokio::spawn(async move {
                    while let Ok(msg) = rx.recv().await {
                        if should_fanout_terminal_message(&msg) {
                            let params = terminal_to_params(&session, &msg);
                            fanout_terminal_update_ws(&sender_clone, &notifier_clone, params).await;
                        }
                    }
                });
            }
            Err(err) => {
                tracing::debug!("PTY subscribe unavailable for {}: {}", session_id, err);
            }
        }
    }

    Ok(json!({ "sessionId": session_id, "executionId": execution_id, "command": cmd }))
}

async fn handle_terminal_follow_stdio(
    state: &AcpTransportState,
    ctx: &mut AcpSessionContext,
    _driver: &Arc<Mutex<ValueDispatcher<HarborAgentSide, OutgoingSide>>>,
    writer: &AnyWriter,
    params: Value,
) -> ServerResult<Value> {
    let session_id = params
        .get("sessionId")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ServerError::BadRequest("sessionId is required".into()))?;
    bind_acp_session(state, ctx, session_id).await?;
    let execution_id = params
        .get("executionId")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ServerError::BadRequest("executionId is required".into()))?;
    if let Some(provided) = params.get("command").and_then(|v| v.as_str()) {
        maybe_cache_synthetic_tool_event(&state.app_state, ctx, session_id, execution_id, provided)
            .await;
    }
    let cmd_string = resolve_execution_command(ctx, &state.app_state, session_id, execution_id)
        .await
        .ok_or_else(|| {
            ServerError::BadRequest(
                "executionId has no recorded command (recorder metadata missing)".into(),
            )
        })?;

    let session_socket = session_socket_path_for(&state.app_state, session_id).await;
    let cmd = follower_command(
        execution_id,
        session_id,
        &cmd_string,
        session_socket.as_deref(),
    );

    let notifier = ctx.notifier.clone();
    let update = terminal_follow_params(session_id, execution_id, &cmd, session_socket.as_deref());
    fanout_terminal_update_stdio(writer, &notifier, update.clone()).await;

    if let Some(controller) = &state.app_state.task_controller {
        match controller.subscribe_pty(session_id).await {
            Ok((backlog, mut rx)) => {
                for msg in backlog {
                    if should_fanout_terminal_message(&msg) {
                        let params = terminal_to_params(session_id, &msg);
                        fanout_terminal_update_stdio(writer, &notifier, params).await;
                    }
                }
                let notifier_clone = notifier.clone();
                let writer_clone = Arc::clone(writer);
                let session = session_id.to_string();
                tokio::spawn(async move {
                    while let Ok(msg) = rx.recv().await {
                        if should_fanout_terminal_message(&msg) {
                            let params = terminal_to_params(&session, &msg);
                            fanout_terminal_update_stdio(&writer_clone, &notifier_clone, params)
                                .await;
                        }
                    }
                });
            }
            Err(err) => {
                tracing::debug!("PTY subscribe unavailable for {}: {}", session_id, err);
            }
        }
    }

    Ok(json!({ "sessionId": session_id, "executionId": execution_id, "command": cmd }))
}

async fn handle_terminal_detach(
    state: &AcpTransportState,
    ctx: &AcpSessionContext,
    _driver: &Arc<Mutex<ValueDispatcher<HarborAgentSide, OutgoingSide>>>,
    sender: &Arc<Mutex<SplitSink<WebSocket, WsMessage>>>,
    params: Value,
) -> ServerResult<Value> {
    let session_id = params
        .get("sessionId")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ServerError::BadRequest("sessionId is required".into()))?;
    bind_acp_session(state, ctx, session_id).await?;
    let notifier = &ctx.notifier;
    let execution_id = params
        .get("executionId")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ServerError::BadRequest("executionId is required".into()))?;

    let update = terminal_detach_params(session_id, execution_id);
    let _ = send_raw_session_update_ws(sender, update.clone()).await;
    let _ = send_session_notification(session_update_from_json(&update), notifier).await;

    Ok(json!({ "sessionId": session_id, "executionId": execution_id, "detached": true }))
}

async fn handle_terminal_detach_stdio(
    state: &AcpTransportState,
    ctx: &AcpSessionContext,
    _driver: &Arc<Mutex<ValueDispatcher<HarborAgentSide, OutgoingSide>>>,
    writer: &AnyWriter,
    params: Value,
) -> ServerResult<Value> {
    let session_id = params
        .get("sessionId")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ServerError::BadRequest("sessionId is required".into()))?;
    bind_acp_session(state, ctx, session_id).await?;
    let notifier = &ctx.notifier;
    let execution_id = params
        .get("executionId")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ServerError::BadRequest("executionId is required".into()))?;

    let update = terminal_detach_params(session_id, execution_id);
    let _ = send_raw_session_update(writer, update.clone()).await;
    let _ = send_session_notification(session_update_from_json(&update), notifier).await;

    Ok(json!({ "sessionId": session_id, "executionId": execution_id, "detached": true }))
}

async fn handle_session_list(
    state: &AcpTransportState,
    params: Value,
    ctx: &AcpSessionContext,
) -> ServerResult<Value> {
    let offset = params.get("offset").and_then(|v| v.as_u64()).unwrap_or(0);
    let limit = params.get("limit").and_then(|v| v.as_u64());
    let multi_tenant =
        state.app_state.config.deployment_mode == crate::config::DeploymentMode::MultiTenant;

    let mut filters = FilterQuery {
        status: params.get("status").and_then(|v| v.as_str()).map(|s| s.to_string()),
        agent: params.get("agent").and_then(|v| v.as_str()).map(|s| s.to_string()),
        project_id: params
            .get("projectId")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .or_else(|| ctx.auth_claims.as_ref().and_then(|c| c.project_id.clone())),
        org_id: None,
        task_id: params.get("taskId").and_then(|v| v.as_str()).map(|s| s.to_string()),
        ..FilterQuery::default()
    };

    let sessions = if multi_tenant {
        // A multi-tenant listing is exactly the REST listing for the same
        // caller (`handlers::sessions::list_sessions`): the caller is resolved
        // as the REST tenant middleware resolves a Bearer request (the
        // organization from the signed claim, live membership and the active
        // team re-verified), and the store lists that organization's sessions
        // narrowed to the selected team plus the organization-level ones
        // (`SessionStore::list_sessions_for_team`). The organization is never
        // one the client names, and before Batch S2 the listing ignored the
        // active team and showed every team's sessions
        // (issue `2026-10-15-acp-session-list-shows-teams-the-caller-has-not-selected`, fixed in `3c83108956`).
        let claims = authenticated_acp_claims(ctx)?;
        if let Some(client_org) = params.get("tenantId").and_then(|v| v.as_str()) {
            if claims.org_id.as_deref() != Some(client_org) {
                warn!(
                    client_org,
                    "ignoring a client-supplied ACP tenantId: the organization comes from the \
                     authenticated identity"
                );
            }
        }
        let (team_ctx, _principal) = resolve_acp_caller(state, claims).await?;
        let org_id = team_ctx.tenant().org_id().as_str().to_string();
        state
            .app_state
            .session_store
            .list_sessions_for_team(
                &filters,
                &org_id,
                team_ctx.team().map(|team| team.as_str()),
                false,
            )
            .await?
    } else {
        filters.org_id = params
            .get("tenantId")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .or_else(|| ctx.auth_claims.as_ref().and_then(|c| c.org_id.clone()));
        state.app_state.session_store.list_sessions(&filters).await?
    };
    let start = offset.min(sessions.len() as u64) as usize;
    let end = limit
        .map(|l| start.saturating_add(l as usize).min(sessions.len()))
        .unwrap_or_else(|| sessions.len());

    let items: Vec<Value> =
        sessions.iter().skip(start).take(end - start).map(session_to_json).collect();
    Ok(json!({ "items": items, "total": sessions.len(), "offset": offset, "limit": limit }))
}

async fn handle_session_load(
    state: &AcpTransportState,
    ctx: &mut AcpSessionContext,
    params: Value,
) -> ServerResult<Value> {
    let session_id = params
        .get("sessionId")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ServerError::BadRequest("sessionId is required".into()))?;

    let session = bind_acp_session(state, ctx, session_id).await?;
    subscribe_session(ctx, &state.app_state, session_id).await;
    let _ = seed_history(&state.app_state, session_id, &ctx.notifier).await;
    ctx.sessions.insert(session_id.to_string());
    let models =
        session_models_for_agent(&state.app_state, &session.session.agent).unwrap_or(Value::Null);
    Ok(json!({
        "session": session_to_json(&session.session),
        "models": models,
    }))
}

async fn handle_session_load_stdio(
    state: &AcpTransportState,
    ctx: &mut AcpSessionContext,
    _driver: &Arc<Mutex<ValueDispatcher<HarborAgentSide, OutgoingSide>>>,
    _writer: &AnyWriter,
    params: Value,
) -> ServerResult<Value> {
    let session_id = params
        .get("sessionId")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ServerError::BadRequest("sessionId is required".into()))?;

    let session = bind_acp_session(state, ctx, session_id).await?;
    subscribe_session_stdio(ctx, &state.app_state, session_id).await;
    let _ = seed_history_stdio(&state.app_state, session_id, &ctx.notifier).await;
    ctx.sessions.insert(session_id.to_string());
    let models =
        session_models_for_agent(&state.app_state, &session.session.agent).unwrap_or(Value::Null);
    Ok(json!({
        "session": session_to_json(&session.session),
        "models": models,
    }))
}

async fn deliver_structured_session_prompt(
    state: &AcpTransportState,
    session_id: &str,
    status: SessionStatus,
    message: &str,
) -> ServerResult<Value> {
    match crate::session_delivery::deliver_to_session(
        state.app_state.session_store.clone(),
        state.app_state.task_controller.clone(),
        None,
        session_id,
        status,
        message,
        ah_rest_api_contract::SessionDeliverer::Human,
    )
    .await
    {
        Ok(_) => Ok(json!({
            "sessionId": session_id,
            "accepted": true
        })),
        Err(ServerError::StructuredPromptUnavailable(_)) => Ok(json!({
            "sessionId": session_id,
            "accepted": false,
            "stopReason": "structured_prompt_unavailable"
        })),
        Err(error) => Err(error),
    }
}

async fn handle_session_prompt(
    state: &AcpTransportState,
    ctx: &mut AcpSessionContext,
    _driver: &Arc<Mutex<ValueDispatcher<HarborAgentSide, OutgoingSide>>>,
    _sender: &Arc<Mutex<SplitSink<WebSocket, WsMessage>>>,
    params: Value,
) -> ServerResult<Value> {
    let session_id = params
        .get("sessionId")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ServerError::BadRequest("sessionId is required".into()))?;
    let message = params
        .get("message")
        .or_else(|| params.get("prompt"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| ServerError::BadRequest("message is required".into()))?;
    let message_chars = message.chars().count();
    if message_chars > MAX_CONTEXT_CHARS {
        return Ok(json!({
            "sessionId": session_id,
            "accepted": false,
            "stopReason": "context_limit",
            "limitChars": MAX_CONTEXT_CHARS,
            "usedChars": message_chars,
            "currentChars": 0,
            "overLimitBy": message_chars.saturating_sub(MAX_CONTEXT_CHARS),
            "remainingChars": 0
        }));
    }

    let session = bind_acp_session(state, ctx, session_id).await?;

    if !matches!(
        session.session.status,
        SessionStatus::Queued
            | SessionStatus::Provisioning
            | SessionStatus::Running
            | SessionStatus::Resuming
    ) {
        return Err(ServerError::BadRequest(format!(
            "session {} is in {} state and is not accepting prompts",
            session_id, session.session.status
        )));
    }

    let current_context =
        current_context_chars(&state.app_state, session_id, &session.session).await?;
    if current_context + message_chars > MAX_CONTEXT_CHARS {
        let over_by = current_context + message_chars - MAX_CONTEXT_CHARS;
        let remaining = MAX_CONTEXT_CHARS.saturating_sub(current_context);
        return Ok(json!({
            "sessionId": session_id,
            "accepted": false,
            "stopReason": "context_limit",
            "limitChars": MAX_CONTEXT_CHARS,
            "usedChars": current_context + message_chars,
            "currentChars": current_context,
            "rejectedChars": message_chars,
            "overLimitBy": over_by,
            "remainingChars": remaining
        }));
    }

    subscribe_session(ctx, &state.app_state, session_id).await;
    let notifier = ctx.notifier.clone();
    let _ = seed_history(&state.app_state, session_id, &notifier).await;
    ctx.sessions.insert(session_id.to_string());
    deliver_structured_session_prompt(state, session_id, session.session.status, message).await
}

async fn handle_session_prompt_stdio(
    state: &AcpTransportState,
    ctx: &mut AcpSessionContext,
    _driver: &Arc<Mutex<ValueDispatcher<HarborAgentSide, OutgoingSide>>>,
    _writer: &AnyWriter,
    params: Value,
) -> ServerResult<Value> {
    let session_id = params
        .get("sessionId")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ServerError::BadRequest("sessionId is required".into()))?;
    let message = params
        .get("message")
        .or_else(|| params.get("prompt"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| ServerError::BadRequest("message is required".into()))?;
    let message_chars = message.chars().count();
    if message_chars > MAX_CONTEXT_CHARS {
        return Ok(json!({
            "sessionId": session_id,
            "accepted": false,
            "stopReason": "context_limit",
            "limitChars": MAX_CONTEXT_CHARS,
            "usedChars": message_chars,
            "currentChars": 0,
            "overLimitBy": message_chars.saturating_sub(MAX_CONTEXT_CHARS),
            "remainingChars": 0
        }));
    }

    let session = bind_acp_session(state, ctx, session_id).await?;

    if !matches!(
        session.session.status,
        SessionStatus::Queued
            | SessionStatus::Provisioning
            | SessionStatus::Running
            | SessionStatus::Resuming
    ) {
        return Err(ServerError::BadRequest(format!(
            "session {} is in {} state and is not accepting prompts",
            session_id, session.session.status
        )));
    }

    let current_context =
        current_context_chars(&state.app_state, session_id, &session.session).await?;
    if current_context + message_chars > MAX_CONTEXT_CHARS {
        let over_by = current_context + message_chars - MAX_CONTEXT_CHARS;
        let remaining = MAX_CONTEXT_CHARS.saturating_sub(current_context);
        return Ok(json!({
            "sessionId": session_id,
            "accepted": false,
            "stopReason": "context_limit",
            "limitChars": MAX_CONTEXT_CHARS,
            "usedChars": current_context + message_chars,
            "currentChars": current_context,
            "rejectedChars": message_chars,
            "overLimitBy": over_by,
            "remainingChars": remaining
        }));
    }

    subscribe_session_stdio(ctx, &state.app_state, session_id).await;
    let notifier = ctx.notifier.clone();
    let _ = seed_history_stdio(&state.app_state, session_id, &notifier).await;
    ctx.sessions.insert(session_id.to_string());
    deliver_structured_session_prompt(state, session_id, session.session.status, message).await
}

async fn handle_session_cancel(
    state: &AcpTransportState,
    ctx: &mut AcpSessionContext,
    _driver: &Arc<Mutex<ValueDispatcher<HarborAgentSide, OutgoingSide>>>,
    _sender: &Arc<Mutex<SplitSink<WebSocket, WsMessage>>>,
    params: Value,
) -> ServerResult<Value> {
    let session_id = params
        .get("sessionId")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ServerError::BadRequest("sessionId is required".into()))?;

    let mut session = bind_acp_session(state, ctx, session_id).await?;

    subscribe_session(ctx, &state.app_state, session_id).await;
    let notifier = ctx.notifier.clone();
    let _ = seed_history(&state.app_state, session_id, &notifier).await;
    ctx.sessions.insert(session_id.to_string());

    let controller = state
        .app_state
        .task_controller
        .as_ref()
        .ok_or_else(|| ServerError::NotImplemented("task controller unavailable".into()))?;
    controller
        .stop_task(session_id)
        .await
        .map_err(|e| ServerError::Internal(format!("failed to stop task: {e}")))?;

    session.session.status = SessionStatus::Cancelled;
    state.app_state.session_store.update_session(session_id, &session).await?;
    state
        .app_state
        .session_store
        .add_session_event(
            session_id,
            SessionEvent::status(
                SessionStatus::Cancelled,
                chrono::Utc::now().timestamp_millis() as u64,
            ),
        )
        .await?;

    Ok(json!({
        "sessionId": session_id,
        "cancelled": true
    }))
}

async fn handle_session_cancel_stdio(
    state: &AcpTransportState,
    ctx: &mut AcpSessionContext,
    _driver: &Arc<Mutex<ValueDispatcher<HarborAgentSide, OutgoingSide>>>,
    _writer: &AnyWriter,
    params: Value,
) -> ServerResult<Value> {
    let session_id = params
        .get("sessionId")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ServerError::BadRequest("sessionId is required".into()))?;

    let mut session = bind_acp_session(state, ctx, session_id).await?;

    subscribe_session_stdio(ctx, &state.app_state, session_id).await;
    let notifier = ctx.notifier.clone();
    let _ = seed_history_stdio(&state.app_state, session_id, &notifier).await;
    ctx.sessions.insert(session_id.to_string());

    let controller = state
        .app_state
        .task_controller
        .as_ref()
        .ok_or_else(|| ServerError::NotImplemented("task controller unavailable".into()))?;
    controller
        .stop_task(session_id)
        .await
        .map_err(|e| ServerError::Internal(format!("failed to stop task: {e}")))?;

    session.session.status = SessionStatus::Cancelled;
    state.app_state.session_store.update_session(session_id, &session).await?;
    state
        .app_state
        .session_store
        .add_session_event(
            session_id,
            SessionEvent::status(
                SessionStatus::Cancelled,
                chrono::Utc::now().timestamp_millis() as u64,
            ),
        )
        .await?;

    Ok(json!({
        "sessionId": session_id,
        "cancelled": true
    }))
}

async fn handle_session_pause(
    state: &AcpTransportState,
    ctx: &mut AcpSessionContext,
    _driver: &Arc<Mutex<ValueDispatcher<HarborAgentSide, OutgoingSide>>>,
    _sender: &Arc<Mutex<SplitSink<WebSocket, WsMessage>>>,
    params: Value,
) -> ServerResult<Value> {
    let session_id = params
        .get("sessionId")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ServerError::BadRequest("sessionId is required".into()))?;

    let mut session = bind_acp_session(state, ctx, session_id).await?;

    subscribe_session(ctx, &state.app_state, session_id).await;
    let notifier = ctx.notifier.clone();
    let _ = seed_history(&state.app_state, session_id, &notifier).await;
    ctx.sessions.insert(session_id.to_string());

    session.session.status = SessionStatus::Paused;
    state.app_state.session_store.update_session(session_id, &session).await?;
    state
        .app_state
        .session_store
        .add_session_event(
            session_id,
            SessionEvent::status(
                SessionStatus::Paused,
                chrono::Utc::now().timestamp_millis() as u64,
            ),
        )
        .await?;

    let controller = state
        .app_state
        .task_controller
        .as_ref()
        .ok_or_else(|| ServerError::NotImplemented("task controller unavailable".into()))?;
    controller
        .pause_task(session_id)
        .await
        .map_err(|e| ServerError::Internal(format!("failed to pause task: {e}")))?;

    Ok(json!({
        "sessionId": session_id,
        "status": "paused"
    }))
}

async fn handle_session_pause_stdio(
    state: &AcpTransportState,
    ctx: &mut AcpSessionContext,
    _driver: &Arc<Mutex<ValueDispatcher<HarborAgentSide, OutgoingSide>>>,
    _writer: &AnyWriter,
    params: Value,
) -> ServerResult<Value> {
    let session_id = params
        .get("sessionId")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ServerError::BadRequest("sessionId is required".into()))?;

    let mut session = bind_acp_session(state, ctx, session_id).await?;

    subscribe_session_stdio(ctx, &state.app_state, session_id).await;
    let notifier = ctx.notifier.clone();
    let _ = seed_history_stdio(&state.app_state, session_id, &notifier).await;
    ctx.sessions.insert(session_id.to_string());

    session.session.status = SessionStatus::Paused;
    state.app_state.session_store.update_session(session_id, &session).await?;
    state
        .app_state
        .session_store
        .add_session_event(
            session_id,
            SessionEvent::status(
                SessionStatus::Paused,
                chrono::Utc::now().timestamp_millis() as u64,
            ),
        )
        .await?;

    let controller = state
        .app_state
        .task_controller
        .as_ref()
        .ok_or_else(|| ServerError::NotImplemented("task controller unavailable".into()))?;
    controller
        .pause_task(session_id)
        .await
        .map_err(|e| ServerError::Internal(format!("failed to pause task: {e}")))?;

    Ok(json!({
        "sessionId": session_id,
        "status": "paused"
    }))
}

/// Resume `session`, which `session/resume` named and its caller may address,
/// on either ACP transport. One that leaves repositories of its starting
/// point out is not started in this release: it is refused before its status
/// is written.
async fn resume_bound_session(
    app_state: &AppState,
    session_id: &str,
    mut session: crate::models::InternalSession,
) -> ServerResult<Value> {
    let tenant = crate::executor::tenant_context_for_launch(&session.session)
        .map_err(|error| ServerError::Internal(error.to_string()))?;
    Box::pin(crate::admission::refuse_session_leaving_repositories_out(
        app_state.db.as_ref(),
        &tenant,
        session_id,
    ))
    .await?;

    session.session.status = SessionStatus::Running;
    app_state.session_store.update_session(session_id, &session).await?;
    app_state
        .session_store
        .add_session_event(
            session_id,
            SessionEvent::status(
                SessionStatus::Running,
                chrono::Utc::now().timestamp_millis() as u64,
            ),
        )
        .await?;

    let controller = app_state
        .task_controller
        .as_ref()
        .ok_or_else(|| ServerError::NotImplemented("task controller unavailable".into()))?;
    controller
        .resume_task(session_id)
        .await
        .map_err(|e| ServerError::Internal(format!("failed to resume task: {e}")))?;

    Ok(json!({
        "sessionId": session_id,
        "status": "running"
    }))
}

async fn handle_session_resume(
    state: &AcpTransportState,
    ctx: &mut AcpSessionContext,
    _driver: &Arc<Mutex<ValueDispatcher<HarborAgentSide, OutgoingSide>>>,
    _sender: &Arc<Mutex<SplitSink<WebSocket, WsMessage>>>,
    params: Value,
) -> ServerResult<Value> {
    let session_id = params
        .get("sessionId")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ServerError::BadRequest("sessionId is required".into()))?;

    let session = bind_acp_session(state, ctx, session_id).await?;

    subscribe_session(ctx, &state.app_state, session_id).await;
    let notifier = ctx.notifier.clone();
    let _ = seed_history(&state.app_state, session_id, &notifier).await;
    ctx.sessions.insert(session_id.to_string());

    resume_bound_session(&state.app_state, session_id, session).await
}

async fn handle_session_resume_stdio(
    state: &AcpTransportState,
    ctx: &mut AcpSessionContext,
    _driver: &Arc<Mutex<ValueDispatcher<HarborAgentSide, OutgoingSide>>>,
    _writer: &AnyWriter,
    params: Value,
) -> ServerResult<Value> {
    let session_id = params
        .get("sessionId")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ServerError::BadRequest("sessionId is required".into()))?;

    let session = bind_acp_session(state, ctx, session_id).await?;

    subscribe_session_stdio(ctx, &state.app_state, session_id).await;
    let notifier = ctx.notifier.clone();
    let _ = seed_history_stdio(&state.app_state, session_id, &notifier).await;
    ctx.sessions.insert(session_id.to_string());

    resume_bound_session(&state.app_state, session_id, session).await
}

/// How long a live subscription keeps delivering after its caller's right to
/// the session was last verified, at most ([`reverify_subscriptions`]).
const ACP_SUBSCRIPTION_REVERIFY_INTERVAL: Duration = Duration::from_secs(1);

/// Stop every live subscription whose caller may no longer address its session.
///
/// `session/load` and `session/new` subscribe a connection to a session's
/// events (and its terminal) once, after binding the session to the caller
/// ([`bind_acp_session`]). Every ACP method re-verifies the caller, but a
/// subscription is not a method: before Batch S2 it kept streaming the
/// session's events after the caller's organization membership, or the team
/// membership that let it address the session, was revoked, until the
/// connection closed
/// (issue `2026-10-15-acp-subscriptions-keep-streaming-after-the-callers-membership-is-revoked`, fixed in `1539a99da4`).
///
/// So, in a multi-tenant deployment, before a batch of events is delivered the
/// caller is resolved again exactly as the methods resolve it
/// ([`resolve_acp_caller`]: live organization membership and the active team
/// re-verified on the hosted request pool) and each subscribed session must
/// still pass the REST session routes' ownership rule
/// ([`crate::handlers::sessions::caller_may_address_session`]). A session that
/// fails, or every session when the caller itself no longer resolves, loses its
/// subscriptions, and its undelivered events are dropped with them. A failed
/// verification fails closed. The check runs only when an event is waiting and
/// at most once per [`ACP_SUBSCRIPTION_REVERIFY_INTERVAL`], so a revocation
/// stops the stream within that interval, and an idle subscription costs no
/// query.
async fn reverify_subscriptions(state: &AcpTransportState, ctx: &mut AcpSessionContext) {
    if state.app_state.config.deployment_mode != crate::config::DeploymentMode::MultiTenant {
        return;
    }
    let pending = ctx.receivers.values().any(|receiver| !receiver.is_empty())
        || ctx.pty_receivers.values().any(|receiver| !receiver.is_empty());
    if !pending {
        return;
    }
    if ctx
        .subscriptions_verified_at
        .is_some_and(|verified_at| verified_at.elapsed() < ACP_SUBSCRIPTION_REVERIFY_INTERVAL)
    {
        return;
    }
    let subscribed: std::collections::BTreeSet<String> =
        ctx.receivers.keys().chain(ctx.pty_receivers.keys()).cloned().collect();
    let revoked: Vec<(String, String)> = match subscription_caller(state, ctx).await {
        Ok((team_ctx, principal, request_principal)) => {
            let mut revoked = Vec::new();
            for session_id in &subscribed {
                match crate::handlers::sessions::caller_may_address_session(
                    &state.app_state,
                    &team_ctx,
                    &principal,
                    &request_principal,
                    session_id,
                )
                .await
                {
                    Ok(true) => {}
                    Ok(false) => revoked.push((
                        session_id.clone(),
                        "the caller may no longer address the session".to_string(),
                    )),
                    Err(error) => revoked.push((session_id.clone(), error.to_string())),
                }
            }
            revoked
        }
        Err(error) => {
            let reason = error.to_string();
            subscribed
                .iter()
                .map(|session_id| (session_id.clone(), reason.clone()))
                .collect()
        }
    };
    if revoked.is_empty() {
        ctx.subscriptions_verified_at = Some(Instant::now());
        return;
    }
    let org_id = ctx.auth_claims.as_ref().and_then(|claims| claims.org_id.clone());
    for (session_id, reason) in revoked {
        warn!(
            target: "ah_audit",
            event = "acp_subscription_revoked",
            session_id = %session_id,
            org_id = ?org_id,
            reason = %reason,
            "stopped an ACP subscription whose caller may no longer address the session"
        );
        ctx.receivers.remove(&session_id);
        ctx.pty_receivers.remove(&session_id);
        ctx.sessions.remove(&session_id);
        ctx.execution_commands.remove(&session_id);
    }
}

/// The caller [`reverify_subscriptions`] checks each subscription against.
async fn subscription_caller(
    state: &AcpTransportState,
    ctx: &AcpSessionContext,
) -> ServerResult<(
    ah_local_db::TeamContext,
    crate::middleware::tenant::AuthenticatedTenantPrincipal,
    crate::middleware::tenant::RequestPrincipal,
)> {
    let claims = authenticated_acp_claims(ctx)?;
    let (team_ctx, principal) = resolve_acp_caller(state, claims).await?;
    Ok((
        team_ctx,
        principal,
        crate::middleware::tenant::RequestPrincipal(Some(claims.clone())),
    ))
}

async fn subscribe_session(ctx: &mut AcpSessionContext, app_state: &AppState, session_id: &str) {
    if !ctx.receivers.contains_key(session_id) {
        if let Some(receiver) = app_state.session_store.subscribe_session_events(session_id).await {
            ctx.receivers.insert(session_id.to_string(), receiver);
        }
    }
    if !ctx.pty_receivers.contains_key(session_id) {
        if let Some(controller) = &app_state.task_controller {
            if let Ok((backlog, rx)) = controller.subscribe_pty(session_id).await {
                for msg in backlog {
                    let notif = session_update_from_json(&terminal_to_params(session_id, &msg));
                    let _ = send_session_notification(notif, &ctx.notifier).await;
                }
                ctx.pty_receivers.insert(session_id.to_string(), rx);
            }
        }
    }
}

async fn subscribe_session_stdio(
    ctx: &mut AcpSessionContext,
    app_state: &AppState,
    session_id: &str,
) {
    if !ctx.receivers.contains_key(session_id) {
        if let Some(receiver) = app_state.session_store.subscribe_session_events(session_id).await {
            ctx.receivers.insert(session_id.to_string(), receiver);
        }
    }
    if !ctx.pty_receivers.contains_key(session_id) {
        if let Some(controller) = &app_state.task_controller {
            if let Ok((backlog, rx)) = controller.subscribe_pty(session_id).await {
                for msg in backlog {
                    let notif = session_update_from_json(&terminal_to_params(session_id, &msg));
                    let _ = send_session_notification(notif, &ctx.notifier).await;
                }
                ctx.pty_receivers.insert(session_id.to_string(), rx);
            }
        }
    }
}

async fn seed_history(
    app_state: &AppState,
    session_id: &str,
    notifier: &Notifier,
) -> Result<(), ()> {
    if let Ok(events) = app_state.session_store.get_session_events(session_id).await {
        for event in events {
            let notif = session_event_to_notification(session_id, &event);
            send_session_notification(notif, notifier).await?;
        }
    }
    Ok(())
}

async fn seed_history_stdio(
    app_state: &AppState,
    session_id: &str,
    notifier: &Notifier,
) -> Result<(), ()> {
    if let Ok(events) = app_state.session_store.get_session_events(session_id).await {
        for event in events {
            let notif = session_event_to_notification(session_id, &event);
            send_session_notification(notif, notifier).await?;
        }
    }
    Ok(())
}

fn session_to_json(session: &Session) -> Value {
    let read_only = matches!(session.status, SessionStatus::Paused);
    json!({
        "id": session.id,
        "tenantId": session.org_id,
        "projectId": session.project_id,
        "status": session.status.to_string(),
        "prompt": session.task.prompt,
        "workspace": session.workspace.mount_path,
        "workspaceReadOnly": read_only,
        "snapshotProvider": session.workspace.snapshot_provider,
        "agent": session.agent.display_name.clone().unwrap_or_else(|| session.agent.model.clone()),
        "links": {
            "events": session.links.events,
            "logs": session.links.logs
        }
    })
}

async fn flush_session_events(
    ctx: &mut AcpSessionContext,
    notifier: &Notifier,
    app_state: &AppState,
) -> bool {
    let mut sent = false;
    let mut dead_sessions = Vec::new();
    let ids: Vec<String> = ctx.receivers.keys().cloned().collect();
    let mut buffered: Vec<(String, SessionEvent)> = Vec::new();

    for session_id in &ids {
        if let Some(receiver) = ctx.receivers.get_mut(session_id) {
            loop {
                match receiver.try_recv() {
                    Ok(event) => buffered.push((session_id.clone(), event)),
                    Err(tokio::sync::broadcast::error::TryRecvError::Empty) => break,
                    Err(tokio::sync::broadcast::error::TryRecvError::Closed) => {
                        dead_sessions.push(session_id.clone());
                        break;
                    }
                    Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => break,
                }
            }
        }
    }

    for (session_id, event) in buffered {
        cache_execution_command(&mut ctx.execution_commands, &session_id, &event);
        let update = session_event_to_notification(&session_id, &event);
        if send_session_notification(update, notifier).await.is_err() {
            dead_sessions.push(session_id.clone());
        } else {
            sent = true;
        }

        // Proactively tell clients to launch follower terminals when a tool starts.
        if let SessionEvent::ToolUse(ev) = &event {
            if ev.status == SessionToolStatus::Started {
                if let Some(cmd) = tool_event_command(&ev.tool_name, &ev.tool_args) {
                    let exec_id = String::from_utf8_lossy(&ev.tool_execution_id).to_string();
                    let session_socket = session_socket_path_for(app_state, &session_id).await;
                    let follow_cmd =
                        follower_command(&exec_id, &session_id, &cmd, session_socket.as_deref());
                    let follow_update = terminal_follow_params(
                        &session_id,
                        &exec_id,
                        &follow_cmd,
                        session_socket.as_deref(),
                    );
                    let _ = send_session_notification(
                        session_update_from_json(&follow_update),
                        notifier,
                    )
                    .await;
                }
            }
        }
    }

    for session_id in dead_sessions {
        ctx.receivers.remove(&session_id);
    }

    sent
}

async fn flush_session_events_stdio(
    ctx: &mut AcpSessionContext,
    notifier: &Notifier,
    app_state: &AppState,
) -> bool {
    let mut sent = false;
    let mut dead_sessions = Vec::new();
    let ids: Vec<String> = ctx.receivers.keys().cloned().collect();
    let mut buffered: Vec<(String, SessionEvent)> = Vec::new();

    for session_id in &ids {
        if let Some(receiver) = ctx.receivers.get_mut(session_id) {
            loop {
                match receiver.try_recv() {
                    Ok(event) => buffered.push((session_id.clone(), event)),
                    Err(tokio::sync::broadcast::error::TryRecvError::Empty) => break,
                    Err(tokio::sync::broadcast::error::TryRecvError::Closed) => {
                        dead_sessions.push(session_id.clone());
                        break;
                    }
                    Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => break,
                }
            }
        }
    }

    for (session_id, event) in buffered {
        cache_execution_command(&mut ctx.execution_commands, &session_id, &event);
        let update = session_event_to_notification(&session_id, &event);
        if send_session_notification(update, notifier).await.is_err() {
            dead_sessions.push(session_id.clone());
        } else {
            sent = true;
        }

        if let SessionEvent::ToolUse(ev) = &event {
            if ev.status == SessionToolStatus::Started {
                if let Some(cmd) = tool_event_command(&ev.tool_name, &ev.tool_args) {
                    let exec_id = String::from_utf8_lossy(&ev.tool_execution_id).to_string();
                    let session_socket = session_socket_path_for(app_state, &session_id).await;
                    let follow_cmd =
                        follower_command(&exec_id, &session_id, &cmd, session_socket.as_deref());
                    let follow_update = terminal_follow_params(
                        &session_id,
                        &exec_id,
                        &follow_cmd,
                        session_socket.as_deref(),
                    );
                    let _ = send_session_notification(
                        session_update_from_json(&follow_update),
                        notifier,
                    )
                    .await;
                }
            }
        }
    }

    for session_id in dead_sessions {
        ctx.receivers.remove(&session_id);
    }

    sent
}

async fn flush_pty_events(ctx: &mut AcpSessionContext, notifier: &Notifier) -> bool {
    let mut sent = false;
    let mut dead = Vec::new();

    for (session_id, rx) in ctx.pty_receivers.iter_mut() {
        loop {
            match rx.try_recv() {
                Ok(msg) => {
                    let update = session_update_from_json(&terminal_to_params(session_id, &msg));
                    if send_session_notification(update, notifier).await.is_err() {
                        dead.push(session_id.clone());
                        break;
                    }
                    sent = true;
                }
                Err(tokio::sync::broadcast::error::TryRecvError::Empty) => break,
                Err(tokio::sync::broadcast::error::TryRecvError::Lagged(skipped)) => {
                    tracing::warn!(
                        session_id = %session_id,
                        skipped,
                        "Dropping lagging ACP PTY subscriber"
                    );
                    dead.push(session_id.clone());
                    break;
                }
                Err(tokio::sync::broadcast::error::TryRecvError::Closed) => {
                    dead.push(session_id.clone());
                    break;
                }
            }
        }
    }

    for id in dead {
        ctx.pty_receivers.remove(&id);
    }

    sent
}

async fn flush_pty_events_stdio(ctx: &mut AcpSessionContext, notifier: &Notifier) -> bool {
    let mut sent = false;
    let mut dead = Vec::new();

    for (session_id, rx) in ctx.pty_receivers.iter_mut() {
        loop {
            match rx.try_recv() {
                Ok(msg) => {
                    let update = session_update_from_json(&terminal_to_params(session_id, &msg));
                    if send_session_notification(update, notifier).await.is_err() {
                        dead.push(session_id.clone());
                        break;
                    }
                    sent = true;
                }
                Err(tokio::sync::broadcast::error::TryRecvError::Empty) => break,
                Err(tokio::sync::broadcast::error::TryRecvError::Lagged(skipped)) => {
                    tracing::warn!(
                        session_id = %session_id,
                        skipped,
                        "Dropping lagging stdio PTY subscriber"
                    );
                    dead.push(session_id.clone());
                    break;
                }
                Err(tokio::sync::broadcast::error::TryRecvError::Closed) => {
                    dead.push(session_id.clone());
                    break;
                }
            }
        }
    }

    for id in dead {
        ctx.pty_receivers.remove(&id);
    }

    sent
}

fn cache_execution_command(
    commands: &mut HashMap<String, HashMap<String, String>>,
    session_id: &str,
    event: &SessionEvent,
) {
    match event {
        SessionEvent::ToolUse(ev) => {
            if let Some(cmd) = tool_event_command(&ev.tool_name, &ev.tool_args) {
                commands.entry(session_id.to_string()).or_default().insert(
                    String::from_utf8_lossy(&ev.tool_execution_id).to_string(),
                    cmd,
                );
            }
        }
        SessionEvent::ToolResult(ev) => {
            if let Some(cmd) = tool_event_command(&ev.tool_name, &[]) {
                commands.entry(session_id.to_string()).or_default().insert(
                    String::from_utf8_lossy(&ev.tool_execution_id).to_string(),
                    cmd,
                );
            }
        }
        _ => {}
    }
}

fn should_fanout_terminal_message(msg: &TaskManagerMessage) -> bool {
    match msg {
        TaskManagerMessage::PtyData(_)
        | TaskManagerMessage::PtyResize(_)
        | TaskManagerMessage::CommandChunk(_)
        | TaskManagerMessage::Signal(_)
        | TaskManagerMessage::ExitStatus(_) => true,
        TaskManagerMessage::PassthroughPing(_) | TaskManagerMessage::PassthroughPong(_) => {
            // Session-socket latency probes are internal to predictive echo and
            // are not user-visible ACP terminal events.
            false
        }
        TaskManagerMessage::SessionEvent(_)
        | TaskManagerMessage::InjectInput(_)
        | TaskManagerMessage::PtyExit(_)
        | TaskManagerMessage::SessionFileEvent(_)
        | TaskManagerMessage::RegisterSession(_)
        | TaskManagerMessage::RegisterRunner(_)
        | TaskManagerMessage::SessionEventSeq(_)
        | TaskManagerMessage::SendPrompt(_)
        | TaskManagerMessage::DeliverQuestionAnswer(_)
        | TaskManagerMessage::DeliverManagerQuestionAnswer(_)
        | TaskManagerMessage::BacklogFloor(_)
        | TaskManagerMessage::RegisterPromptSubscriber(_)
        | TaskManagerMessage::SendPromptOperation(_)
        | TaskManagerMessage::PromptDeliveryAck(_)
        | TaskManagerMessage::PromptSubscriberReady(_)
        | TaskManagerMessage::TerminalStatusPublished(_)
        | TaskManagerMessage::ProducerDrained(_)
        | TaskManagerMessage::RegisterRecorderControl(_)
        | TaskManagerMessage::RecorderControlVerdict(_)
        | TaskManagerMessage::ScreenBacklogRequest(_)
        | TaskManagerMessage::PrepareUpgrade(_)
        | TaskManagerMessage::RunnerReplacing(_)
        | TaskManagerMessage::UpgradePrepared(_)
        | TaskManagerMessage::RunnerReplacingAborted(_)
        | TaskManagerMessage::PtyExitSignal(_)
        | TaskManagerMessage::SessionControlAckRequest(_)
        | TaskManagerMessage::SessionControlAck(_)
        | TaskManagerMessage::RegisterNativeWatchSubscriber(_)
        | TaskManagerMessage::NativeWatchVerdict(_)
        | TaskManagerMessage::NativeFilesChanged(_)
        | TaskManagerMessage::EventsAcknowledged(_)
        | TaskManagerMessage::InterruptTurn(_)
        | TaskManagerMessage::RegisterTurnControl(_)
        | TaskManagerMessage::GateDecision(_) => false,
    }
}

fn terminal_to_params(session_id: &str, msg: &TaskManagerMessage) -> Value {
    match msg {
        TaskManagerMessage::PtyData(bytes) => json!({
            "sessionId": session_id,
            "event": {
                "type": "terminal",
                "encoding": "base64",
                "data": B64.encode(bytes),
                "stream": "stdout",
                "timestamp": chrono::Utc::now().timestamp_millis(),
            }
        }),
        TaskManagerMessage::PtyResize((cols, rows)) => json!({
            "sessionId": session_id,
            "event": {
                "type": "terminal_resize",
                "cols": cols,
                "rows": rows,
                "timestamp": chrono::Utc::now().timestamp_millis(),
            }
        }),
        TaskManagerMessage::CommandChunk(chunk) => json!({
            "sessionId": session_id,
            "event": {
                "type": "terminal",
                "encoding": "base64",
                "executionId": String::from_utf8_lossy(&chunk.execution_id),
                "stream": if chunk.stream == 1 { "stderr" } else { "stdout" },
                "data": B64.encode(&chunk.data),
                "timestamp": chrono::Utc::now().timestamp_millis(),
            }
        }),
        TaskManagerMessage::Signal(_) | TaskManagerMessage::ExitStatus(_) => json!({}),
        TaskManagerMessage::PassthroughPing(_) | TaskManagerMessage::PassthroughPong(_) => {
            // Predictive-echo latency probes intentionally do not surface as
            // ACP terminal events.
            json!({})
        }
        TaskManagerMessage::SessionEvent(_)
        | TaskManagerMessage::InjectInput(_)
        | TaskManagerMessage::PtyExit(_)
        | TaskManagerMessage::SessionFileEvent(_)
        | TaskManagerMessage::RegisterSession(_)
        | TaskManagerMessage::RegisterRunner(_)
        | TaskManagerMessage::SessionEventSeq(_)
        | TaskManagerMessage::SendPrompt(_)
        | TaskManagerMessage::DeliverQuestionAnswer(_)
        | TaskManagerMessage::DeliverManagerQuestionAnswer(_)
        | TaskManagerMessage::BacklogFloor(_)
        | TaskManagerMessage::RegisterPromptSubscriber(_)
        | TaskManagerMessage::SendPromptOperation(_)
        | TaskManagerMessage::PromptDeliveryAck(_)
        | TaskManagerMessage::PromptSubscriberReady(_)
        | TaskManagerMessage::TerminalStatusPublished(_)
        | TaskManagerMessage::ProducerDrained(_)
        | TaskManagerMessage::RegisterRecorderControl(_)
        | TaskManagerMessage::RecorderControlVerdict(_)
        | TaskManagerMessage::ScreenBacklogRequest(_)
        | TaskManagerMessage::PrepareUpgrade(_)
        | TaskManagerMessage::RunnerReplacing(_)
        | TaskManagerMessage::UpgradePrepared(_)
        | TaskManagerMessage::RunnerReplacingAborted(_)
        | TaskManagerMessage::PtyExitSignal(_)
        | TaskManagerMessage::SessionControlAckRequest(_)
        | TaskManagerMessage::SessionControlAck(_)
        | TaskManagerMessage::RegisterNativeWatchSubscriber(_)
        | TaskManagerMessage::NativeWatchVerdict(_)
        | TaskManagerMessage::NativeFilesChanged(_)
        | TaskManagerMessage::EventsAcknowledged(_)
        | TaskManagerMessage::InterruptTurn(_)
        | TaskManagerMessage::RegisterTurnControl(_)
        | TaskManagerMessage::GateDecision(_) => json!({}),
    }
}

async fn fanout_terminal_update_ws(
    sender: &Arc<Mutex<SplitSink<WebSocket, WsMessage>>>,
    notifier: &Notifier,
    params: Value,
) {
    let _ = send_raw_session_update_ws(sender, params.clone()).await;
    let notif = session_update_from_json(&params);
    let _ = send_session_notification(notif, notifier).await;
}

async fn fanout_terminal_update_stdio(writer: &AnyWriter, notifier: &Notifier, params: Value) {
    let _ = send_raw_session_update(writer, params.clone()).await;
    let notif = session_update_from_json(&params);
    let _ = send_session_notification(notif, notifier).await;
}

fn terminal_follow_params(
    session_id: &str,
    execution_id: &str,
    command: &str,
    session_socket: Option<&str>,
) -> Value {
    let mut event = json!({
        "type": "terminal_follow",
        "executionId": execution_id,
        "command": command,
        "timestamp": chrono::Utc::now().timestamp_millis(),
    });

    if let Some(sock) = session_socket {
        event
            .as_object_mut()
            .map(|obj| obj.insert("sessionSocket".to_string(), json!(sock)));
    }

    json!({
        "sessionId": session_id,
        "event": event
    })
}

fn terminal_detach_params(session_id: &str, execution_id: &str) -> Value {
    json!({
        "sessionId": session_id,
        "event": {
            "type": "terminal_detach",
            "executionId": execution_id,
            "timestamp": chrono::Utc::now().timestamp_millis(),
        }
    })
}

fn session_update_from_json(params: &Value) -> SessionNotification {
    value_to_session_notification(params).unwrap_or_else(|| SessionNotification {
        session_id: SessionId(
            params.get("sessionId").and_then(|v| v.as_str()).unwrap_or_default().into(),
        ),
        update: SessionUpdate::AgentMessageChunk {
            content: ContentBlock::Text(TextContent {
                annotations: None,
                text: params.to_string(),
                meta: None,
            }),
        },
        meta: params.get("event").cloned(),
    })
}

async fn send_json(
    sender: &Arc<Mutex<SplitSink<WebSocket, WsMessage>>>,
    payload: Value,
) -> Result<(), ()> {
    let text = serde_json::to_string(&payload).map_err(|_| ())?;
    let mut guard = sender.lock().await;
    guard.send(WsMessage::Text(text)).await.map_err(|_| ())
}

async fn send_raw_session_update_ws(
    sender: &Arc<Mutex<SplitSink<WebSocket, WsMessage>>>,
    params: Value,
) -> Result<(), ()> {
    send_json(
        sender,
        json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": params,
        }),
    )
    .await
}

async fn send_outgoing(
    driver: &Arc<Mutex<ValueDispatcher<HarborAgentSide, OutgoingSide>>>,
    sender: &Arc<Mutex<SplitSink<WebSocket, WsMessage>>>,
    message: &OutgoingMessage<HarborAgentSide, OutgoingSide>,
) -> Result<(), ()> {
    let payload = {
        let dispatcher = driver.lock().await;
        dispatcher.outgoing_to_value(message).map_err(|_| ())?
    };
    send_json(sender, payload).await
}

async fn send_session_notification(
    notification: SessionNotification,
    notifier: &Notifier,
) -> Result<(), ()> {
    notifier.push_raw(notification_envelope(&notification));
    notifier
        .notify(
            "sessionUpdate",
            Some(AgentNotification::SessionNotification(notification)),
        )
        .await
}

async fn send_json_lines<W>(writer: &Arc<Mutex<W>>, payload: Value) -> Result<(), ()>
where
    W: AsyncWrite + Unpin + Send,
{
    let mut guard = writer.lock().await;
    let mut buf = serde_json::to_vec(&payload).map_err(|_| ())?;
    buf.push(b'\n');
    guard.write_all(&buf).await.map_err(|_| ())?;
    guard.flush().await.map_err(|_| ())
}

async fn send_raw_session_update<W>(writer: &Arc<Mutex<W>>, params: Value) -> Result<(), ()>
where
    W: AsyncWrite + Unpin + Send,
{
    send_json_lines(
        writer,
        json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": params,
        }),
    )
    .await
}

async fn send_outgoing_lines<W>(
    driver: &Arc<Mutex<ValueDispatcher<HarborAgentSide, OutgoingSide>>>,
    writer: &Arc<Mutex<W>>,
    message: &OutgoingMessage<HarborAgentSide, OutgoingSide>,
) -> Result<(), ()>
where
    W: AsyncWrite + Unpin + Send,
{
    let payload = {
        let dispatcher = driver.lock().await;
        dispatcher.outgoing_to_value(message).map_err(|_| ())?
    };
    send_json_lines(writer, payload).await
}

async fn current_context_chars(
    app_state: &AppState,
    session_id: &str,
    session: &Session,
) -> ServerResult<usize> {
    crate::session_delivery::current_context_chars(&app_state.session_store, session_id, session)
        .await
}

fn translate_create_request(params: Value) -> ServerResult<CreateTaskRequest> {
    let meta = params.get("_meta").cloned().unwrap_or(Value::Null);

    // Prompt/agent live at the root; accept _meta as a backwards-compatible fallback
    // but prefer the top-level fields to avoid duplication.
    let prompt = params
        .get("prompt")
        .or_else(|| meta.get("prompt"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    if prompt.trim().is_empty() {
        return Err(ServerError::BadRequest(
            "prompt is required for session/new".into(),
        ));
    }
    if prompt.chars().count() > MAX_CONTEXT_CHARS {
        return Err(ServerError::BadRequest(format!(
            "prompt exceeds max length of {} characters",
            MAX_CONTEXT_CHARS
        )));
    }
    // This route starts its agent without the request's sandbox settings, so a
    // hidden or an overlaid place among them is refused by the rule the other
    // ways in use.
    let places = |key: &str| -> Vec<String> {
        let text = |v: &Value| v.as_str().map_or_else(|| v.to_string(), str::to_string);
        match meta.pointer(&format!("/sandbox/{key}")) {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(entries)) => entries.iter().map(text).collect(),
            Some(other) => vec![text(other)],
        }
    };
    if let Some((_, why)) = ah_config_types::sandbox::path_lists_refusal(
        ah_config_types::sandbox::PathListLauncher::Neither("a session made with session/new"),
        &places("blacklist-paths"),
        &places("overlay-paths"),
    ) {
        return Err(ServerError::BadRequest(why));
    }
    // Nor does it hand on the name of a profile.
    if let Some(why) = ah_core::agent_executor::acp_sandbox_profile_refusal(&params) {
        return Err(ServerError::BadRequest(why));
    }
    let agent_model = params
        .get("agent")
        .or_else(|| meta.get("agent"))
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| "default".to_string());

    // Harbor-specific session options live under _meta; keep root fallback for
    // backwards compatibility during the migration.
    let repo_url = meta
        .get("repoUrl")
        .or_else(|| params.get("repoUrl"))
        .and_then(|v| v.as_str())
        .and_then(|s| Url::parse(s).ok());
    let repo = RepoConfig {
        mode: if repo_url.is_some() {
            RepoMode::Git
        } else {
            RepoMode::None
        },
        url: repo_url,
        branch: meta
            .get("branch")
            .or_else(|| params.get("branch"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        commit: None,
    };

    let agent = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Claude,
            version: "latest".into(),
        },
        model: agent_model.clone(),
        count: 1,
        settings: std::collections::HashMap::new(),
        display_name: Some(agent_model),
        acp_stdio_launch_command: None,
        tier: None,
    };

    let runtime = RuntimeConfig {
        runtime_type: RuntimeType::Local,
        devcontainer_path: None,
        resources: None,
    };

    let labels = meta
        .get("labels")
        .or_else(|| params.get("labels"))
        .and_then(|v| v.as_object())
        .map(|map| {
            map.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        })
        .unwrap_or_default();

    Ok(CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: params.get("tenantId").and_then(|v| v.as_str()).map(|s| s.to_string()),
        project_id: params.get("projectId").and_then(|v| v.as_str()).map(|s| s.to_string()),
        prompt,
        repo,
        runtime,
        workspace: None,
        workspace_path: None,
        working_copy_mode: None,
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![agent],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: ah_rest_api_contract::OutputConfig::default(),
        task_executor: None, // Uses default (native for API)
        extensions: None,
        manager: None,
        labels,
        webhooks: Vec::new(),
        fleet: None, // ACP transport doesn't support fleet configuration yet
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        requires: Vec::new(),
        origin: None,
        sub_session_launch: None,
        priority: None,
        origin_front_end: None,
        allowed_tools: None,
        completion_criteria: None,
    })
}

/// Build the unstable SessionModelState block from the AgentCatalog, if available.
fn session_models_for_agent(app_state: &AppState, agent: &AgentChoice) -> Option<Value> {
    let metadata = app_state
        .agent_catalog
        .find_agent(&agent.agent.software, &agent.agent.version)?;

    let description = metadata.description.clone();
    let available = metadata
        .supported_models()
        .iter()
        .map(|model_id| {
            json!({
                "modelId": model_id,
                "name": model_id,
                "description": description,
            })
        })
        .collect::<Vec<_>>();

    let current = if available
        .iter()
        .any(|m| m.get("modelId").and_then(|v| v.as_str()) == Some(agent.model.as_str()))
    {
        agent.model.clone()
    } else {
        metadata.default_model.clone()
    };

    Some(json!({
        "availableModels": available,
        "currentModelId": current,
    }))
}

/// Client helper used by tests
pub async fn ws_echo(url: &str, message: Value) -> ServerResult<Value> {
    let (mut socket, _response) =
        tokio_tungstenite::connect_async(url).await.map_err(ServerError::from)?;
    socket
        .send(ClientMessage::Text(message.to_string()))
        .await
        .map_err(|e| ServerError::Internal(format!("send failed: {e}")))?;
    if let Some(msg) = socket.next().await {
        match msg {
            Ok(ClientMessage::Text(text)) => {
                let value: Value = serde_json::from_str(&text)
                    .map_err(|e| ServerError::Internal(format!("invalid json: {e}")))?;
                Ok(value)
            }
            other => Err(ServerError::Internal(format!(
                "unexpected frame: {other:?}"
            ))),
        }
    } else {
        Err(ServerError::Internal("no response".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_core::task_manager_wire::CommandChunkPayload;

    /// `session/resume` of a paused session that leaves a repository out is
    /// refused, and the session's record says nothing of a run: its status is
    /// as it was. Control: a session over the full selection is resumed.
    ///
    /// Falsifying mutation: removing the check from `resume_bound_session`.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_acp_resume_that_leaves_repositories_out_is_refused() {
        let state = crate::admission::left_out_tests::server_with_sessions().await;
        for (id, expected) in [
            ("narrowed", SessionStatus::Paused),
            ("whole", SessionStatus::Running),
        ] {
            let mut session = state
                .session_store
                .get_session(id)
                .await
                .expect("read it")
                .expect("the session");
            session.session.status = SessionStatus::Paused;
            state.session_store.update_session(id, &session).await.expect("pause it");
            let resumed = resume_bound_session(&state, id, session).await;
            if id == "narrowed" {
                assert!(
                    matches!(
                        &resumed,
                        Err(ServerError::AdmissionRefused { diagnostics })
                            if diagnostics[0].message.contains("would leave out gamma")
                    ),
                    "an ACP resume: not refused for leaving gamma out: {resumed:?}"
                );
            } else {
                resumed.expect("control: the full selection is resumed");
            }
            let status = state
                .session_store
                .get_session(id)
                .await
                .expect("read it")
                .expect("the session")
                .session
                .status;
            assert_eq!(status, expected, "{id}");
        }
    }

    /// A caller whose role only reads is refused before every session
    /// method of an open connection, so a role that changed while it was open,
    /// or a credential that came with `authenticate`, is judged as one shown
    /// when it opened. An operator's method goes on (the control).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_open_connection_judges_the_role_before_each_method() {
        let config = crate::config::ServerConfig {
            deployment_mode: crate::config::DeploymentMode::MultiTenant,
            jwt_secret: Some("acp-role-test-secret".to_string()),
            ..crate::config::ServerConfig::default()
        };
        let dependencies = crate::mock_dependencies::MockServerDependencies::new(config.clone())
            .await
            .expect("the server's dependencies");
        let state = AcpTransportState {
            auth: AuthConfig::from_server_config(&config),
            permits: Arc::new(Semaphore::new(1)),
            idle_timeout: Duration::from_secs(1),
            config: config.acp.clone(),
            app_state: dependencies.into_state(),
            hosted_request_pool: None,
        };
        let mut ctx = AcpSessionContext {
            authenticated: true,
            ..Default::default()
        };
        for (role, may) in [
            ("operator", true),
            ("viewer", false),
            ("billing_admin", false),
            ("operator", true),
        ] {
            ctx.auth_claims = Some(Claims {
                sub: "a-member".to_string(),
                exp: usize::try_from(chrono::Utc::now().timestamp() + 300).unwrap_or(0),
                iss: None,
                aud: None,
                org_id: Some("123e4567-e89b-12d3-a456-426614174000".to_string()),
                project_id: None,
                roles: vec![role.to_string()],
                active_team_id: None,
            });
            let judged = require_session_caller(&state, &ctx).await;
            assert_eq!(
                judged.is_ok(),
                may,
                "{role} on an open connection: {judged:?}"
            );
            if let Err(error) = judged {
                assert!(
                    error.to_string().contains(crate::read_only_roles::READ_ONLY_ROLE_REFUSAL),
                    "{role}: {error}"
                );
            }
        }
    }

    /// The gateway serves no Manager credential: a token carrying the Manager
    /// claim is refused, in the header and in the request alike; an ordinary
    /// token signed with the same secret is accepted (the negative control).
    ///
    /// Mutation: accept the token without reading its Manager claim and the
    /// Manager rows go red.
    #[test]
    #[serial_test::parallel(env)]
    fn the_gateway_refuses_a_manager_credential() {
        let secret = "acp-gateway-test-secret";
        let auth = AuthConfig {
            jwt_secret: Some(secret.to_string()),
            ..AuthConfig::default()
        };
        let config = crate::config::ServerConfig {
            jwt_secret: Some(secret.to_string()),
            ..crate::config::ServerConfig::default()
        };
        let manager = crate::manager_consent::mint_manager_jwt_with(
            &config,
            "owner",
            &ah_local_db::TenantContext::default(),
            "sess-manager",
            std::time::Duration::from_secs(300),
        )
        .expect("mint a Manager credential");
        let ordinary = jsonwebtoken::encode(
            &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256),
            &crate::auth::KeyBoundClaims {
                claims: Claims {
                    sub: "owner".to_string(),
                    exp: usize::try_from(chrono::Utc::now().timestamp() + 300).unwrap_or(0),
                    iss: None,
                    aud: None,
                    org_id: None,
                    project_id: None,
                    roles: vec!["owner".to_string()],
                    active_team_id: None,
                },
                api_key_name: None,
                api_key_binding: None,
                manager_session: None,
            },
            &jsonwebtoken::EncodingKey::from_secret(secret.as_bytes()),
        )
        .expect("encode an ordinary token");
        for (what, token, accepted) in [
            ("a Manager credential", &manager, false),
            ("an ordinary token", &ordinary, true),
        ] {
            let mut headers = HeaderMap::new();
            headers.insert(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse().expect("a header value"),
            );
            let none = AcpCredentials {
                api_key: None,
                bearer_token: None,
            };
            let by_header = authenticate(&auth, AcpAuthPolicy::InheritRestAuth, &none, &headers);
            assert_eq!(
                by_header.is_ok(),
                accepted,
                "{what} in the header: {by_header:?}"
            );
            let in_request = AcpCredentials {
                api_key: None,
                bearer_token: Some(token.clone()),
            };
            let by_request = authenticate(
                &auth,
                AcpAuthPolicy::InheritRestAuth,
                &in_request,
                &HeaderMap::new(),
            );
            assert_eq!(
                by_request.is_ok(),
                accepted,
                "{what} in the request: {by_request:?}"
            );
        }
    }

    /// Verifies terminal update serializes PTY data and resize events correctly.
    #[test]
    #[serial_test::parallel(env)]
    fn terminal_update_encodes_and_resizes() {
        let data = TaskManagerMessage::PtyData(b"hi".to_vec());
        let json = terminal_to_params("sess", &data);
        assert_eq!(
            json.pointer("/event/type").and_then(|v| v.as_str()),
            Some("terminal")
        );
        assert_eq!(
            json.pointer("/event/data").and_then(|v| v.as_str()),
            Some(B64.encode("hi").as_str())
        );

        let resize = TaskManagerMessage::PtyResize((120, 33));
        let json = terminal_to_params("sess", &resize);
        assert_eq!(
            json.pointer("/event/type").and_then(|v| v.as_str()),
            Some("terminal_resize")
        );
        assert_eq!(
            json.pointer("/event/cols").and_then(|v| v.as_u64()),
            Some(120)
        );
        assert_eq!(
            json.pointer("/event/rows").and_then(|v| v.as_u64()),
            Some(33)
        );

        let ping = TaskManagerMessage::PassthroughPing(7);
        assert!(!should_fanout_terminal_message(&ping));
        assert_eq!(terminal_to_params("sess", &ping), json!({}));

        let pong = TaskManagerMessage::PassthroughPong(7);
        assert!(!should_fanout_terminal_message(&pong));
        assert_eq!(terminal_to_params("sess", &pong), json!({}));
    }

    /// Verifies command extraction prefers tool_use args over name.
    #[test]
    #[serial_test::parallel(env)]
    fn command_from_tool_use_prefers_args() {
        let events = vec![SessionEvent::tool_use(
            "bash".into(),
            "npm test".into(),
            "exec-42".into(),
            SessionToolStatus::Started,
            1,
        )];
        let cmd = command_from_events(&events, "exec-42");
        assert_eq!(cmd.as_deref(), Some("npm test"));
    }

    /// Verifies command extraction falls back to tool name when args are empty.
    #[test]
    #[serial_test::parallel(env)]
    fn command_from_tool_use_falls_back_to_name() {
        let events = vec![SessionEvent::tool_use(
            "cargo fmt".into(),
            "".into(),
            "exec-99".into(),
            SessionToolStatus::Started,
            1,
        )];
        let cmd = command_from_events(&events, "exec-99");
        assert_eq!(cmd.as_deref(), Some("cargo fmt"));
    }

    /// Verifies sanitize_command rejects newlines and empty strings.
    #[test]
    #[serial_test::parallel(env)]
    fn sanitize_command_rejects_newlines_and_empty() {
        assert!(sanitize_command("echo hi").is_some());
        assert!(sanitize_command("   ").is_none());
        assert!(sanitize_command("evil\ncmd").is_none());
        assert!(sanitize_command("evil\rcmd").is_none());
    }

    /// Verifies status events map to AgentMessageChunk with status text.
    #[test]
    #[serial_test::parallel(env)]
    fn session_update_maps_status() {
        let params = json!({
            "sessionId": "sess",
            "event": { "type": "status", "status": "running" }
        });
        let notif = session_update_from_json(&params);
        assert_eq!(notif.session_id.0.as_ref(), "sess");
        match notif.update {
            SessionUpdate::AgentMessageChunk {
                content: ContentBlock::Text(t),
            } => {
                assert_eq!(t.text, "running")
            }
            _ => panic!("expected AgentMessageChunk for status"),
        }
        assert!(notif.meta.is_some());
    }

    /// Verifies log and thought events map to appropriate session update variants.
    #[test]
    #[serial_test::parallel(env)]
    fn session_update_maps_log_and_thought() {
        let log = session_update_from_json(&json!({
            "sessionId": "s1",
            "event": { "type": "log", "message": "hello" }
        }));
        match log.update {
            SessionUpdate::AgentMessageChunk {
                content: ContentBlock::Text(t),
            } => {
                assert_eq!(t.text, "hello")
            }
            _ => panic!("expected log to map to AgentMessageChunk"),
        }

        let thought = session_update_from_json(&json!({
            "sessionId": "s1",
            "event": { "type": "thought", "text": "reason" }
        }));
        match thought.update {
            SessionUpdate::AgentThoughtChunk {
                content: ContentBlock::Text(t),
            } => {
                assert_eq!(t.text, "reason")
            }
            _ => panic!("expected thought to map to AgentThoughtChunk"),
        }
    }

    /// Verifies tool_use and tool_result events map to ToolCall and ToolCallUpdate.
    #[test]
    #[serial_test::parallel(env)]
    fn session_update_maps_tool_calls() {
        let call = session_update_from_json(&json!({
            "sessionId": "s1",
            "event": {
                "type": "tool_use",
                "executionId": "exec-1",
                "toolName": "echo",
                "status": "running",
                "args": "\"hi\""
            }
        }));
        match call.update {
            SessionUpdate::ToolCall(call) => {
                assert_eq!(call.id.0.as_ref(), "exec-1");
                assert_eq!(call.title, "echo");
                assert_eq!(
                    call.status,
                    agent_client_protocol::ToolCallStatus::InProgress
                );
                assert_eq!(call.raw_input, Some(json!("\"hi\"")));
            }
            _ => panic!("expected ToolCall"),
        }

        let result = session_update_from_json(&json!({
            "sessionId": "s1",
            "event": {
                "type": "tool_result",
                "executionId": "exec-1",
                "status": "completed",
                "output": "{\"ok\":true}"
            }
        }));
        match result.update {
            SessionUpdate::ToolCallUpdate(update) => {
                assert_eq!(update.id.0.as_ref(), "exec-1");
                assert_eq!(
                    update.fields.status,
                    Some(agent_client_protocol::ToolCallStatus::Completed)
                );
                assert_eq!(update.fields.raw_output, Some(json!("{\"ok\":true}")));
            }
            _ => panic!("expected ToolCallUpdate"),
        }
    }

    /// Verifies terminal_follow events map to AgentMessageChunk.
    #[test]
    #[serial_test::parallel(env)]
    fn session_update_maps_terminal() {
        let follow = session_update_from_json(&json!({
            "sessionId": "s1",
            "event": { "type": "terminal_follow", "executionId": "exec" }
        }));
        match follow.update {
            SessionUpdate::AgentMessageChunk {
                content: ContentBlock::Text(t),
            } => {
                assert!(t.text.contains("terminal"))
            }
            _ => panic!("expected terminal follow to map to AgentMessageChunk"),
        }
    }

    /// Verifies notifier emits raw session/update JSON-RPC notifications.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn notifier_emits_raw_session_update() {
        let notifier = Notifier::new_threaded();
        let mut rx = notifier.subscribe().expect("subscription");

        let params = json!({
            "sessionId": "s1",
            "event": { "type": "terminal_follow", "executionId": "exec", "command": "cmd" }
        });

        let notif = session_update_from_json(&params);
        send_session_notification(notif, &notifier).await.unwrap();

        let payload = tokio::time::timeout(std::time::Duration::from_secs(1), rx.recv())
            .await
            .expect("payload")
            .expect("value");

        assert_eq!(
            payload.get("method").and_then(|v| v.as_str()),
            Some("session/update")
        );
        assert_eq!(
            payload.pointer("/params/_meta/type").and_then(|v| v.as_str()),
            Some("terminal_follow")
        );
    }

    /// Verifies CommandChunk serializes with stream and execution ID fields.
    #[test]
    #[serial_test::parallel(env)]
    fn command_chunk_serializes_stream_and_execution() {
        let chunk = TaskManagerMessage::CommandChunk(CommandChunkPayload {
            execution_id: b"exec-1".to_vec(),
            stream: 1,
            data: b"err".to_vec(),
        });
        let json = terminal_to_params("sess", &chunk);
        assert_eq!(
            json.pointer("/event/stream").and_then(|v| v.as_str()),
            Some("stderr")
        );
        assert_eq!(
            json.pointer("/event/executionId").and_then(|v| v.as_str()),
            Some("exec-1")
        );
        assert!(json.pointer("/event/data").and_then(|v| v.as_str()).is_some());
    }

    /// `session/new` starts its agent without the name of a sandbox profile, so
    /// a profile the server does not support is refused, naming it and saying
    /// that nothing was started. Controls: the two supported names, and none.
    #[test]
    #[serial_test::parallel(env)]
    fn a_session_new_under_an_unsupported_sandbox_profile_is_refused() {
        let request = |sandbox: Value| {
            translate_create_request(json!({ "prompt": "hi", "_meta": { "sandbox": sandbox } }))
        };
        let why = match request(json!({ "profile": "default-tight" })) {
            Err(ServerError::BadRequest(why)) => why,
            other => panic!("session/new under the profile default-tight: {other:?}"),
        };
        for needle in ["sandbox.profile \"default-tight\"", "nothing was started"] {
            assert!(why.contains(needle), "{needle:?} is missing: {why}");
        }
        for sandbox in [
            json!({ "profile": "local" }),
            json!({ "profile": "disabled" }),
            json!({ "profile": null }),
            json!({}),
        ] {
            let made = request(sandbox.clone());
            assert!(made.is_ok(), "{sandbox} was refused: {made:?}");
        }
    }
}
