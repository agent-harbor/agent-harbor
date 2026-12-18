// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Provider cloud and web sessions as ACP agents (CLD-AREQ20).
//!
//! Governing spec: `specs/3rd-Party-Agents/Claude-Code-Web.md`, sections
//! "Design: cloud sessions as an ACP agent (CLD-M13)" and "Design: WebUI
//! chat providers as ACP agents (CLD-M14)"; the ACP roles in
//! `specs/ACP.md` § "Provider sessions as ACP agents".
//!
//! An adapter process speaks the **agent** side of the
//! [Agent Client Protocol](https://agentclientprotocol.com/protocol/overview)
//! and drives a provider underneath. This crate holds the half that is the
//! same for every provider:
//!
//! * [`ProviderAgent`], the [`agent_client_protocol::Agent`] implementation:
//!   it decodes ACP requests, keeps one turn per session at a time, turns
//!   `session/cancel` into a per-turn signal, and maps [`ProviderError`] to
//!   JSON-RPC errors;
//! * [`ProviderBackend`], the trait a provider implements (`ah acp agent
//!   claude-web` and `ah acp agent chat` in `ah-cli`);
//! * [`Turn`], what a backend uses while it serves a request: it sends
//!   `session/update`s, asks `session/request_permission`, and observes the
//!   turn's cancellation;
//! * [`serve`], which runs the agent over a byte stream (stdio in
//!   production);
//! * [`claude_web`] and [`chat`], the pure mappings from a provider's events
//!   to ACP updates.
//!
//! Every provider call (HTTP, the browser automation host) is the backend's;
//! this crate makes none.

pub mod chat;
pub mod claude_web;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use agent_client_protocol::{AgentSideConnection, Client};
use agent_client_protocol_schema::{
    AgentCapabilities, AuthenticateRequest, AuthenticateResponse, CancelNotification, ContentBlock,
    EmbeddedResourceResource, Error, ExtRequest, ExtResponse, InitializeRequest,
    InitializeResponse, LoadSessionRequest, LoadSessionResponse, NewSessionRequest,
    NewSessionResponse, PermissionOption, PromptCapabilities, PromptRequest, PromptResponse,
    RequestPermissionOutcome, RequestPermissionRequest, SessionId, SessionNotification,
    SessionUpdate, StopReason, ToolCallUpdate,
};
use serde_json::{Value, json};
use tokio::sync::watch;

/// The `_meta` key every Agent Harbor extension lives under
/// (`specs/ACP.extensions.md` § Capability Advertisement).
pub const HARBOR_META_KEY: &str = "agent.harbor";

/// The JSON-RPC error code of a failure the provider reported (the
/// implementation-defined server-error range of JSON-RPC 2.0,
/// <https://www.jsonrpc.org/specification#error_object>). ACP's own codes
/// cover parameters (-32602), authentication (-32000) and unknown resources
/// (-32002); everything else is this one, with the stable code in `data`.
pub const PROVIDER_ERROR_CODE: i32 = -32050;

/// How an error is reported to the ACP client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    /// The request's parameters are refused (JSON-RPC -32602).
    InvalidParams,
    /// The provider login is missing or expired (ACP `auth_required`, -32000).
    AuthRequired,
    /// The session does not exist (ACP `resource_not_found`, -32002).
    NotFound,
    /// Anything else the provider or a gate refused ([`PROVIDER_ERROR_CODE`]).
    Provider,
}

/// A failure of a backend call. `code` is the stable code of the governing
/// spec (`no_preflight`, `login_expired`, `session_archived`, …), carried in
/// the JSON-RPC error's `data.code` so a client can branch on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderError {
    pub kind: ErrorKind,
    pub code: String,
    pub message: String,
    /// Structured detail for the client, sent as `data.details` (for a
    /// `login_required` attach: the CDP handoff a person signs in through).
    /// Boxed: a `Value` inline would make every `Result` of this error large.
    pub details: Option<Box<Value>>,
}

