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
//! 3. [`RestSessionResumer`] — the resume hook. It materializes and resumes the
//!    runtime, then moves the session to `Running`, drains the durable inbox
//!    into canonical history, and returns a live handle the `Session` adopts.
//!    When a [`ProductionResumeMachinery`] is
//!    attached (Session-Lifecycle **M2**) it *first* runs the production
//!    continuation recipe (`SessionForker` + `AgentExecutor::import_session` +
//!    per-agent `--resume`/`--session` flags + snapshot restore) to materialize
//!    the fresh process, and adopts that handle under the same session id.
//!
//! # M1 / M2 boundary
//!
//! M1 implemented deliver-routing + durable-inbox persistence + the trigger to
//! leave `Dormant` (a minimal-but-real resume). **M2** fills the production
//! continuation: [`RestSessionResumer`] now delegates handle materialization to
//! [`ProductionResumeMachinery::resume`], which wires `SessionForker` +
//! `AgentExecutor::import_session` + the per-agent resume flags and reconstructs
//! the canonical history so the resumed turn is continuous with the pre-dormant
//! one. If no machinery is attached (bare-deps deployments) the M1 minimal
//! behavior remains available; production machinery failures are never hidden
//! by that bridge.

use std::sync::{Arc, Mutex};

use crate::resume_machinery::{ProductionResumeMachinery, ResumeContext};

use ah_local_db::{FeedbackRequestId, FeedbackRequestStore, TenantContext};
use ah_manager_agent::decision::{DecisionOutcome, DecisionPoint};
use ah_manager_agent::delivery::{
    DeliveredDecision, DeliveryError, FeedbackAnswerError, FeedbackAnswerSink, ManagerDelivery,
};
use ah_rest_api_contract::{Participant, SessionEvent, SessionLogLevel, SessionStatus};
use ah_running_agent::{
    AgentCapabilities, AgentInput, RunningAgent, RunningAgentError, RunningAgentResult, Session,
    SessionDeliverer, SessionDeliveryOutcome, SessionInbox, SessionLifecycleSink, SessionResumer,
    SharedRunningAgent,
};
use async_trait::async_trait;
use tokio::sync::broadcast;

use crate::dependencies::{ResumeMaterialization, TaskController};
use crate::error::{ServerError, ServerResult};
use crate::models::SessionStore;

const RESUME_ATTEMPT_STARTED: &str = "zfs_resume_attempt_started";
const RESUME_ATTEMPT_LAUNCHED: &str = "zfs_resume_attempt_launched";

fn resume_attempt_marker(kind: &str, generation: &str) -> SessionEvent {
    SessionEvent::orchestration(
        kind.to_string(),
        None,
        Some(generation.to_string()),
        None,
        chrono::Utc::now().timestamp_millis() as u64,
    )
}

fn open_resume_generation(events: &[SessionEvent]) -> RunningAgentResult<Option<String>> {
    let mut open = None;
    for event in events {
        let SessionEvent::Orchestration(event) = event else {
            continue;
        };
        let kind = std::str::from_utf8(&event.kind).map_err(|error| {
            RunningAgentError::Transport(format!("invalid durable resume marker kind: {error}"))
        })?;
        if !matches!(kind, RESUME_ATTEMPT_STARTED | RESUME_ATTEMPT_LAUNCHED) {
            continue;
        }
        let generation = event.description.as_deref().ok_or_else(|| {
            RunningAgentError::Transport(format!("durable {kind} marker has no generation"))
        })?;
        let generation = std::str::from_utf8(generation)
            .map_err(|error| {
                RunningAgentError::Transport(format!("invalid durable resume generation: {error}"))
            })?
            .to_string();
        match kind {
            RESUME_ATTEMPT_STARTED => open = Some(generation),
            RESUME_ATTEMPT_LAUNCHED if open.as_deref() == Some(generation.as_str()) => open = None,
            RESUME_ATTEMPT_LAUNCHED => {
                return Err(RunningAgentError::Transport(format!(
                    "durable launched marker for generation {generation} has no matching open attempt"
                )));
            }
            _ => unreachable!(),
        }
    }
    Ok(open)
}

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

