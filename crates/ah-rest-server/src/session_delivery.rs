// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Lifecycle **M1** — REST-side wiring of the unified
//! [`Session::deliver`](ah_running_agent::Session::deliver) entry point.
//!
//! `Session::deliver` (in `ah-running-agent`) decides whether to push to a live
//! process or to resume a dormant one, and persists every delivered message to
//! a durable inbox first so it is never lost. This module supplies the three
//! seams that abstraction needs, backed by the REST server's real components:
//!
//! 1. [`LiveAgentBridge`] — a [`RunningAgent`] whose `send_input(Prompt)` is
//!    forwarded to the existing live-delivery path
//!    ([`TaskController::inject_message`], i.e. the recorder socket). Its
//!    `is_running()` reflects the session's authoritative persisted liveness so
//!    `Session::deliver` routes correctly without probing a process directly.
//! 2. [`RestSessionInbox`] — the durable inbox: it captures each delivered
//!    message synchronously (so capture-before-route holds) and the dispatch
//!    helper then flushes the captures to the session's durable recorded
//!    history via [`SessionStore::add_session_event`]. This is what guarantees a
//!    message survives process death even on the live path.
//! 3. [`RestSessionResumer`] — the M1 "trigger resume" hook: it marks the
//!    session `Running` (so the executor/dispatcher picks it up), drains the
//!    inbox into the durable history, and returns a [`LiveAgentBridge`] that the
//!    `Session` adopts.
//!
//! # M1 / M2 boundary
//!
//! M1 implements deliver-routing + durable-inbox persistence + the trigger to
//! leave `Dormant`. The *production* resume continuation — wiring
//! `SessionForker` + `AgentExecutor::import_session` + per-agent
//! `--resume`/`--session` flags, snapshot restore, and the history-continuity
//! guarantee — is **M2**. [`RestSessionResumer`] therefore moves the persisted
//! status to `Running` and persists the queued messages into the canonical
//! history (so a resumed/forked process consumes them), but does **not** itself
//! spawn the per-agent forked process; that is the seam M2 fills.

use std::sync::{Arc, Mutex};

use ah_rest_api_contract::{SessionEvent, SessionLogLevel, SessionStatus};
use ah_running_agent::{
    AgentCapabilities, AgentInput, RunningAgent, RunningAgentError, RunningAgentResult, Session,
    SessionDeliverer, SessionDeliveryOutcome, SessionInbox, SessionResumer, SharedRunningAgent,
};
use async_trait::async_trait;
use tokio::sync::broadcast;

use crate::dependencies::TaskController;
use crate::error::{ServerError, ServerResult};
use crate::models::SessionStore;

/// A [`RunningAgent`] that bridges `Session::deliver`'s live-push path to the
/// REST server's existing live-delivery mechanism
/// ([`TaskController::inject_message`] → recorder socket).
///
/// Only `send_input(Prompt)` is meaningful here; the other trait methods are
/// not part of the M1 delivery contract and return `NotSupported` (or a
/// best-effort no-op for `stop`). `is_running()` returns the fixed liveness
/// captured when the bridge was built from the session's persisted status, so
/// the `Session` routes on authoritative state rather than probing a process.
pub struct LiveAgentBridge {
    session_id: String,
    controller: Arc<dyn TaskController>,
    running: bool,
    events_tx: broadcast::Sender<ah_core::task_manager::SessionEvent>,
}

impl LiveAgentBridge {
    /// Build a bridge for `session_id` that forwards prompts through
    /// `controller`. `running` is the authoritative liveness derived from the
    /// session's persisted status.
    pub fn new(
        session_id: impl Into<String>,
        controller: Arc<dyn TaskController>,
        running: bool,
    ) -> Self {
        let (events_tx, _) = broadcast::channel(16);
        Self {
            session_id: session_id.into(),
            controller,
            running,
            events_tx,
        }
    }
}

#[async_trait]
impl RunningAgent for LiveAgentBridge {
    fn session_id(&self) -> &str {
        &self.session_id
    }

    fn capabilities(&self) -> AgentCapabilities {
        AgentCapabilities {
            structured_prompt: true,
            ..AgentCapabilities::default()
        }
    }