impl ProviderError {
    pub fn new(kind: ErrorKind, code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            kind,
            code: code.into(),
            message: message.into(),
            details: None,
        }
    }

    /// This error with structured `details` for the client.
    pub fn with_details(mut self, details: Value) -> Self {
        self.details = Some(Box::new(details));
        self
    }

    pub fn invalid(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(ErrorKind::InvalidParams, code, message)
    }

    pub fn provider(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Provider, code, message)
    }

    pub fn not_found(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(ErrorKind::NotFound, code, message)
    }
}

impl std::fmt::Display for ProviderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl From<ProviderError> for Error {
    fn from(e: ProviderError) -> Self {
        let code = match e.kind {
            ErrorKind::InvalidParams => -32602,
            ErrorKind::AuthRequired => -32000,
            ErrorKind::NotFound => -32002,
            ErrorKind::Provider => PROVIDER_ERROR_CODE,
        };
        let mut data = json!({"code": e.code, "message": e.message});
        if let Some(details) = e.details {
            data["details"] = *details;
        }
        Error {
            code,
            message: e.message.clone(),
            data: Some(data),
        }
    }
}

/// What `initialize` advertises for a provider.
#[derive(Debug, Clone)]
pub struct AgentDescription {
    /// The provider's name (`claude-web`, `chat:chatgpt`, …), advertised in
    /// `_meta["agent.harbor"].providerSession.provider`.
    pub provider: String,
    /// Whether `session/load` attaches to an existing provider session.
    pub load_session: bool,
}

/// `session/new`, as a backend sees it.
#[derive(Debug, Clone)]
pub struct NewSessionInput {
    /// The id an ACP server offered in `params._meta.sessionId`
    /// (`specs/ACP.md` § Session ids); a backend may adopt it.
    pub offered_id: Option<String>,
    pub cwd: PathBuf,
    /// `params._meta`, whole.
    pub meta: Option<Value>,
}

/// What `session/new` answers.
#[derive(Debug, Clone)]
pub struct CreatedSession {
    pub session_id: String,
    pub meta: Option<Value>,
}

/// `session/load`, as a backend sees it.
#[derive(Debug, Clone)]
pub struct LoadSessionInput {
    pub cwd: PathBuf,
    pub meta: Option<Value>,
}

/// How a turn ended.
#[derive(Debug, Clone, PartialEq)]
pub struct TurnEnd {
    pub stop_reason: StopReason,
    /// `PromptResponse._meta`.
    pub meta: Option<Value>,
}

impl TurnEnd {
    pub fn end_turn(meta: Option<Value>) -> Self {
        Self {
            stop_reason: StopReason::EndTurn,
            meta,
        }
    }

    pub fn cancelled() -> Self {
        Self {
            stop_reason: StopReason::Cancelled,
            meta: None,
        }
    }
}

/// The client operations a backend uses, behind a trait so the core can be
/// tested without a transport.
#[async_trait::async_trait(?Send)]
pub trait ClientPort {
    async fn session_notification(&self, notification: SessionNotification) -> Result<(), Error>;
    async fn request_permission(
        &self,
        request: RequestPermissionRequest,
    ) -> Result<RequestPermissionOutcome, Error>;
}

#[async_trait::async_trait(?Send)]
impl ClientPort for AgentSideConnection {
    async fn session_notification(&self, notification: SessionNotification) -> Result<(), Error> {
        Client::session_notification(self, notification).await
    }

    async fn request_permission(
        &self,
        request: RequestPermissionRequest,
    ) -> Result<RequestPermissionOutcome, Error> {
        Client::request_permission(self, request).await.map(|r| r.outcome)
    }
}

/// What a backend uses while it serves one request of one session.
pub struct Turn {
    session_id: SessionId,
    port: Option<Rc<dyn ClientPort>>,
    cancel: watch::Receiver<bool>,
}