/// The production [`ResumeLauncher`](crate::resume_machinery::ResumeLauncher):
/// materialize a fresh resumed process through [`TaskController`] and expose it
/// as a [`LiveAgentBridge`] over the recorder-socket live-delivery path.
///
/// This is the single mocked/bridged boundary of the M2 resume machinery (the
/// process-spawn / LLM boundary): the forker + `import_session` + resume-flag
/// recipe runs for real; the production controller owns the resulting child so
/// dropping this transient REST bridge cannot terminate or orphan it.
pub struct BridgeLauncher {
    controller: Arc<dyn TaskController>,
}

impl BridgeLauncher {
    /// Build a launcher that bridges resumed handles to `controller`.
    pub fn new(controller: Arc<dyn TaskController>) -> Self {
        Self { controller }
    }
}

#[async_trait]
impl crate::resume_machinery::ResumeLauncher for BridgeLauncher {
    async fn reserve(
        &self,
        session_id: &str,
    ) -> RunningAgentResult<crate::dependencies::ResumeTaskReservation> {
        self.controller
            .reserve_resumed_task(session_id)
            .await
            .map_err(|error| RunningAgentError::Transport(error.to_string()))
    }

    async fn launch(
        &self,
        session_id: &str,
        launch_config: &ah_core::AgentLaunchConfig,
    ) -> RunningAgentResult<SharedRunningAgent> {
        self.controller
            .launch_resumed_task(session_id, launch_config)
            .await
            .map_err(|error| RunningAgentError::Transport(error.to_string()))?;
        Ok(Arc::new(LiveAgentBridge::new(
            session_id,
            self.controller.clone(),
            true,
        )) as SharedRunningAgent)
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

/// Resume hook for a dormant REST session.
///
/// Persists the session as `Running` (so the executor/dispatcher resumes it),
/// drains the durable inbox into the canonical recorded history, and returns
/// the live handle the `Session` adopts.
///
/// When a [`ProductionResumeMachinery`] is attached (Session-Lifecycle **M2**)
/// the handle is materialized by the production continuation recipe
/// (`SessionForker` + `AgentExecutor::import_session` + per-agent resume flags +
/// snapshot restore) *before* the status/history bookkeeping, and adopted under
/// the same session id. Without a machinery the M1 minimal handle
/// ([`LiveAgentBridge`]) is used.
pub struct RestSessionResumer {
    session_store: Arc<dyn SessionStore>,
    controller: Arc<dyn TaskController>,
    inbox: RestSessionInbox,
    machinery: Option<Arc<ProductionResumeMachinery>>,
}

impl RestSessionResumer {
    /// Build a resumer for the dormant-delivery path (M1 minimal handle).
    pub fn new(
        session_store: Arc<dyn SessionStore>,
        controller: Arc<dyn TaskController>,
        inbox: RestSessionInbox,
    ) -> Self {
        Self {
            session_store,
            controller,
            inbox,
            machinery: None,
        }
    }

    /// Attach the **M2** production resume machinery. When present, `resume`
    /// runs the full continuation recipe to materialize the fresh handle.
    pub fn with_machinery(mut self, machinery: Arc<ProductionResumeMachinery>) -> Self {
        self.machinery = Some(machinery);
        self
    }

    /// Materialize the resumed handle: the production continuation recipe when a
    /// machinery is attached (M2), otherwise the M1 minimal live bridge.
    async fn materialize_handle(
        &self,
        session_id: &str,
        queued: &[String],
    ) -> RunningAgentResult<SharedRunningAgent> {
        let Some(machinery) = self.machinery.as_ref() else {
            self.controller
                .resume_task(session_id)
                .await
                .map_err(|error| RunningAgentError::Transport(error.to_string()))?;
            return Ok(Arc::new(LiveAgentBridge::new(
                session_id,
                self.controller.clone(),
                true,
            )) as SharedRunningAgent);
        };

        // Resolve the durable state the production recipe reconstructs from.
        let mut internal = self
            .session_store
            .get_session(session_id)
            .await
            .map_err(|e| RunningAgentError::Transport(e.to_string()))?
            .ok_or_else(|| {
                RunningAgentError::Transport(format!("session {session_id} not found for resume"))
            })?;
        let history = self
            .session_store
            .get_session_events(session_id)
            .await
            .map_err(|e| RunningAgentError::Transport(e.to_string()))?;

        // Reserve before publishing a generation or mutating session status.
        // The production reservation spans the complete recipe and prevents a
        // duplicate request from creating a competing durable attempt marker.
        let reservation = machinery.reserve(session_id).await?;
        let resume_generation = match open_resume_generation(&history)? {
            Some(generation) => generation,
            None => {
                let generation = uuid::Uuid::new_v4().to_string();
                self.session_store
                    .add_session_event(
                        session_id,
                        resume_attempt_marker(RESUME_ATTEMPT_STARTED, &generation),
                    )
                    .await
                    .map_err(|error| RunningAgentError::Transport(error.to_string()))?;
                generation
            }
        };
        let ctx = ResumeContext::from_internal(
            session_id,
            resume_generation.clone(),
            &internal,
            history,
            queued.to_vec(),
        );
        // Persist an activation state before launch. The ZFS lifetime monitor
        // treats Resuming as live, so an arbitrarily slow post-launch status
        // update cannot mistake a newly started runtime for a dead dormant
        // owner and delete its workspace.
        let previous_status = internal.session.status.clone();
        internal.session.status = SessionStatus::Resuming;
        self.session_store
            .update_session(session_id, &internal)
            .await
            .map_err(|error| RunningAgentError::Transport(error.to_string()))?;

        match machinery.resume_reserved(ctx, reservation).await {
            Ok(handle) => {
                if let Err(marker_error) = self
                    .session_store
                    .add_session_event(
                        session_id,
                        resume_attempt_marker(RESUME_ATTEMPT_LAUNCHED, &resume_generation),
                    )
                    .await
                {
                    let stop_error = handle.stop().await.err();
                    return Err(RunningAgentError::Transport(match stop_error {
                        Some(stop_error) => format!(
                            "failed to persist launched resume generation: {marker_error}; \
                             runtime/ZFS cleanup failed: {stop_error}"
                        ),
                        None => format!(
                            "failed to persist launched resume generation: {marker_error}; runtime stopped"
                        ),
                    }));
                }
                Ok(handle)
            }
            Err(error) => {
                let restore = async {
                    let Some(mut current) = self.session_store.get_session(session_id).await?
                    else {
                        anyhow::bail!(
                            "session {session_id} disappeared while restoring failed resume"
                        );
                    };
                    if current.session.status == SessionStatus::Resuming {
                        current.session.status = previous_status;
                        self.session_store.update_session(session_id, &current).await?;
                    }
                    Ok::<(), anyhow::Error>(())
                }
                .await;
                match restore {
                    Ok(()) => Err(error),
                    Err(restore_error) => Err(RunningAgentError::Transport(format!(
                        "{error}; failed to restore session status after resume failure: {restore_error}"
                    ))),
                }
            }
        }
    }
}

fn rest_session_resumer(
    session_store: Arc<dyn SessionStore>,
    controller: Arc<dyn TaskController>,
    inbox: RestSessionInbox,
) -> RestSessionResumer {
    let resumer = RestSessionResumer::new(session_store.clone(), controller.clone(), inbox);
    match controller.resume_materialization() {
        ResumeMaterialization::ControllerOwned => resumer,
        ResumeMaterialization::LocalFilesystemFork => {
            let machinery = ProductionResumeMachinery::for_controller(controller, session_store);
            resumer.with_machinery(Arc::new(machinery))
        }
    }
}

#[async_trait]
impl SessionResumer for RestSessionResumer {
    async fn resume(&self, session_id: &str) -> RunningAgentResult<SharedRunningAgent> {
        let queued = self.inbox.captured();

        // Materialize the fresh handle (M2 production recipe when attached).
        // This runs the SessionForker + import_session + resume-flag continuation
        // so the resumed process is continuous with the pre-dormant history.
        let handle = self.materialize_handle(session_id, &queued).await?;

        let activation = async {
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

            for message in queued {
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
            Ok::<(), RunningAgentError>(())
        }
        .await;
        if let Err(error) = activation {
            let cleanup = handle.stop().await;
            return match cleanup {
                Ok(()) => Err(error),
                Err(cleanup_error) => Err(RunningAgentError::Transport(format!(
                    "resume activation failed: {error}; runtime/ZFS cleanup failed: {cleanup_error}"
                ))),
            };
        }

        Ok(handle)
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
    deliver_to_session_as(
        session_store,
        controller,
        lifecycle,
        session_id,
        liveness_status,
        message,
        deliverer,
        None,
    )
    .await
}

/// Attributed variant of [`deliver_to_session`] (Multi-Participant-Sessions M0):
/// routes through [`Session::deliver_as`] when a [`Participant`] is supplied so
/// the delivery records the sender's `participant_id` and roster transition;
/// otherwise identical to the back-compatible [`deliver_to_session`].
#[allow(clippy::too_many_arguments)]
pub async fn deliver_to_session_as(
    session_store: Arc<dyn SessionStore>,
    controller: Option<Arc<dyn TaskController>>,
    lifecycle: Option<Arc<dyn ah_running_agent::SessionLifecycleSink>>,
    session_id: &str,
    liveness_status: SessionStatus,
    message: &str,
    deliverer: SessionDeliverer,
    from: Option<Participant>,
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
    session.set_resumer(Arc::new(rest_session_resumer(
        session_store.clone(),
        controller.clone(),
        inbox.clone(),
    )));
    // For an attributed delivery, capture the emitted lifecycle events
    // (participant roster transitions + `SessionResumed{participant_id}`) so
    // they can be flushed to the durable recorded history — that is what makes
    // the roster reconstructable via `GET /participants`. Any externally-passed
    // sink is chained alongside the internal recorder.
    let recording = RecordingLifecycleSink::new();
    let attributed = from.is_some();
    if attributed {
        match lifecycle {
            Some(external) => {
                session.set_lifecycle_sink(Arc::new(CompositeLifecycleSink::new(vec![
                    external,
                    Arc::new(recording.clone()),
                ])))
            }
            None => session.set_lifecycle_sink(Arc::new(recording.clone())),
        }
    } else if let Some(sink) = lifecycle {
        session.set_lifecycle_sink(sink);
    }

    let outcome = match from {
        Some(participant) => session
            .deliver_as(message, participant)
            .await
            .map_err(|e| ServerError::Internal(format!("failed to deliver message: {e}")))?,
        None => session
            .deliver(message, deliverer)
            .await
            .map_err(|e| ServerError::Internal(format!("failed to deliver message: {e}")))?,
    };

    // Flush the captured roster / resume lifecycle events to the durable
    // recorded history so `SessionRoster::from_events` reconstructs the roster.
    if attributed {
        for event in recording.captured() {
            session_store.add_session_event(session_id, event).await.map_err(|e| {
                ServerError::Internal(format!("failed to record participant event: {e}"))
            })?;
        }
    }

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

/// Continue a `Dormant` session from its canonical history **without** a new
/// message — the `ah session resume` path (Session-Lifecycle **M2**,
/// deliverable 2).
///
/// This runs the production resume continuation recipe (`SessionForker` +
/// `AgentExecutor::import_session` + per-agent resume flags + snapshot restore)
/// via the same [`RestSessionResumer`] the dormant-delivery path uses, but with
/// an empty inbox: the resumed process picks up exactly where the session left
/// off, driven purely by the reconstructed history. A no-op fast-path is taken
/// when the session is already `Live`.
///
/// Returns `true` if a resume was triggered, `false` if the session was already
/// live (nothing to continue).
pub async fn resume_session_continuation(
    session_store: Arc<dyn SessionStore>,
    controller: Option<Arc<dyn TaskController>>,
    session_id: &str,
    liveness_status: SessionStatus,
) -> ServerResult<bool> {
    if matches!(
        liveness_status.liveness(),
        ah_rest_api_contract::SessionLiveness::Live
    ) {
        return Ok(false);
    }
    let controller = controller
        .ok_or_else(|| ServerError::NotImplemented("session resume unavailable".into()))?;

    let inbox = RestSessionInbox::new();
    let resumer = rest_session_resumer(session_store, controller, inbox);

    // Drive the resume seam directly (no queued message): reconstruct history,
    // fork, import_session, launch, and adopt under the same session id.
    resumer
        .resume(session_id)
        .await
        .map_err(|e| ServerError::Internal(format!("failed to resume session: {e}")))?;
    Ok(true)
}

/// A [`SessionLifecycleSink`] that captures every emitted lifecycle event into
/// an in-memory buffer synchronously (the trait is sync), so the async dispatch
/// helper can flush them to the durable recorded history afterwards.
///
/// This is what makes a Manager-driven `SessionResumed{deliverer=Manager}`
/// observable in the recorded session-event stream — the signal the
/// Prevented-Halts metric (`specs/Public/Prevented-Halts-Metric.md`) reads.
#[derive(Clone, Default)]
pub struct RecordingLifecycleSink {
    events: Arc<Mutex<Vec<SessionEvent>>>,
}

impl RecordingLifecycleSink {
    /// Construct an empty capture buffer.
    pub fn new() -> Self {
        Self::default()
    }

    /// Snapshot of every lifecycle event captured so far, in emit order.
    pub fn captured(&self) -> Vec<SessionEvent> {
        self.events.lock().expect("lifecycle sink mutex poisoned").clone()
    }
}

impl SessionLifecycleSink for RecordingLifecycleSink {
    fn record_event(&self, _session_id: &str, event: SessionEvent) {
        self.events.lock().expect("lifecycle sink mutex poisoned").push(event);
    }

    fn persist_status(&self, _session_id: &str, _status: SessionStatus) {
        // The dispatch helper below owns status persistence via the resumer /
        // the session store; the recording sink only mirrors events.
    }
}

/// A [`SessionLifecycleSink`] that fans every emitted event / status out to a
/// list of inner sinks, so an attributed delivery can both capture roster
/// events (for durable flush) and forward them to an externally-supplied sink.
pub struct CompositeLifecycleSink {
    sinks: Vec<Arc<dyn SessionLifecycleSink>>,
}

impl CompositeLifecycleSink {
    /// Build a composite over the given inner sinks.
    pub fn new(sinks: Vec<Arc<dyn SessionLifecycleSink>>) -> Self {
        Self { sinks }
    }
}

impl SessionLifecycleSink for CompositeLifecycleSink {
    fn record_event(&self, session_id: &str, event: SessionEvent) {
        for sink in &self.sinks {
            sink.record_event(session_id, event.clone());
        }
    }

    fn persist_status(&self, session_id: &str, status: SessionStatus) {
        for sink in &self.sinks {
            sink.persist_status(session_id, status.clone());
        }
    }
}

/// The REST-backed [`FeedbackAnswerSink`]: advances the originating feedback
/// request's lifecycle to `Answered` via the feedback-request store's `respond`
/// (which sets the row to [`ah_local_db::FeedbackStatus::Answered`]).
///
/// This is the concrete seam the Manager's answer-a-blocking-question path uses
/// to resolve the request it is unblocking — the analogue of a human posting to
/// `POST /feedback/{fid}/respond`, but attributed to the Manager.
pub struct RestFeedbackAnswerSink {
    db: sqlx::AnyPool,
    tenant: TenantContext,
}

impl RestFeedbackAnswerSink {
    /// Build the sink over the shared pool and the acting tenant context.
    pub fn new(db: sqlx::AnyPool, tenant: TenantContext) -> Self {
        Self { db, tenant }
    }
}

#[async_trait]
impl FeedbackAnswerSink for RestFeedbackAnswerSink {
    async fn mark_answered(
        &self,
        _session_id: &str,
        request_id: &str,
        answer: &str,
    ) -> Result<(), FeedbackAnswerError> {
        let fid = request_id.parse::<i64>().map(FeedbackRequestId).map_err(|e| {
            FeedbackAnswerError::Store(format!("invalid feedback id {request_id:?}: {e}"))
        })?;
        let store = FeedbackRequestStore::new(&self.db, &self.tenant);
        store
            // No authenticated per-user identity in this OSS delivery path;
            // the commercial platform layer stamps the responder for PM0.
            .respond(
                fid,
                serde_json::Value::String(answer.to_string()),
                None,
                None,
            )
            .await
            .map(|_| ())
            .map_err(|e| FeedbackAnswerError::Store(e.to_string()))
    }
}

/// Carry out a Manager decision (from the M0
/// [`DecisionFramework`](ah_manager_agent::decision::DecisionFramework)) through
/// the unified [`Session::deliver`] seam with `deliverer = Manager` — the
/// Manager-Decision-Making **M1** delivery path.
///
/// This is the production wiring of the manager harness `sendPrompt` seam and
/// the Manager feedback-response path:
///
/// - It builds the same transient [`Session`] (durable inbox + resume machinery
///   plus a recording lifecycle sink) the human-delivery path
///   ([`deliver_to_session`]) builds, so routing (push-to-live vs. resume-dormant)
///   is identical.
/// - It hands the decision to [`ManagerDelivery::carry_out`], which distinguishes
///   the parked answer path (advance the originating feedback request to
///   `Answered` via [`RestFeedbackAnswerSink`], then deliver the answer as the
///   Manager) from the turn-end continue/steer path (deliver the continuation as
///   the Manager, touching no feedback request).
/// - It then flushes the captured lifecycle events (including
///   `SessionResumed{deliverer=Manager}` on the dormant path) and the durable
///   inbox to the recorded session-event stream so the prevented halt is
///   observable.
///
/// `liveness_status` is the session's authoritative persisted status; it decides
/// whether the delivery pushes or resumes.
#[allow(clippy::too_many_arguments)]
pub async fn deliver_manager_decision(
    session_store: Arc<dyn SessionStore>,
    controller: Option<Arc<dyn TaskController>>,
    db: sqlx::AnyPool,
    tenant: TenantContext,
    session_id: &str,
    liveness_status: SessionStatus,
    decision_point: &DecisionPoint,
    outcome: &DecisionOutcome,
) -> ServerResult<DeliveredDecision> {
    let controller = controller
        .ok_or_else(|| ServerError::NotImplemented("manager delivery unavailable".into()))?;
    let inbox = RestSessionInbox::new();
    let lifecycle = RecordingLifecycleSink::new();
    let liveness = liveness_status.liveness();

    let mut session = match liveness {
        ah_rest_api_contract::SessionLiveness::Live => {
            let bridge: SharedRunningAgent =
                Arc::new(LiveAgentBridge::new(session_id, controller.clone(), true));
            Session::live(session_id, bridge)
        }
        _ => Session::dormant(session_id),
    };
    if matches!(liveness, ah_rest_api_contract::SessionLiveness::Resuming) {
        session.mark_resuming();
    }

    session.set_inbox(Arc::new(inbox.clone()));
    session.set_resumer(Arc::new(rest_session_resumer(
        session_store.clone(),
        controller.clone(),
        inbox.clone(),
    )));
    session.set_lifecycle_sink(Arc::new(lifecycle.clone()));

    let delivery = ManagerDelivery::new(Arc::new(RestFeedbackAnswerSink::new(db, tenant)));
    let delivered = delivery
        .carry_out(&mut session, decision_point, outcome)
        .await
        .map_err(map_delivery_error)?;

    // Flush the captured lifecycle events (SessionStarted / SessionResumed /
    // SessionAwaitingInput …) to the recorded history so the Manager-driven
    // continuation is observable to the metric and the timeline.
    for event in lifecycle.captured() {
        session_store
            .add_session_event(session_id, event)
            .await
            .map_err(|e| ServerError::Internal(format!("failed to record lifecycle event: {e}")))?;
    }

    // On the Live / Resuming paths the durable inbox has not yet been flushed to
    // history (the resume path flushes itself). Flush now so the delivered
    // message survives process death even on the live path.
    if !matches!(
        delivered.outcome,
        SessionDeliveryOutcome::ResumedAndConsumed
    ) {
        for captured in inbox.captured() {
            session_store
                .add_session_event(
                    session_id,
                    SessionEvent::log(
                        SessionLogLevel::Info,
                        format!("manager: {captured}"),
                        None,
                        chrono::Utc::now().timestamp_millis() as u64,
                    ),
                )
                .await
                .map_err(|e| {
                    ServerError::Internal(format!("failed to persist manager message: {e}"))
                })?;
        }
    }

    Ok(delivered)
}

/// Map a [`DeliveryError`] onto the REST server error surface.
fn map_delivery_error(err: DeliveryError) -> ServerError {
    match err {
        DeliveryError::DeferredToHuman => {
            // Not an error condition per se: the boundary deferred the action.
            // Surface it as a bad-request so the caller leaves the request open
            // for the human Input-Required flow rather than treating it as a
            // server fault.
            ServerError::BadRequest("manager decision was deferred to the human".into())
        }
        other => ServerError::Internal(format!("failed to deliver manager decision: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::DatabaseSessionStore;
    use crate::resume_machinery::ResumeLauncher;
    use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
    use ah_local_db::{Database, PoolConfig};
    use ah_rest_api_contract::{
        CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    };
    use std::io::Write as _;

    struct FailureLog(std::path::PathBuf);

    impl Drop for FailureLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let size = std::fs::metadata(&self.0).map(|meta| meta.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "test log: {} ({size} bytes)",
                    self.0.display()
                );
            }
        }
    }

    fn resume_test_request() -> CreateTaskRequest {
        CreateTaskRequest {
            org_id: None,
            project_id: None,
            prompt: "durable resume identity".to_string(),
            repo: RepoConfig {
                mode: RepoMode::None,
                url: None,
                branch: None,
                commit: None,
            },
            runtime: RuntimeConfig {
                runtime_type: RuntimeType::Local,
                devcontainer_path: None,
                resources: None,
            },
            workspace: None,
            workspace_path: None,
            working_copy_mode: None,
            sandbox: None,
            secret_shielding: None,
            sudo: None,
            agents: vec![AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Claude,
                    version: "latest".to_string(),
                },
                model: "sonnet".to_string(),
                count: 1,
                settings: std::collections::HashMap::new(),
                display_name: None,
                acp_stdio_launch_command: None,
            }],
            llm_provider: None,
            statistics: None,
            delivery: None,
            output: OutputConfig::default(),
            task_executor: None,
            extras: None,
            manager: None,
            labels: std::collections::HashMap::new(),
            webhooks: Vec::new(),
            fleet: None,
            from_snapshot: None,
            context_files: None,
            task_context_files: None,
            with_desktop: None,
            allow_desktop_sharing: false,
            parent_session_id: None,
        }
    }

    #[derive(Default)]
    struct LaunchRecordingController {
        launches: Mutex<Vec<(String, ah_core::AgentLaunchConfig)>>,
    }

    #[async_trait]
    impl TaskController for LaunchRecordingController {
        async fn stop_task(&self, _session_id: &str) -> anyhow::Result<()> {
            Ok(())
        }

        async fn launch_resumed_task(
            &self,
            session_id: &str,
            launch_config: &ah_core::AgentLaunchConfig,
        ) -> anyhow::Result<()> {
            self.launches
                .lock()
                .expect("launch records")
                .push((session_id.to_string(), launch_config.clone()));
            Ok(())
        }
    }

    #[tokio::test]
    async fn production_resume_launcher_hands_exact_config_to_runtime_controller() {
        let path = std::path::PathBuf::from("target/test-logs/ah-rest-server").join(format!(
            "production-resume-launcher-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(path.parent().expect("log parent")).expect("create log directory");
        let _failure_log = FailureLog(path.clone());
        let controller = Arc::new(LaunchRecordingController::default());
        let launcher = BridgeLauncher::new(controller.clone());
        let config = ah_core::AgentLaunchConfig::new_for_fork(
            ah_core::AgentType::Codex,
            "/workspace/resumed".into(),
            "/workspace/resumed/.codex/session.jsonl".into(),
        )
        .with_env_var("EXACT_RESUME_GENERATION", "generation-7");

        let handle = launcher
            .launch("session-production-resume", &config)
            .await
            .expect("launch through production controller boundary");
        let launches = controller.launches.lock().expect("launch records").clone();
        std::fs::write(
            &path,
            format!("handle={} launches={launches:?}\n", handle.session_id()),
        )
        .expect("write test log");
        assert_eq!(handle.session_id(), "session-production-resume");
        assert_eq!(
            launches,
            vec![("session-production-resume".to_string(), config)],
            "the bridge must not discard or regenerate the durable launch identity"
        );
    }

    #[tokio::test]
    async fn durable_resume_identity_survives_failed_retry_and_store_restart() {
        let path = std::path::PathBuf::from("target/test-logs/ah-rest-server").join(format!(
            "durable-resume-generation-restart-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(path.parent().expect("log parent")).expect("create log directory");
        let _failure_log = FailureLog(path.clone());
        let temp = tempfile::tempdir().expect("tempdir");
        let db_path = temp.path().join("resume.sqlite");
        let url = format!("sqlite:{}", db_path.display());
        let generation = uuid::Uuid::new_v4().to_string();
        let before_update;
        let after_update;
        let session_id;

        {
            let db = Arc::new(
                Database::open(&url, &PoolConfig::default())
                    .await
                    .expect("open first durable store"),
            );
            let store = DatabaseSessionStore::new(db.clone());
            session_id = store
                .create_session(&resume_test_request())
                .await
                .expect("create durable session")
                .pop()
                .expect("created session id");
            store
                .add_session_event(
                    &session_id,
                    resume_attempt_marker(RESUME_ATTEMPT_STARTED, &generation),
                )
                .await
                .expect("persist write-ahead resume generation");
            let mut session = store
                .get_session(&session_id)
                .await
                .expect("read durable session")
                .expect("durable session");
            before_update = session.session.updated_at;
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            session.session.status = SessionStatus::Paused;
            store
                .update_session(&session_id, &session)
                .await
                .expect("persist unrelated session mutation");
            after_update = store
                .get_session(&session_id)
                .await
                .expect("read mutated session")
                .expect("mutated session")
                .session
                .updated_at;
            store
                .add_session_event(
                    &session_id,
                    SessionEvent::log(
                        SessionLogLevel::Info,
                        "injected failed resume diagnostic".to_string(),
                        None,
                        1,
                    ),
                )
                .await
                .expect("persist unrelated failed-attempt mutation");
            let before = open_resume_generation(
                &store.get_session_events(&session_id).await.expect("read first store"),
            )
            .expect("valid first-store marker")
            .expect("attempt remains open after failure");
            assert_eq!(before, generation);
            assert_ne!(
                before_update, after_update,
                "the regression must actually rotate mutable updated_at"
            );
            db.pool().close().await;
        }

        let db = Arc::new(
            Database::open(&url, &PoolConfig::default())
                .await
                .expect("reopen durable store"),
        );
        let restarted = DatabaseSessionStore::new(db);
        let after = open_resume_generation(
            &restarted.get_session_events(&session_id).await.expect("read restarted store"),
        )
        .expect("valid restarted marker")
        .expect("failed attempt remains open across restart");
        let first_identity =
            crate::resume_machinery::zfs_resume_branch_id(&session_id, &generation);
        let replay_identity = crate::resume_machinery::zfs_resume_branch_id(&session_id, &after);
        std::fs::write(
            &path,
            format!(
                "session={session_id}\nupdated_before={before_update:?}\nupdated_after={after_update:?}\ngeneration={generation}\nafter_restart={after}\nfirst={first_identity}\nreplay={replay_identity}\n"
            ),
        )
        .expect("write test log");
        assert_eq!(
            after, generation,
            "mutable session activity must not rotate identity"
        );
        assert_eq!(
            replay_identity, first_identity,
            "a failed retry after server restart must reuse the exact ZFS branch/token identity"
        );
    }
}