    async fn send_input(&self, input: AgentInput) -> RunningAgentResult<()> {
        match input {
            AgentInput::Prompt(text) => self
                .controller
                .inject_message(&self.session_id, &text)
                .await
                .map_err(|e| RunningAgentError::SendFailed(e.to_string())),
            AgentInput::Keystrokes(bytes) => self
                .controller
                .inject_bytes(&self.session_id, &bytes)
                .await
                .map_err(|e| RunningAgentError::SendFailed(e.to_string())),
            AgentInput::AcpRequest(_) => Err(RunningAgentError::not_supported(
                "send_input(AcpRequest) via REST live bridge",
            )),
        }
    }

    fn subscribe_events(&self) -> broadcast::Receiver<ah_core::task_manager::SessionEvent> {
        self.events_tx.subscribe()
    }

    async fn set_model(&self, _model_id: &str) -> RunningAgentResult<()> {
        Err(RunningAgentError::not_supported(
            "set_model via REST live bridge",
        ))
    }

    async fn respond_to_permission(&self, _req_id: &str, _allow: bool) -> RunningAgentResult<()> {
        Err(RunningAgentError::not_supported(
            "respond_to_permission via REST live bridge",
        ))
    }

    async fn stop(&self) -> RunningAgentResult<()> {
        self.controller
            .stop_task(&self.session_id)
            .await
            .map_err(|e| RunningAgentError::Transport(e.to_string()))
    }

    async fn wait_for_exit(&self) -> RunningAgentResult<i32> {
        Ok(0)
    }

    async fn is_running(&self) -> bool {
        self.running
    }
}

/// Durable inbox backed by the session's recorded history.
///
/// `enqueue` is synchronous (the `SessionInbox` contract) so it only *captures*
/// the message into an in-memory buffer; capturing happens before any routing,
/// preserving the "persist before route" guarantee. The async dispatch helper
/// then flushes the captured messages to the durable recorded history via
/// [`SessionStore::add_session_event`]. The [`RestSessionResumer`] reads the
/// same captured buffer to drain queued messages into the resumed history.
#[derive(Clone)]
pub struct RestSessionInbox {
    captured: Arc<Mutex<Vec<String>>>,
}

impl Default for RestSessionInbox {
    fn default() -> Self {
        Self::new()
    }
}