impl Turn {
    /// A turn that sends to `port` and is cancelled when `cancel` turns true.
    pub fn new(
        session_id: &str,
        port: Option<Rc<dyn ClientPort>>,
        cancel: watch::Receiver<bool>,
    ) -> Self {
        Self {
            session_id: SessionId(session_id.into()),
            port,
            cancel,
        }
    }

    /// The ACP session id this turn serves.
    pub fn session_id(&self) -> &str {
        &self.session_id.0
    }

    /// Sends one `session/update`. A client that cannot be reached loses the
    /// update (logged): the provider session goes on regardless.
    pub async fn update(&self, update: SessionUpdate) {
        self.updater().update(update).await;
    }

    /// A handle that keeps sending this session's updates after the request
    /// this turn serves has returned: the live events of a session
    /// `session/load` attached to (`specs/Cloud-Session-Event-Capture.md`
    /// § Electron/CDP Attach & Live Observation Protocol). Not `Send`: it
    /// lives on the connection's local task set.
    pub fn updater(&self) -> SessionUpdater {
        SessionUpdater {
            session_id: self.session_id.clone(),
            port: self.port.clone(),
        }
    }

    /// Asks `session/request_permission` and waits for the answer, or for
    /// the turn's cancellation, whichever comes first (ACP: a client that
    /// cancels answers pending requests `cancelled`; an adapter does not
    /// wait for that answer to end the turn).
    pub async fn ask(
        &self,
        tool_call: ToolCallUpdate,
        options: Vec<PermissionOption>,
        meta: Option<Value>,
    ) -> Result<RequestPermissionOutcome, Error> {
        let Some(port) = &self.port else {
            return Err(Error::internal_error().with_data("no ACP client is attached"));
        };
        let request = RequestPermissionRequest {
            session_id: self.session_id.clone(),
            tool_call,
            options,
            meta,
        };
        let mut cancel = self.cancel.clone();
        tokio::select! {
            answer = port.request_permission(request) => answer,
            _ = wait_true(&mut cancel) => Ok(RequestPermissionOutcome::Cancelled),
        }
    }

    /// Whether `session/cancel` arrived for this turn.
    pub fn is_cancelled(&self) -> bool {
        *self.cancel.borrow()
    }

    /// Sleeps `duration`, or less when the turn is cancelled meanwhile; true
    /// when it was cancelled.
    pub async fn sleep(&self, duration: Duration) -> bool {
        let mut cancel = self.cancel.clone();
        tokio::select! {
            _ = tokio::time::sleep(duration) => self.is_cancelled(),
            _ = wait_true(&mut cancel) => true,
        }
    }
}

/// See [`Turn::updater`].
#[derive(Clone)]
pub struct SessionUpdater {
    session_id: SessionId,
    port: Option<Rc<dyn ClientPort>>,
}

impl SessionUpdater {
    /// The ACP session id the updates are for.
    pub fn session_id(&self) -> &str {
        &self.session_id.0
    }

    /// Sends one `session/update` (see [`Turn::update`]).
    pub async fn update(&self, update: SessionUpdate) {
        let Some(port) = &self.port else { return };
        let notification = SessionNotification {
            session_id: self.session_id.clone(),
            update,
            meta: None,
        };
        if let Err(error) = port.session_notification(notification).await {
            tracing::warn!(?error, session = %self.session_id.0, "session/update not delivered");
        }
    }
}

async fn wait_true(rx: &mut watch::Receiver<bool>) {
    loop {
        if *rx.borrow() {
            return;
        }
        if rx.changed().await.is_err() {
            // The sender is gone: the turn can no longer be cancelled.
            std::future::pending::<()>().await;
        }
    }
}

/// A provider wrapped as an ACP agent. Every method is called with the
/// session's ACP id; the core guarantees at most one [`ProviderBackend::prompt`]
/// per session at a time.
#[async_trait::async_trait(?Send)]
pub trait ProviderBackend {
    fn describe(&self) -> AgentDescription;