impl RestSessionInbox {
    /// Construct an empty capture buffer.
    pub fn new() -> Self {
        Self {
            captured: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Snapshot of every message captured so far, in delivery order.
    pub fn captured(&self) -> Vec<String> {
        self.captured.lock().expect("inbox mutex poisoned").clone()
    }
}

impl SessionInbox for RestSessionInbox {
    fn enqueue(&self, _session_id: &str, message: &str) {
        self.captured.lock().expect("inbox mutex poisoned").push(message.to_string());
    }
}

/// M1 trigger-resume hook for a dormant REST session.
///
/// Persists the session as `Running` (so the executor/dispatcher resumes it),
/// drains the durable inbox into the canonical recorded history, and returns a
/// [`LiveAgentBridge`] the `Session` adopts. The production forker/import
/// continuity wiring is M2 — see the module-level note.
pub struct RestSessionResumer {
    session_store: Arc<dyn SessionStore>,
    controller: Arc<dyn TaskController>,
    inbox: RestSessionInbox,
}

impl RestSessionResumer {
    /// Build a resumer for the dormant-delivery path.
    pub fn new(
        session_store: Arc<dyn SessionStore>,
        controller: Arc<dyn TaskController>,
        inbox: RestSessionInbox,
    ) -> Self {
        Self {
            session_store,
            controller,
            inbox,
        }
    }
}

#[async_trait]
impl SessionResumer for RestSessionResumer {
    async fn resume(&self, session_id: &str) -> RunningAgentResult<SharedRunningAgent> {
        // Move the persisted status to Running so the executor/dispatcher will
        // pick the session back up; the canonical history below is what a
        // resumed/forked process replays. (M2 wires the actual SessionForker +
        // AgentExecutor::import_session continuation.)
        if let Some(mut internal) = self
            .session_store
            .get_session(session_id)
            .await
            .map_err(|e| RunningAgentError::Transport(e.to_string()))?
        {
            internal.session.status = SessionStatus::Running;
            self.session_store
                .update_session(session_id, &internal)
                .await
                .map_err(|e| RunningAgentError::Transport(e.to_string()))?;
        }

        // Best-effort: ask the controller to resume the underlying runtime.
        let _ = self.controller.resume_task(session_id).await;

        // Drain the durable inbox into the canonical recorded history so the
        // resumed process consumes the queued messages on startup.
        for message in self.inbox.captured() {
            self.session_store
                .add_session_event(
                    session_id,
                    SessionEvent::log(
                        SessionLogLevel::Info,
                        format!("user: {message}"),
                        None,
                        chrono::Utc::now().timestamp_millis() as u64,
                    ),
                )
                .await
                .map_err(|e| RunningAgentError::Transport(e.to_string()))?;
        }

        Ok(Arc::new(LiveAgentBridge::new(
            session_id,
            self.controller.clone(),
            true,
        )) as SharedRunningAgent)
    }
}

/// Dispatch `message` into `session_id` through the unified
/// [`Session::deliver`] entry point, the M1 replacement for the previous
/// "only logs" stubs on `POST /sessions/{id}/input` and the `respond_to_feedback`
/// "write DB and poll" path.
///
/// `liveness_status` is the session's authoritative persisted status; it
/// decides whether `Session::deliver` pushes to the live agent or resumes the
/// dormant one. After routing, the captured messages are flushed to the durable
/// recorded history (so a live-path message is not lost if the process dies
/// before consuming it — the resume path already flushed them itself).
pub async fn deliver_to_session(
    session_store: Arc<dyn SessionStore>,
    controller: Option<Arc<dyn TaskController>>,
    lifecycle: Option<Arc<dyn ah_running_agent::SessionLifecycleSink>>,
    session_id: &str,
    liveness_status: SessionStatus,
    message: &str,
    deliverer: SessionDeliverer,
) -> ServerResult<SessionDeliveryOutcome> {
    let controller = controller
        .ok_or_else(|| ServerError::NotImplemented("session delivery unavailable".into()))?;

    let inbox = RestSessionInbox::new();
    let liveness = liveness_status.liveness();

    let mut session = match liveness {
        ah_rest_api_contract::SessionLiveness::Live => {
            let bridge: SharedRunningAgent =
                Arc::new(LiveAgentBridge::new(session_id, controller.clone(), true));
            Session::live(session_id, bridge)
        }
        // Dormant or Resuming: start without a live handle. For Resuming the
        // delivery simply queues; for Dormant the resumer materializes a handle.
        _ => Session::dormant(session_id),
    };
    if matches!(liveness, ah_rest_api_contract::SessionLiveness::Resuming) {
        session.mark_resuming();
    }

    session.set_inbox(Arc::new(inbox.clone()));
    session.set_resumer(Arc::new(RestSessionResumer::new(
        session_store.clone(),
        controller.clone(),
        inbox.clone(),
    )));
    if let Some(sink) = lifecycle {
        session.set_lifecycle_sink(sink);
    }

    let outcome = session
        .deliver(message, deliverer)
        .await
        .map_err(|e| ServerError::Internal(format!("failed to deliver message: {e}")))?;

    // On the Live / Resuming paths the inbox capture has not yet been flushed to
    // the durable history (the resume path flushes itself). Flush now so the
    // message survives process death even on the live path.
    if !matches!(outcome, SessionDeliveryOutcome::ResumedAndConsumed) {
        for captured in inbox.captured() {
            session_store
                .add_session_event(
                    session_id,
                    SessionEvent::log(
                        SessionLogLevel::Info,
                        format!("user: {captured}"),
                        None,
                        chrono::Utc::now().timestamp_millis() as u64,
                    ),
                )
                .await
                .map_err(|e| {
                    ServerError::Internal(format!("failed to persist delivered message: {e}"))
                })?;
        }
    }

    Ok(outcome)
}