    async fn new_session(
        &self,
        input: NewSessionInput,
        turn: &Turn,
    ) -> Result<CreatedSession, ProviderError>;

    /// Attaches to an existing provider session and replays its history as
    /// updates before it returns (ACP `session/load`).
    async fn load_session(
        &self,
        session_id: &str,
        input: LoadSessionInput,
        turn: &Turn,
    ) -> Result<(), ProviderError> {
        let _ = (session_id, input, turn);
        Err(ProviderError::invalid(
            "load_unsupported",
            "this provider cannot attach to an existing session",
        ))
    }

    /// Sends `text` and follows the provider until its turn ends.
    async fn prompt(
        &self,
        session_id: &str,
        text: String,
        turn: &Turn,
    ) -> Result<TurnEnd, ProviderError>;

    /// `session/cancel` arrived for `session_id` while a turn runs. The core
    /// has already signalled the turn; this is where a backend asks the
    /// provider to stop.
    async fn cancel(&self, session_id: &str) {
        let _ = session_id;
    }

    /// An `_ah/*` extension method of this provider. `params` is the
    /// request's params.
    async fn ext_method(&self, method: &str, params: Value) -> Result<Value, ProviderError> {
        let _ = params;
        Err(ProviderError::invalid(
            "method_not_found",
            format!("{method} is not a method of this agent"),
        ))
    }
}

/// The ACP agent over a [`ProviderBackend`].
pub struct ProviderAgent<B: ProviderBackend> {
    backend: B,
    port: RefCell<Option<Rc<dyn ClientPort>>>,
    /// The cancellation sender of each session's running turn.
    turns: RefCell<HashMap<String, watch::Sender<bool>>>,
    /// Sessions this connection created or loaded.
    sessions: RefCell<HashSet<String>>,
}

impl<B: ProviderBackend> ProviderAgent<B> {
    pub fn new(backend: B) -> Self {
        Self {
            backend,
            port: RefCell::new(None),
            turns: RefCell::new(HashMap::new()),
            sessions: RefCell::new(HashSet::new()),
        }
    }

    /// The client the agent sends updates and permission requests to.
    pub fn attach(&self, port: Rc<dyn ClientPort>) {
        *self.port.borrow_mut() = Some(port);
    }

    pub fn backend(&self) -> &B {
        &self.backend
    }

    fn port(&self) -> Option<Rc<dyn ClientPort>> {
        self.port.borrow().clone()
    }

    /// A turn that is never cancelled (`session/new`, `session/load`).
    fn plain_turn(&self, session_id: &str) -> Turn {
        let (_tx, rx) = watch::channel(false);
        Turn::new(session_id, self.port(), rx)
    }
}

/// The prompt's text: text blocks, embedded text resources and resource
/// links (as their URI), joined by blank lines. Images, audio and binary
/// resources are refused: no provider surface this crate serves takes them
/// through the adapter.
pub fn prompt_text(blocks: &[ContentBlock]) -> Result<String, ProviderError> {
    let mut parts = Vec::new();
    for block in blocks {
        match block {
            ContentBlock::Text(text) => parts.push(text.text.clone()),
            ContentBlock::ResourceLink(link) => parts.push(link.uri.clone()),
            ContentBlock::Resource(resource) => match &resource.resource {
                EmbeddedResourceResource::TextResourceContents(text) => {
                    parts.push(text.text.clone());
                }
                EmbeddedResourceResource::BlobResourceContents(_) => {
                    return Err(ProviderError::invalid(
                        "unsupported_content",
                        "binary resources are not supported",
                    ));
                }
            },
            ContentBlock::Image(_) | ContentBlock::Audio(_) => {
                return Err(ProviderError::invalid(
                    "unsupported_content",
                    "images and audio are not supported",
                ));
            }
        }
    }
    let text = parts.join("\n\n");
    if text.trim().is_empty() {
        return Err(ProviderError::invalid("usage", "the prompt is empty"));
    }
    Ok(text)
}

#[async_trait::async_trait(?Send)]
impl<B: ProviderBackend> agent_client_protocol::Agent for ProviderAgent<B> {
    async fn initialize(&self, _args: InitializeRequest) -> Result<InitializeResponse, Error> {
        let description = self.backend.describe();
        Ok(InitializeResponse {
            protocol_version: agent_client_protocol_schema::VERSION,
            agent_capabilities: AgentCapabilities {
                load_session: description.load_session,
                prompt_capabilities: PromptCapabilities {
                    image: false,
                    audio: false,
                    embedded_context: true,
                    meta: None,
                },
                mcp_capabilities: Default::default(),
                meta: Some(json!({
                    HARBOR_META_KEY: {
                        "providerSession": {"version": 1, "provider": description.provider}
                    }
                })),
            },
            auth_methods: Vec::new(),
            meta: None,
        })
    }

    async fn authenticate(
        &self,
        _args: AuthenticateRequest,
    ) -> Result<AuthenticateResponse, Error> {
        // The provider logins are Agent Harbor's (the vault, the browser
        // profiles); ACP authentication has nothing to add.
        Ok(AuthenticateResponse::default())
    }

    async fn new_session(&self, args: NewSessionRequest) -> Result<NewSessionResponse, Error> {
        if !args.mcp_servers.is_empty() {
            tracing::info!(
                count = args.mcp_servers.len(),
                "provider sessions run remotely and cannot reach the client's MCP servers; ignored"
            );
        }
        let offered_id = args
            .meta
            .as_ref()
            .and_then(|m| m.get("sessionId"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let placeholder = offered_id.clone().unwrap_or_default();
        let turn = self.plain_turn(&placeholder);
        let created = self
            .backend
            .new_session(
                NewSessionInput {
                    offered_id,
                    cwd: args.cwd,
                    meta: args.meta,
                },
                &turn,
            )
            .await?;
        self.sessions.borrow_mut().insert(created.session_id.clone());
        Ok(NewSessionResponse {
            session_id: SessionId(created.session_id.as_str().into()),
            modes: None,
            models: None,
            meta: created.meta,
        })
    }

    async fn load_session(&self, args: LoadSessionRequest) -> Result<LoadSessionResponse, Error> {
        let id = args.session_id.0.to_string();
        let turn = self.plain_turn(&id);
        self.backend
            .load_session(
                &id,
                LoadSessionInput {
                    cwd: args.cwd,
                    meta: args.meta,
                },
                &turn,
            )
            .await?;
        self.sessions.borrow_mut().insert(id);
        Ok(LoadSessionResponse::default())
    }

    async fn prompt(&self, args: PromptRequest) -> Result<PromptResponse, Error> {
        let id = args.session_id.0.to_string();
        if !self.sessions.borrow().contains(&id) {
            return Err(ProviderError::not_found(
                "unknown_session",
                format!("session {id} was not created or loaded on this connection"),
            )
            .into());
        }
        let text = prompt_text(&args.prompt)?;
        let rx = {
            let mut turns = self.turns.borrow_mut();
            if turns.contains_key(&id) {
                return Err(ProviderError::invalid(
                    "turn_in_progress",
                    format!("session {id} already has a turn running"),
                )
                .into());
            }
            let (tx, rx) = watch::channel(false);
            turns.insert(id.clone(), tx);
            rx
        };
        let turn = Turn::new(&id, self.port(), rx);
        let result = self.backend.prompt(&id, text, &turn).await;
        self.turns.borrow_mut().remove(&id);
        let end = result?;
        Ok(PromptResponse {
            stop_reason: end.stop_reason,
            meta: end.meta,
        })
    }

    async fn cancel(&self, args: CancelNotification) -> Result<(), Error> {
        let id = args.session_id.0.to_string();
        let running = match self.turns.borrow().get(&id) {
            Some(tx) => {
                let _ = tx.send(true);
                true
            }
            None => false,
        };
        if running {
            self.backend.cancel(&id).await;
        }
        Ok(())
    }

    async fn ext_method(&self, args: ExtRequest) -> Result<ExtResponse, Error> {
        let params: Value = serde_json::from_str(args.params.get())
            .map_err(|e| Error::invalid_params().with_data(e.to_string()))?;
        let method = args.method.trim_start_matches('_').to_owned();
        let answer = self.backend.ext_method(&format!("_{method}"), params).await?;
        serde_json::value::to_raw_value(&answer)
            .map(Into::into)
            .map_err(|e| Error::internal_error().with_data(e.to_string()))
    }
}

/// Runs `backend` as an ACP agent over `incoming`/`outgoing` (stdin and
/// stdout in production) until the client closes its end. Must run inside a
/// [`tokio::task::LocalSet`]: the SDK spawns its handlers locally.
pub async fn serve<B, R, W>(backend: B, outgoing: W, incoming: R) -> Result<(), String>
where
    B: ProviderBackend + 'static,
    R: futures::io::AsyncRead + Unpin + 'static,
    W: futures::io::AsyncWrite + Unpin + 'static,
{
    let agent = Rc::new(ProviderAgent::new(backend));
    let (conn, io) = AgentSideConnection::new(agent.clone(), outgoing, incoming, |fut| {
        tokio::task::spawn_local(fut);
    });
    agent.attach(Rc::new(conn));
    io.await.map_err(|e| e.to_string())
}

/// Runs `backend` on this process's stdin and stdout. Stdout carries ACP
/// JSON-RPC only; the caller logs to a file.
pub async fn serve_stdio<B: ProviderBackend + 'static>(backend: B) -> Result<(), String> {
    use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};
    let local = tokio::task::LocalSet::new();
    local
        .run_until(serve(
            backend,
            tokio::io::stdout().compat_write(),
            tokio::io::stdin().compat(),
        ))
        .await
}

/// `_meta` of `{"agent.harbor": {<key>: <value>}}`.
pub fn harbor_meta(key: &str, value: Value) -> Value {
    json!({ HARBOR_META_KEY: { key: value } })
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_client_protocol_schema::{ImageContent, TextContent};

    fn text(t: &str) -> ContentBlock {
        ContentBlock::Text(TextContent {
            annotations: None,
            text: t.to_owned(),
            meta: None,
        })
    }

    #[test]
    fn prompt_text_joins_text_and_refuses_images() {
        assert_eq!(prompt_text(&[text("a"), text("b")]).unwrap(), "a\n\nb");
        assert_eq!(prompt_text(&[text("  ")]).unwrap_err().code, "usage");
        let image = ContentBlock::Image(ImageContent {
            annotations: None,
            data: String::new(),
            mime_type: "image/png".into(),
            uri: None,
            meta: None,
        });
        assert_eq!(
            prompt_text(&[text("a"), image]).unwrap_err().code,
            "unsupported_content"
        );
    }

    #[test]
    fn provider_errors_carry_their_stable_code() {
        let error: Error = ProviderError::invalid("no_preflight", "no preflight").into();
        assert_eq!(error.code, -32602);
        assert_eq!(error.data.unwrap()["code"], "no_preflight");
        let error: Error = ProviderError::new(ErrorKind::AuthRequired, "login_expired", "x").into();
        assert_eq!(error.code, -32000);
        assert!(error.data.unwrap().get("details").is_none());
        let error: Error = ProviderError::new(ErrorKind::AuthRequired, "login_required", "x")
            .with_details(json!({"handoff": {"kind": "cdp"}}))
            .into();
        assert_eq!(error.data.unwrap()["details"]["handoff"]["kind"], "cdp");
    }
}
