// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Lifecycle **M1** — REST-side wiring of the unified
//! [`Session::deliver`](ah_running_agent::Session::deliver) entry point.
//!
//! `Session::deliver` (in `ah-running-agent`) decides whether to push to a live
//! process or to resume a dormant one. Every input is committed to the shared
//! database inbox before either route begins; acknowledged delivery is projected
//! into canonical history separately. It supplies the three seams that abstraction needs,
//! backed by the REST server's real components:
//!
//! 1. [`LiveAgentBridge`] — a [`RunningAgent`] whose `send_input(Prompt)` is
//!    forwarded to the existing live-delivery path
//!    ([`TaskController::send_prompt`], i.e. a dedicated launcher socket). Its
//!    `is_running()` reflects the session's authoritative persisted liveness so
//!    `Session::deliver` routes correctly without probing a process directly.
//! 2. [`RestSessionInbox`] -- the database-backed durable ordered inbox. It
//!    commits every input and its stable operation identity before transport.
//!    The live launcher or resume materializer consumes the same rows in order;
//!    acknowledged rows are then projected to canonical lifecycle/roster and
//!    user history. Failed attempts therefore leave no false delivered-user
//!    event, and attribution ordering is stable. Delivery to a `Live` session
//!    prefers its registered structured-prompt consumer and falls back to the
//!    PTY that wraps its TUI when there is none, so liveness -- not the
//!    launcher's flavour -- decides the route.
//! 3. [`RestSessionResumer`] — the resume hook. It materializes and resumes the
//!    runtime, then moves the session to `Running` and returns a live handle the
//!    `Session` adopts. The outer delivery boundary writes lifecycle events and
//!    then the successfully delivered message into canonical history.
//!    When a [`ProductionResumeMachinery`] is
//!    attached (Session-Lifecycle **M2**) it *first* runs the production
//!    continuation recipe (`SessionForker` + the agent's adapter check +
//!    per-agent `--resume`/`--session` flags + snapshot restore) to materialize
//!    the fresh process, and adopts that handle under the same session id.
//!
//! # M1 / M2 boundary
//!
//! M1 implemented delivery routing + acknowledged-history persistence + the trigger to
//! leave `Dormant` (a minimal-but-real resume). **M2** fills the production
//! continuation: [`RestSessionResumer`] now delegates handle materialization to
//! [`ProductionResumeMachinery::resume`], which wires `SessionForker` +
//! the agent's adapter check + the per-agent resume flags and reconstructs
//! the canonical history so the resumed turn is continuous with the pre-dormant
//! one. If no machinery is attached (bare-deps deployments) the M1 minimal
//! behavior remains available; production machinery failures are never hidden
//! by that bridge.
//!
//! # Test doubles
//!
//! Controller doubles make transport acknowledgement, refusal, uncertainty and
//! resume races deterministic without starting an unrelated provider. Observer
//! recorders inspect publication; the transition-after-read store delegates to
//! real SQLite while injecting the specific status race under test. SQLite,
//! durable inbox finalization and history projection remain real. The editor's
//! official scenario acceptance covers the actual provider process.

use std::collections::HashMap;
use std::sync::{
    Arc, Mutex, OnceLock, Weak,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use crate::resume_machinery::{ProductionResumeMachinery, ResumeContext, ResumeOutcome};

use ah_local_db::{
    NewSessionDelivery, SessionDeliveryAuditEvent, SessionDeliveryClaim, SessionDeliveryCompletion,
    SessionDeliveryEvent as DurableDeliveryEvent, SessionDeliveryOperation, SessionDeliveryState,
    SessionDeliveryStore, SessionDeliveryStoreError, TenantContext,
    stable_session_delivery_operation_id,
};
use ah_manager_agent::decision::{
    ConsentDecision, DecisionOutcome, DecisionPoint, ImplementerState, ManagerActionKind,
};
use ah_manager_agent::delivery::{
    DeliveredDecision, DeliveryError, FeedbackAnswerError, FeedbackAnswerSink, ManagerDelivery,
};
use ah_rest_api_contract::{
    ContextInjectionTag, Participant, ParticipantState, SessionAgentQuestionOption, SessionEvent,
    SessionLogLevel, SessionRoster, SessionStatus,
};
use ah_running_agent::{
    AgentCapabilities, AgentInput, RunningAgent, RunningAgentError, RunningAgentResult, Session,
    SessionDeliverer, SessionDeliveryOutcome, SessionInbox, SessionLifecycleSink, SessionLiveness,
    SessionResumer, SharedRunningAgent,
};
use async_trait::async_trait;
use tokio::sync::broadcast;

use crate::dependencies::{ResumeMaterialization, TaskController};
use crate::error::{ServerError, ServerResult};
use crate::models::SessionStore;

/// Orchestration markers a local-fork resume appends before it launches and
/// after it launched. Each is the start of a new execution in the session's
/// log, which start-up reconciliation reads as such
/// (`startup_reconciliation::ended_by_events`).
pub(crate) const RESUME_ATTEMPT_STARTED: &str = "zfs_resume_attempt_started";
pub(crate) const RESUME_ATTEMPT_LAUNCHED: &str = "zfs_resume_attempt_launched";
const RESUME_PROMPT_REGISTRATION_TIMEOUT: Duration = Duration::from_secs(5);
const RESUME_PROMPT_REGISTRATION_POLL: Duration = Duration::from_millis(10);
const LIVE_DELIVERY_CLAIM_TTL_SECS: i64 = 30;
const LIVE_DELIVERY_ORDER_TIMEOUT: Duration = Duration::from_secs(35);
const LIVE_DELIVERY_ORDER_POLL: Duration = Duration::from_millis(10);

/// Record what confirmed a delivery on its durable row. Best effort: the
/// evidence only refines the reported prompt status, so a failure to record it
/// is logged and never fails the delivery.
async fn record_evidence(store: &SessionDeliveryStore<'_>, operation_id: &str, evidence: &str) {
    if let Err(error) = store.record_delivery_evidence(operation_id, evidence).await {
        tracing::warn!(%operation_id, evidence, %error, "could not record what confirmed a delivery");
    }
}

/// Shared REST/ACP admission accounting. Initial task input and legacy history
/// retain their original accounting; typed follow-ups are identified by their
/// delivered host journal operation, never by matching message text. This avoids
/// counting the separately recorded initial UserInput twice while counting two
/// identical follow-ups separately and an operation retry only once.
pub(crate) async fn current_context_chars(
    session_store: &Arc<dyn SessionStore>,
    session_id: &str,
    session: &ah_rest_api_contract::Session,
) -> ServerResult<usize> {
    let mut total = session.task.prompt.chars().count();
    if let Ok(events) = session_store.get_session_events(session_id).await {
        for event in events {
            if let SessionEvent::Log(log) = event {
                let message = String::from_utf8_lossy(&log.message);
                if let Some(legacy_input) = message.strip_prefix("user: ") {
                    total += legacy_input.chars().count();
                }
            }
        }
    }
    let org_id = session
        .org_id
        .clone()
        .unwrap_or_else(|| TenantContext::default().org_id().as_str().to_string());
    if let Some(store) = session_store.session_delivery_store(&org_id) {
        for operation in store
            .list_delivered_for_session(session_id, &org_id)
            .await
            .map_err(|error| ServerError::Internal(format!("read delivered context: {error}")))?
        {
            // durable_events appends the actual host-owned prompt last, after
            // lifecycle/attribution records. Those other records are not turns.
            if let Some(event) = operation.events.last().filter(|event| event.kind == "user_input")
            {
                let typed =
                    serde_json::from_str::<SessionEvent>(&event.payload).map_err(|error| {
                        ServerError::Internal(format!("decode delivered human context: {error}"))
                    })?;
                let SessionEvent::UserInput(input) = typed else {
                    return Err(ServerError::Internal(
                        "delivered human context has a different event type".into(),
                    ));
                };
                if input.content != operation.message.as_bytes() {
                    return Err(ServerError::Internal(
                        "delivered human context differs from its immutable prompt".into(),
                    ));
                }
                total += operation.message.chars().count();
            }
        }
    }
    Ok(total)
}

type DeliveryProjectionLockMap = tokio::sync::Mutex<HashMap<String, Weak<tokio::sync::Mutex<()>>>>;

static DELIVERY_PROJECTION_LOCKS: OnceLock<DeliveryProjectionLockMap> = OnceLock::new();

async fn delivery_projection_lock(operation_id: &str) -> Arc<tokio::sync::Mutex<()>> {
    let locks = DELIVERY_PROJECTION_LOCKS.get_or_init(Default::default);
    let mut locks = locks.lock().await;
    if let Some(lock) = locks.get(operation_id).and_then(Weak::upgrade) {
        return lock;
    }
    let lock = Arc::new(tokio::sync::Mutex::new(()));
    locks.insert(operation_id.to_string(), Arc::downgrade(&lock));
    lock
}

async fn remove_idle_delivery_projection_lock(
    operation_id: &str,
    lock: &Arc<tokio::sync::Mutex<()>>,
) {
    if Arc::strong_count(lock) != 1 {
        return;
    }
    let candidate = Arc::downgrade(lock);
    let locks = DELIVERY_PROJECTION_LOCKS.get_or_init(Default::default);
    let mut locks = locks.lock().await;
    if Arc::strong_count(lock) == 1
        && locks
            .get(operation_id)
            .is_some_and(|registered| Weak::ptr_eq(registered, &candidate))
    {
        locks.remove(operation_id);
    }
}

fn persisted_session_status(value: &str) -> RunningAgentResult<SessionStatus> {
    SessionStatus::from_wire_str(value).ok_or_else(|| {
        RunningAgentError::Transport(format!(
            "durable delivery operation recorded unknown session status {value:?}"
        ))
    })
}

fn resume_attempt_marker(kind: &str, generation: &str) -> SessionEvent {
    SessionEvent::orchestration(
        kind.to_string(),
        None,
        Some(generation.to_string()),
        None,
        chrono::Utc::now().timestamp_millis() as u64,
    )
}

fn map_structured_prompt_delivery_error(
    error: ah_core::structured_prompt::StructuredPromptDeliveryError,
) -> RunningAgentError {
    let detail = error.to_string();
    match error {
        ah_core::structured_prompt::StructuredPromptDeliveryError::Unavailable { .. } => {
            RunningAgentError::not_supported(detail)
        }
        ah_core::structured_prompt::StructuredPromptDeliveryError::DeliveryFailed { .. } => {
            RunningAgentError::SendFailed(detail)
        }
        ah_core::structured_prompt::StructuredPromptDeliveryError::Rejected { .. } => {
            RunningAgentError::SendFailed(detail)
        }
        ah_core::structured_prompt::StructuredPromptDeliveryError::Ambiguous { .. } => {
            RunningAgentError::Transport(detail)
        }
    }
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
/// ([`TaskController::send_prompt`] -> dedicated prompt subscriber).
///
/// Only `send_input(Prompt)` is meaningful here; the other trait methods are
/// not part of the M1 delivery contract and return `NotSupported` (or a
/// best-effort no-op for `stop`). `is_running()` returns the fixed liveness
/// captured when the bridge was built from the session's persisted status, so
/// the `Session` routes on authoritative state rather than probing a process.
///
/// When no structured-prompt consumer is registered, the input is delivered
/// through the session's terminal instead of being refused; an explicit
/// consumer rejection still is a refusal. See [`RestSessionInbox::send_via`].
pub struct LiveAgentBridge {
    session_id: String,
    controller: Arc<dyn TaskController>,
    session_store: Option<Arc<dyn SessionStore>>,
    running: bool,
    structured_prompt: bool,
    durable_inbox: Option<RestSessionInbox>,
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
        structured_prompt: bool,
    ) -> Self {
        let (events_tx, _) = broadcast::channel(16);
        Self {
            session_id: session_id.into(),
            controller,
            session_store: None,
            running,
            structured_prompt,
            durable_inbox: None,
            events_tx,
        }
    }

    /// Re-check persisted liveness immediately before probing or using the
    /// live transport. The fixed `running` value remains the fallback for
    /// bridges outside the REST delivery boundary and for transient store
    /// read failures in `is_running`; `send_input` reports those failures.
    pub fn with_session_store(mut self, session_store: Arc<dyn SessionStore>) -> Self {
        self.session_store = Some(session_store);
        self
    }

    fn with_durable_inbox(mut self, inbox: RestSessionInbox) -> Self {
        self.durable_inbox = Some(inbox);
        self
    }

    async fn current_status(&self) -> RunningAgentResult<Option<SessionStatus>> {
        let Some(store) = self.session_store.as_ref() else {
            return Ok(None);
        };
        store
            .get_session(&self.session_id)
            .await
            .map(|session| session.map(|internal| internal.session.status))
            .map_err(|error| {
                RunningAgentError::Transport(format!(
                    "failed to refresh session {} at the live transport boundary: {error}",
                    self.session_id
                ))
            })
    }

    async fn require_live_transport(&self) -> RunningAgentResult<()> {
        let Some(status) = self.current_status().await? else {
            if self.session_store.is_some() {
                return Err(RunningAgentError::not_running(format!(
                    "session {} disappeared before live delivery",
                    self.session_id
                )));
            }
            return Ok(());
        };
        if status != SessionStatus::Running {
            return Err(RunningAgentError::not_running(format!(
                "session {} changed to {status} before live delivery",
                self.session_id
            )));
        }
        Ok(())
    }
}

#[async_trait]
impl RunningAgent for LiveAgentBridge {
    fn session_id(&self) -> &str {
        &self.session_id
    }

    fn capabilities(&self) -> AgentCapabilities {
        AgentCapabilities {
            structured_prompt: self.structured_prompt,
            ..AgentCapabilities::default()
        }
    }

    async fn send_input(&self, input: AgentInput) -> RunningAgentResult<()> {
        match input {
            AgentInput::Prompt(text) => {
                // `structured_prompt` is only a capability snapshot. Always
                // attempt the authoritative send so a subscriber that registers
                // between bridge construction and this boundary is not rejected
                // by stale readiness; `send_prompt` revalidates disconnects.
                if let Some(inbox) = self.durable_inbox.as_ref() {
                    inbox
                        .send_via(self.controller.as_ref(), self.session_store.as_ref(), &text)
                        .await
                } else {
                    self.require_live_transport().await?;
                    self.controller
                        .send_prompt(&self.session_id, &text)
                        .await
                        .map_err(map_structured_prompt_delivery_error)
                }
            }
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
        match self.current_status().await {
            Ok(Some(status)) => status == SessionStatus::Running,
            Ok(None) if self.session_store.is_some() => false,
            Ok(None) | Err(_) => self.running,
        }
    }
}

/// The production [`ResumeLauncher`](crate::resume_machinery::ResumeLauncher):
/// materialize a fresh resumed process through [`TaskController`] and expose it
/// as a [`LiveAgentBridge`] over the explicit structured-prompt delivery path.
///
/// This is the single mocked/bridged boundary of the M2 resume machinery (the
/// process-spawn / LLM boundary): the forker + adapter check + resume-flag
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
        self.controller.reserve_resumed_task(session_id).await.map_err(|error| {
            // Refused before anything was launched or copied.
            match error.downcast_ref::<crate::executor::SessionControlRefused>() {
                Some(refused) => RunningAgentError::not_supported(refused.to_string()),
                None => RunningAgentError::Transport(error.to_string()),
            }
        })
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
        let structured_prompt = self.controller.structured_prompt_ready(session_id).await;
        Ok(Arc::new(LiveAgentBridge::new(
            session_id,
            self.controller.clone(),
            true,
            structured_prompt,
        )) as SharedRunningAgent)
    }
}

/// Database-backed session inbox. This lightweight handle holds only the stable
/// operation identity; the payload and ordered history projection live in the
/// shared `session_delivery_operations` table and survive server death.
#[derive(Clone)]
pub struct RestSessionInbox {
    session_store: Arc<dyn SessionStore>,
    operation_id: String,
    org_id: String,
    recording: RecordingLifecycleSink,
    context_events: Arc<Vec<SessionEvent>>,
    history_actor: &'static str,
    human_input: bool,
    completion: SessionDeliveryCompletion,
    idempotency_key: String,
    claim_owner: String,
    operation: Arc<Mutex<Option<SessionDeliveryOperation>>>,
    /// Existing stable operations own an immutable event vector. A newly
    /// inserted operation may still absorb lifecycle records emitted between
    /// enqueue and the first transport attempt, but a retry must never replace
    /// the first caller's durable payload with regenerated wall-clock data.
    events_frozen: Arc<AtomicBool>,
}

struct RestSessionInboxConfig {
    session_store: Arc<dyn SessionStore>,
    operation_id: String,
    org_id: String,
    recording: RecordingLifecycleSink,
    context_events: Vec<SessionEvent>,
    history_actor: &'static str,
    human_input: bool,
    completion: SessionDeliveryCompletion,
    idempotency_key: String,
}

impl RestSessionInbox {
    fn new(config: RestSessionInboxConfig) -> Self {
        let RestSessionInboxConfig {
            session_store,
            operation_id,
            org_id,
            recording,
            context_events,
            history_actor,
            human_input,
            completion,
            idempotency_key,
        } = config;
        Self {
            session_store,
            operation_id,
            org_id,
            recording,
            context_events: Arc::new(context_events),
            history_actor,
            human_input,
            completion,
            idempotency_key,
            claim_owner: format!("rest-delivery-{}", uuid::Uuid::new_v4()),
            operation: Arc::new(Mutex::new(None)),
            events_frozen: Arc::new(AtomicBool::new(false)),
        }
    }

    fn store(&self) -> RunningAgentResult<SessionDeliveryStore<'_>> {
        self.session_store.session_delivery_store(&self.org_id).ok_or_else(|| {
            RunningAgentError::not_supported(
                "session delivery requires a database-backed durable inbox",
            )
        })
    }

    fn durable_events(&self, message: &str) -> RunningAgentResult<Vec<DurableDeliveryEvent>> {
        let mut events = self.recording.captured();
        events.extend(self.context_events.iter().cloned());
        let timestamp = chrono::Utc::now().timestamp_millis().max(0) as u64;
        // The host journal owns delivered input exactly once. Human prompts
        // must retain their role, matching initial task input; a presentation
        // prefix on a Log would make REST consumers treat them as assistant text.
        events.push(if self.human_input {
            SessionEvent::user_input(
                message.to_owned(),
                "text",
                None,
                Some("user".into()),
                timestamp,
            )
        } else {
            SessionEvent::log(
                SessionLogLevel::Info,
                format!("{}: {message}", self.history_actor),
                None,
                timestamp,
            )
        });
        events
            .into_iter()
            .map(|event| {
                let payload = serde_json::to_string(&event).map_err(|error| {
                    RunningAgentError::Transport(format!(
                        "failed to serialize durable delivery history: {error}"
                    ))
                })?;
                let kind = serde_json::from_str::<serde_json::Value>(&payload)
                    .ok()
                    .and_then(|value| {
                        value.get("type").and_then(|kind| kind.as_str()).map(str::to_owned)
                    })
                    .unwrap_or_else(|| "session_delivery".to_string());
                Ok(DurableDeliveryEvent { kind, payload })
            })
            .collect()
    }

    fn stored_operation(&self) -> RunningAgentResult<SessionDeliveryOperation> {
        self.operation
            .lock()
            .map_err(|error| {
                RunningAgentError::Transport(format!(
                    "durable inbox state lock was poisoned: {error}"
                ))
            })?
            .clone()
            .ok_or_else(|| RunningAgentError::Transport("durable inbox was not enqueued".into()))
    }

    async fn reject_before_transport(
        &self,
        store: &SessionDeliveryStore<'_>,
        operation_id: &str,
        error: RunningAgentError,
    ) -> RunningAgentError {
        match store
            .reject_claim_before_transport(operation_id, &self.claim_owner, &error.to_string())
            .await
        {
            Ok(()) => error,
            Err(rejection_error) => RunningAgentError::Transport(format!(
                "{error}; failed to close the pre-transport claim: {rejection_error}"
            )),
        }
    }

    /// The terminal route through the session's recorder
    /// (`crate::boundary_prompts`): `None` when the session has no recorder
    /// that types at the boundary, so the caller writes the terminal as
    /// before; otherwise the recorder's answer, recorded on the operation.
    ///
    /// The recorder may hold the message for the boundary for minutes, so the
    /// operation's in-flight lease is renewed while it is waited for.
    async fn deliver_at_boundary(
        &self,
        controller: &dyn TaskController,
        store: &SessionDeliveryStore<'_>,
        operation: &SessionDeliveryOperation,
        owner: &str,
        message: &str,
    ) -> Option<RunningAgentResult<()>> {
        use crate::boundary_prompts::BoundaryOutcome;
        let delivery = controller.deliver_prompt_at_boundary(
            &operation.session_id,
            &operation.org_id,
            &operation.operation_id,
            message,
        );
        tokio::pin!(delivery);
        let mut renew = tokio::time::interval(Duration::from_secs(
            u64::try_from(LIVE_DELIVERY_CLAIM_TTL_SECS / 3).unwrap_or(10).max(1),
        ));
        renew.tick().await;
        let outcome = loop {
            tokio::select! {
                outcome = &mut delivery => break outcome,
                _ = renew.tick() => {
                    if let Err(error) = store
                        .renew_in_flight(&operation.operation_id, owner, LIVE_DELIVERY_CLAIM_TTL_SECS)
                        .await
                    {
                        tracing::warn!(
                            operation_id = %operation.operation_id,
                            session_id = %operation.session_id,
                            %error,
                            "could not extend the lease of a prompt the recorder holds for the boundary"
                        );
                    }
                }
            }
        };
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(unavailable) => {
                tracing::debug!(
                    operation_id = %operation.operation_id,
                    session_id = %operation.session_id,
                    %unavailable,
                    "no recorder types prompts at the boundary for this session"
                );
                return None;
            }
        };
        Some(match outcome {
            BoundaryOutcome::Delivered => {
                tracing::info!(
                    operation_id = %operation.operation_id,
                    session_id = %operation.session_id,
                    "the session's recorder submitted the message at the agent's prompt boundary"
                );
                record_evidence(
                    store,
                    &operation.operation_id,
                    ah_local_db::DELIVERY_EVIDENCE_BOUNDARY,
                )
                .await;
                store.mark_acknowledged(&operation.operation_id, owner).await.map_err(|error| {
                    RunningAgentError::Transport(format!(
                        "the recorder submitted operation {}, but recording it failed: {error}",
                        operation.operation_id
                    ))
                })
            }
            BoundaryOutcome::NotDelivered(why) => {
                let detail = format!("not delivered at the agent's prompt boundary: {why}");
                match store.mark_rejected(&operation.operation_id, owner, &detail).await {
                    // An explicit refusal, like a structured consumer's.
                    Ok(()) => Err(RunningAgentError::SendFailed(detail)),
                    Err(db_error) => Err(RunningAgentError::Transport(format!(
                        "{detail}; failed to record the rejection: {db_error}"
                    ))),
                }
            }
            BoundaryOutcome::Unconfirmed => {
                // Typed and submitted as far as the recorder can tell, with
                // nothing confirming it: accepted, never delivered, and not
                // quarantined, so the session's later messages still go.
                tracing::info!(
                    operation_id = %operation.operation_id,
                    session_id = %operation.session_id,
                    "the session's recorder submitted the message at the agent's prompt boundary \
                     and could not read the composer to confirm it"
                );
                record_evidence(
                    store,
                    &operation.operation_id,
                    ah_local_db::DELIVERY_EVIDENCE_BOUNDARY_UNCONFIRMED,
                )
                .await;
                store.mark_acknowledged(&operation.operation_id, owner).await.map_err(|error| {
                    RunningAgentError::Transport(format!(
                        "the recorder submitted operation {}, but recording it failed: {error}",
                        operation.operation_id
                    ))
                })
            }
            BoundaryOutcome::Ambiguous(why) => {
                let detail = format!(
                    "the recorder may have typed the message at the agent's prompt boundary: {why}"
                );
                match store.mark_uncertain(&operation.operation_id, owner, &detail).await {
                    Ok(()) => Err(RunningAgentError::Transport(detail)),
                    Err(db_error) => Err(RunningAgentError::Transport(format!(
                        "{detail}; failed to quarantine the ambiguous delivery: {db_error}"
                    ))),
                }
            }
        })
    }

    async fn send_via(
        &self,
        controller: &dyn TaskController,
        session_store: Option<&Arc<dyn SessionStore>>,
        message: &str,
    ) -> RunningAgentResult<()> {
        let operation = self.stored_operation()?;
        if operation.message != message {
            return Err(RunningAgentError::Transport(format!(
                "durable operation {} payload changed before transport",
                operation.operation_id
            )));
        }
        let store = self.store()?;
        // Lifecycle/roster records emitted after enqueue but before transport
        // must already be durable when the operation becomes in-flight. If the
        // server dies after consumer acknowledgement, a restart can then
        // finalize complete honest history without another transport attempt.
        if matches!(
            operation.state,
            SessionDeliveryState::Pending | SessionDeliveryState::Claimed
        ) && !self.events_frozen.load(Ordering::Acquire)
        {
            let events = match self.durable_events(message) {
                Ok(events) => events,
                Err(error) => {
                    return Err(self
                        .reject_before_transport(&store, &operation.operation_id, error)
                        .await);
                }
            };
            if let Err(error) =
                store.replace_events(&operation.operation_id, &self.claim_owner, &events).await
            {
                return Err(self
                    .reject_before_transport(
                        &store,
                        &operation.operation_id,
                        RunningAgentError::Transport(error.to_string()),
                    )
                    .await);
            }
            self.events_frozen.store(true, Ordering::Release);
        }
        let owner = self.claim_owner.as_str();
        let owns_atomic_live_claim = operation.state == SessionDeliveryState::Claimed
            && operation.claim_owner.as_deref() == Some(owner);
        if !owns_atomic_live_claim {
            match store
                .claim(&operation.operation_id, owner, LIVE_DELIVERY_CLAIM_TTL_SECS)
                .await
                .map_err(|error| RunningAgentError::Transport(error.to_string()))?
            {
                SessionDeliveryClaim::AlreadyDelivered(_) | SessionDeliveryClaim::Finalize(_) => {
                    return Ok(());
                }
                SessionDeliveryClaim::Uncertain(operation) => {
                    return Err(RunningAgentError::not_running(format!(
                        "delivery operation {} has an uncertain outcome and requires reconciliation",
                        operation.operation_id
                    )));
                }
                SessionDeliveryClaim::Busy(operation) => {
                    return Err(RunningAgentError::not_running(format!(
                        "delivery operation {} is owned by another worker",
                        operation.operation_id
                    )));
                }
                SessionDeliveryClaim::BlockedByEarlierOperation(operation) => {
                    return Err(RunningAgentError::not_running(format!(
                        "delivery operation {} is waiting behind an earlier ordered input",
                        operation.operation_id
                    )));
                }
                SessionDeliveryClaim::Send(_) => {}
            }
        }

        // The durable append and live claim preceded this final routing check.
        // If the runtime stopped in that gap, close the caller-owned claim now;
        // leaving it live until lease recovery would make an immediate exact
        // retry report an owner which had already returned a definitive error.
        let current_status =
            self.session_store.get_session(&operation.session_id).await.map_err(|error| {
                RunningAgentError::Transport(format!(
                    "failed to refresh session {} at the live transport boundary: {error}",
                    operation.session_id
                ))
            });
        match current_status {
            Ok(Some(session)) if session.session.status == SessionStatus::Running => {}
            Ok(Some(session)) => {
                let error = RunningAgentError::not_running(format!(
                    "session {} changed to {} before live delivery",
                    operation.session_id, session.session.status
                ));
                return Err(self
                    .reject_before_transport(&store, &operation.operation_id, error)
                    .await);
            }
            Ok(None) => {
                let error = RunningAgentError::not_running(format!(
                    "session {} disappeared before live delivery",
                    operation.session_id
                ));
                return Err(self
                    .reject_before_transport(&store, &operation.operation_id, error)
                    .await);
            }
            Err(error) => {
                return Err(self
                    .reject_before_transport(&store, &operation.operation_id, error)
                    .await);
            }
        }

        // Running requests own a pre-send lease in the same transaction as
        // enqueue. More than one request may therefore be reserved safely, but
        // only the ordered head may cross the transport boundary. Renew while
        // waiting so registration recovery cannot mistake a live request for
        // a dead one and deliver it behind this caller's back.
        let mut order_deadline = tokio::time::Instant::now() + LIVE_DELIVERY_ORDER_TIMEOUT;
        loop {
            if let Err(error) = store
                .renew_claim(&operation.operation_id, owner, LIVE_DELIVERY_CLAIM_TTL_SECS)
                .await
            {
                return Err(self
                    .reject_before_transport(
                        &store,
                        &operation.operation_id,
                        RunningAgentError::Transport(error.to_string()),
                    )
                    .await);
            }
            let entered_transport = match store
                .mark_in_flight_if_ordered(
                    &operation.operation_id,
                    owner,
                    LIVE_DELIVERY_CLAIM_TTL_SECS,
                )
                .await
            {
                Ok(entered) => entered,
                Err(error) => {
                    return Err(self
                        .reject_before_transport(
                            &store,
                            &operation.operation_id,
                            RunningAgentError::Transport(error.to_string()),
                        )
                        .await);
                }
            };
            if entered_transport {
                break;
            }

            let head = match store.next_unresolved_for_session(&operation.session_id).await {
                Ok(head) => head,
                Err(error) => {
                    return Err(self
                        .reject_before_transport(
                            &store,
                            &operation.operation_id,
                            RunningAgentError::Transport(error.to_string()),
                        )
                        .await);
                }
            };
            if let Some(head) = head {
                if head.operation_id == operation.operation_id {
                    let error = RunningAgentError::Transport(format!(
                        "delivery operation {} retained its claim but could not enter transport",
                        operation.operation_id
                    ));
                    return Err(self
                        .reject_before_transport(&store, &operation.operation_id, error)
                        .await);
                }
                let needs_finalization = head.state == SessionDeliveryState::Acknowledged
                    || (head.state == SessionDeliveryState::Reconciled
                        && head.reconciliation_outcome.as_deref() == Some("delivered"));
                if needs_finalization {
                    let Some(session_store) = session_store else {
                        let error = RunningAgentError::Transport(format!(
                            "earlier delivery operation {} requires DB-only finalization",
                            head.operation_id
                        ));
                        return Err(self
                            .reject_before_transport(&store, &operation.operation_id, error)
                            .await);
                    };
                    if let Err(error) =
                        finalize_stored_operation(&store, session_store, &head.operation_id).await
                    {
                        return Err(self
                            .reject_before_transport(&store, &operation.operation_id, error)
                            .await);
                    }
                    continue;
                }
                // An earlier operation in transport is being delivered: a
                // recorder holds it for the agent's prompt boundary for up to
                // `RECORDER_PROMPT_HOLD`, renewing its lease. Wait for it as
                // long as it is in flight; the timeout counts only the time
                // the queue is not moving. A head whose owner died loses its
                // lease and is recovered by `next_unresolved_for_session`.
                if head.state == SessionDeliveryState::InFlight {
                    order_deadline = tokio::time::Instant::now() + LIVE_DELIVERY_ORDER_TIMEOUT;
                }
                if head.state == SessionDeliveryState::Uncertain {
                    let error = RunningAgentError::not_running(format!(
                        "delivery operation {} is blocked by uncertain earlier operation {}",
                        operation.operation_id, head.operation_id
                    ));
                    return Err(self
                        .reject_before_transport(&store, &operation.operation_id, error)
                        .await);
                }
            }

            if tokio::time::Instant::now() >= order_deadline {
                let error = RunningAgentError::not_running(format!(
                    "delivery operation {} timed out waiting for the earlier ordered input",
                    operation.operation_id
                ));
                return Err(self
                    .reject_before_transport(&store, &operation.operation_id, error)
                    .await);
            }
            tokio::time::sleep(LIVE_DELIVERY_ORDER_POLL).await;
        }

        // ANC-AREQ7: another agent's or Agent Harbor's message to a session
        // with an active notification channel travels on that channel. The
        // operation is acknowledged with no keystrokes; its finalization
        // publishes the `session.messaged` pointer
        // (`crate::inbound_messages`), and the agent reads the text with
        // `ah session delivery`. A human's prompt stays a turn.
        if let Some(session_store) = session_store {
            if crate::inbound_messages::channel_sender(&operation).is_some()
                && session_store
                    .session_has_active_channel(&operation.org_id, &operation.session_id)
                    .await
            {
                tracing::info!(
                    operation_id = %operation.operation_id,
                    session_id = %operation.session_id,
                    "the session's notification channel is attached; the message goes on it, \
                     not into the terminal"
                );
                // The evidence is the route: the pointer is published only
                // for a row that says `channel`, so the two are written
                // together. Nothing has reached the agent yet, so a write
                // that fails falls through to typing the message, unless
                // this request no longer owns the operation.
                match store
                    .mark_acknowledged_with_evidence(
                        &operation.operation_id,
                        owner,
                        ah_local_db::DELIVERY_EVIDENCE_CHANNEL,
                    )
                    .await
                {
                    Ok(()) => return Ok(()),
                    Err(error @ SessionDeliveryStoreError::ClaimLost { .. }) => {
                        return Err(RunningAgentError::Transport(format!(
                            "operation {} was routed to the session's notification channel, \
                             but this request no longer owns it: {error}",
                            operation.operation_id
                        )));
                    }
                    Err(error) => tracing::warn!(
                        operation_id = %operation.operation_id,
                        session_id = %operation.session_id,
                        %error,
                        "could not record the channel route; typing the message instead"
                    ),
                }
            }
        }

        match controller
            .send_prompt_operation(&operation.session_id, &operation.operation_id, message)
            .await
        {
            Ok(()) => {
                record_evidence(
                    &store,
                    &operation.operation_id,
                    ah_local_db::DELIVERY_EVIDENCE_STRUCTURED,
                )
                .await;
                store
                    .mark_acknowledged(&operation.operation_id, owner)
                    .await
                    .map_err(|error| {
                        RunningAgentError::Transport(format!(
                            "consumer acknowledged operation {}, but recording the acknowledgement failed: {error}",
                            operation.operation_id
                        ))
                    })
            }
            Err(
                error @ ah_core::structured_prompt::StructuredPromptDeliveryError::Unavailable {
                    ..
                },
            ) => {
                // The session's recorder types the message at the agent's
                // prompt boundary, through the notification channel's gate,
                // and confirms the submit (`specs/Session-Lifecycle.md`
                // § Unified Delivery). Its answer decides the operation.
                if let Some(result) =
                    self.deliver_at_boundary(controller, &store, &operation, owner, message).await
                {
                    return result;
                }
                // Delivery is liveness-agnostic: a `Live` session with no
                // registered structured-prompt consumer is still reachable
                // through the PTY that wraps its TUI, so the input goes there
                // instead of being refused.
                //
                // This transport is byte-level and fire-and-forget. A
                // successful write to the recorder *is* the delivery; unlike
                // `SendPromptOperation` nothing acknowledges that the agent
                // consumed it, so `delivered` here means "handed to the
                // terminal", not "turned into an agent turn".
                match controller.inject_message(&operation.session_id, message).await {
                    Ok(()) => {
                        tracing::info!(
                            operation_id = %operation.operation_id,
                            session_id = %operation.session_id,
                            transport_error = %error,
                            "no structured prompt consumer and no recorder that types at the \
                             boundary; written to the session terminal, unconfirmed"
                        );
                        record_evidence(
                            &store,
                            &operation.operation_id,
                            ah_local_db::DELIVERY_EVIDENCE_TERMINAL_UNVERIFIED,
                        )
                        .await;
                        store.mark_acknowledged(&operation.operation_id, owner).await.map_err(
                            |db_error| {
                                RunningAgentError::Transport(format!(
                                    "terminal delivery of operation {} succeeded, but recording it failed: {db_error}",
                                    operation.operation_id
                                ))
                            },
                        )
                    }
                    Err(terminal_error) => {
                        // Neither transport exists for a session the store
                        // still reports as running. Report both causes rather
                        // than dropping the input silently.
                        let detail =
                            format!("{error}; terminal delivery also failed: {terminal_error}");
                        store
                            .mark_rejected(&operation.operation_id, owner, &detail)
                            .await
                            .map_err(|db_error| {
                                RunningAgentError::Transport(format!(
                                    "{detail}; failed to record the rejection: {db_error}"
                                ))
                            })?;
                        Err(RunningAgentError::not_supported(detail))
                    }
                }
            }
            Err(
                error @ ah_core::structured_prompt::StructuredPromptDeliveryError::Rejected {
                    ..
                },
            ) => {
                // A registered consumer that explicitly refuses the frame is a
                // real refusal, not an absent transport, so it is not retried
                // through the terminal.
                store
                    .mark_rejected(&operation.operation_id, owner, &error.to_string())
                    .await
                    .map_err(|db_error| {
                        RunningAgentError::Transport(format!(
                            "{error}; failed to record explicit rejection: {db_error}"
                        ))
                    })?;
                Err(map_structured_prompt_delivery_error(error))
            }
            Err(error) => {
                store
                    .mark_uncertain(&operation.operation_id, owner, &error.to_string())
                    .await
                    .map_err(|db_error| {
                        RunningAgentError::Transport(format!(
                            "{error}; failed to quarantine ambiguous delivery: {db_error}"
                        ))
                    })?;
                Err(map_structured_prompt_delivery_error(error))
            }
        }
    }

    async fn finalize(&self) -> RunningAgentResult<bool> {
        let operation = self.stored_operation()?;
        let store = self.store()?;
        if store
            .get(&operation.operation_id)
            .await
            .map_err(|error| RunningAgentError::Transport(error.to_string()))?
            .is_some_and(|operation| operation.state == SessionDeliveryState::Delivered)
        {
            return Ok(false);
        }
        store
            .finalize(&operation.operation_id)
            .await
            .map(|result| result.newly_finalized)
            .map_err(|error| RunningAgentError::Transport(error.to_string()))
    }
}

async fn enqueue_claimed_stable_retry(
    store: &SessionDeliveryStore<'_>,
    mut input: NewSessionDelivery,
    owner: &str,
) -> Result<SessionDeliveryOperation, SessionDeliveryStoreError> {
    match store.enqueue_claimed(&input, owner, LIVE_DELIVERY_CLAIM_TTL_SECS).await {
        Ok(operation) => Ok(operation),
        Err(error @ SessionDeliveryStoreError::Invalid(_)) => {
            // Two exact callers can both observe the operation as absent and
            // generate different wall-clock history before either append
            // commits. The journal correctly rejects that stale event vector;
            // reload the winning immutable reservation and retry only when the
            // complete caller-controlled identity is otherwise exact.
            let existing = store.get(&input.operation_id).await?;
            if let Some(existing) = existing {
                if existing.session_id == input.session_id
                    && existing.org_id == input.org_id
                    && existing.message == input.message
                    && existing.idempotency_key == input.idempotency_key
                    && existing.completion.retry_compatible(&input.completion)
                {
                    input.events = existing.events;
                    return store
                        .enqueue_claimed(&input, owner, LIVE_DELIVERY_CLAIM_TTL_SECS)
                        .await;
                }
            }
            Err(error)
        }
        Err(error) => Err(error),
    }
}

async fn project_finalized_operation(
    store: &SessionDeliveryStore<'_>,
    session_store: &Arc<dyn SessionStore>,
    operation: &SessionDeliveryOperation,
) -> RunningAgentResult<()> {
    let operation_id = operation.operation_id.clone();
    let projection_lock = delivery_projection_lock(&operation_id).await;
    let projection_guard = projection_lock.lock().await;
    let result = project_finalized_operation_locked(store, session_store, &operation_id).await;
    drop(projection_guard);
    remove_idle_delivery_projection_lock(&operation_id, &projection_lock).await;
    result
}

async fn project_finalized_operation_locked(
    store: &SessionDeliveryStore<'_>,
    session_store: &Arc<dyn SessionStore>,
    operation_id: &str,
) -> RunningAgentResult<()> {
    // A caller may have waited behind another foreground/recovery projection.
    // Reload under the process-wide operation gate so a stale snapshot cannot
    // publish again after the first caller committed the durable checkpoint.
    let operation = store
        .get(operation_id)
        .await
        .map_err(|error| RunningAgentError::Transport(error.to_string()))?
        .ok_or_else(|| {
            RunningAgentError::Transport(format!(
                "delivery operation {operation_id} disappeared before projection"
            ))
        })?;
    // The database checkpoint, not process-local cache membership, is the
    // cross-restart exactly-once boundary. An exact stable-id retry can load a
    // terminal operation after a different server process already completed
    // its cache/AHR/broadcast projection; replaying it here would publish the
    // same user turn again in the new process.
    if operation.projection_completed_at.is_some() {
        return Ok(());
    }
    let events = store
        .projection_events(&operation.operation_id)
        .await
        .map_err(|error| RunningAgentError::Transport(error.to_string()))?;
    if events.len() != operation.events.len() {
        return Err(RunningAgentError::Transport(format!(
            "delivery operation {} committed {} of {} projection events",
            operation.operation_id,
            events.len(),
            operation.events.len()
        )));
    }
    for (index, projected) in events.into_iter().enumerate() {
        if projected.event != operation.events[index] {
            return Err(RunningAgentError::Transport(format!(
                "delivery operation {} event {index} changed after finalization",
                operation.operation_id
            )));
        }
        let event =
            serde_json::from_str::<SessionEvent>(&projected.event.payload).map_err(|error| {
                RunningAgentError::Transport(format!(
                    "failed to decode finalized delivery event for projection: {error}"
                ))
            })?;
        session_store
            .project_persisted_delivery_event(
                &operation.session_id,
                &operation.org_id,
                projected.sequence,
                &operation.operation_id,
                index,
                event,
            )
            .await
            .map_err(|error| RunningAgentError::Transport(error.to_string()))?;
    }
    // Agent Notification Channel M7, class 3: every finalization path
    // converges here, so this is the one place a delivered feedback answer or
    // Manager correction becomes a pointer on the recipient's notification
    // queue. Before the checkpoint, so a crash in between re-publishes on the
    // recovery replay — which refreshes the same entry in place — instead of
    // losing the pointer.
    session_store.publish_delivered_inbound_message(&operation).await;
    store
        .mark_projection_completed(&operation.operation_id)
        .await
        .map_err(|error| RunningAgentError::Transport(error.to_string()))?;
    session_store
        .clear_persisted_delivery_publications(&operation.operation_id)
        .await;
    // The message reached its agent: a session's origin tells the hub that
    // relayed it (`direct_upstream`), once, after the checkpoint.
    if operation.prompt_status() != ah_local_db::PromptStatus::Accepted {
        session_store.notify_prompt_status(crate::models::PromptStatusChange {
            org_id: operation.org_id.clone(),
            session_id: operation.session_id.clone(),
            operation_id: operation.operation_id.clone(),
            prompt_status: operation.prompt_status(),
        });
    }
    Ok(())
}

async fn finalize_stored_operation(
    store: &SessionDeliveryStore<'_>,
    session_store: &Arc<dyn SessionStore>,
    operation_id: &str,
) -> RunningAgentResult<()> {
    let result = store
        .finalize(operation_id)
        .await
        .map_err(|error| RunningAgentError::Transport(error.to_string()))?;
    project_finalized_operation(store, session_store, &result.operation).await?;
    Ok(())
}

/// Apply an evidence-backed operator decision to an ambiguous delivery.
///
/// The store commits the decision together with its audit record. A delivered
/// outcome then performs DB-only source/history finalization; a not-delivered
/// outcome remains available for an explicit stable-ID retry by the original
/// suggestion or feedback workflow.
pub(crate) async fn reconcile_session_delivery_operation(
    session_store: &Arc<dyn SessionStore>,
    operation_id: &str,
    session_id: &str,
    org_id: &str,
    delivered: bool,
    evidence: &str,
    actor: &str,
) -> RunningAgentResult<SessionDeliveryOperation> {
    let store = session_store.session_delivery_store(org_id).ok_or_else(|| {
        RunningAgentError::not_supported(
            "session delivery reconciliation requires the durable inbox",
        )
    })?;
    let reconciled = store
        .reconcile(operation_id, session_id, org_id, delivered, evidence, actor)
        .await
        .map_err(|error| RunningAgentError::Transport(error.to_string()))?;
    if delivered {
        finalize_stored_operation(&store, session_store, operation_id).await?;
        return store
            .get_for_session(operation_id, session_id, org_id)
            .await
            .map_err(|error| RunningAgentError::Transport(error.to_string()))?
            .ok_or_else(|| {
                RunningAgentError::Transport(format!(
                    "reconciled operation {operation_id} disappeared"
                ))
            });
    }
    Ok(reconciled)
}

/// Replay SQL-committed delivery history that did not reach its secondary
/// projection checkpoint before a prior process stopped.
pub(crate) async fn recover_unprojected_delivery_history(
    session_store: &Arc<dyn SessionStore>,
) -> RunningAgentResult<usize> {
    let store = session_store.session_delivery_worker_store().ok_or_else(|| {
        RunningAgentError::not_supported(
            "session delivery recovery requires an explicit background-worker store",
        )
    })?;
    // Run the lease state machine on the same startup/periodic cadence as
    // projection replay. This turns abandoned request claims into terminal
    // rejections and quarantines post-send crashes even when no foreground
    // caller happens to poll or enqueue another operation.
    store
        .recover_stale_claims()
        .await
        .map_err(|error| RunningAgentError::Transport(error.to_string()))?;
    for operation in store
        .list_ready_to_finalize()
        .await
        .map_err(|error| RunningAgentError::Transport(error.to_string()))?
    {
        store
            .finalize(&operation.operation_id)
            .await
            .map_err(|error| RunningAgentError::Transport(error.to_string()))?;
    }
    let operations = store
        .list_unprojected_delivered()
        .await
        .map_err(|error| RunningAgentError::Transport(error.to_string()))?;
    let count = operations.len();
    for operation in operations {
        project_finalized_operation(&store, session_store, &operation).await?;
    }
    Ok(count)
}

/// Atomically publish `Running` at the durable inbox boundary and then append
/// the matching canonical status event. The SQL transition happens inside
/// [`SessionDeliveryStore`] under the same session-row lock as enqueue. It
/// therefore has to precede event projection; trying to route the already
/// updated row back through `SessionStore::update_session` suppresses the event
/// as a no-op, leaving event-based REST reconciliation stuck at `Resuming`.
async fn activate_session_and_project_status(
    store: &SessionDeliveryStore<'_>,
    session_store: &Arc<dyn SessionStore>,
    session_id: &str,
) -> RunningAgentResult<bool> {
    let activated = store
        .activate_session_if_queue_empty(session_id)
        .await
        .map_err(|error| RunningAgentError::Transport(error.to_string()))?;
    if activated {
        session_store
            .add_session_event(
                session_id,
                SessionEvent::status(
                    SessionStatus::Running,
                    chrono::Utc::now().timestamp_millis().max(0) as u64,
                ),
            )
            .await
            .map_err(|error| RunningAgentError::Transport(error.to_string()))?;
    }
    Ok(activated)
}

#[async_trait]
impl SessionInbox for RestSessionInbox {
    async fn enqueue(
        &self,
        session_id: &str,
        message: &str,
    ) -> RunningAgentResult<Option<SessionLiveness>> {
        let store = self.store()?;
        let generated_events = self.durable_events(message)?;
        // Retry callers regenerate wall-clock lifecycle metadata. Once a
        // stable operation exists, keep its complete event payload byte-for-
        // byte while the store independently rejects changes to session,
        // tenant, message, or source decision fields.
        let (events, events_frozen) = match store
            .get(&self.operation_id)
            .await
            .map_err(|error| RunningAgentError::Transport(error.to_string()))?
        {
            Some(existing)
                if existing.session_id == session_id
                    && existing.org_id == self.org_id
                    && existing.message == message
                    && existing.completion.retry_compatible(&self.completion) =>
            {
                (existing.events, true)
            }
            _ => (generated_events, false),
        };
        let operation = enqueue_claimed_stable_retry(
            &store,
            NewSessionDelivery {
                operation_id: self.operation_id.clone(),
                session_id: session_id.to_string(),
                org_id: self.org_id.clone(),
                message: message.to_string(),
                idempotency_key: self.idempotency_key.clone(),
                events,
                completion: self.completion.clone(),
            },
            &self.claim_owner,
        )
        .await
        .map_err(|error| match error {
            // This logical source is already reserved with immutable
            // delivery input. No transport occurred for this caller, so a
            // collision is a decision conflict rather than a database
            // failure or an ambiguous delivery outcome.
            SessionDeliveryStoreError::Invalid(detail) => RunningAgentError::not_running(format!(
                "durable delivery reservation conflict: {detail}"
            )),
            error => RunningAgentError::Transport(error.to_string()),
        })?;
        let liveness = operation.enqueued_status.as_deref().map(|status| match status {
            "running" => SessionLiveness::Live,
            "resuming" | "provisioning" => SessionLiveness::Resuming,
            _ => SessionLiveness::Dormant,
        });
        *self.operation.lock().map_err(|error| {
            RunningAgentError::Transport(format!("durable inbox state lock was poisoned: {error}"))
        })? = Some(operation);
        self.events_frozen.store(events_frozen, Ordering::Release);
        Ok(liveness)
    }
}

/// Resume hook for a dormant REST session.
///
/// Persists the session as `Running` (so the executor/dispatcher resumes it),
/// returns the live handle the `Session` adopts. The outer delivery boundary
/// records the message after the route succeeds, preserving deliverer-specific
/// attribution and lifecycle-before-message ordering.
///
/// When a [`ProductionResumeMachinery`] is attached (Session-Lifecycle **M2**)
/// the handle is materialized by the production continuation recipe
/// (`SessionForker` + the agent's adapter check + per-agent resume flags +
/// snapshot restore) *before* the status/history bookkeeping, and adopted under
/// the same session id. Without a machinery the M1 minimal handle
/// ([`LiveAgentBridge`]) is used.
pub struct RestSessionResumer {
    session_store: Arc<dyn SessionStore>,
    controller: Arc<dyn TaskController>,
    org_id: String,
    inbox: Option<RestSessionInbox>,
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
            org_id: inbox.org_id.clone(),
            inbox: Some(inbox),
            machinery: None,
        }
    }

    /// Build the no-new-input continuation form over the same durable queue.
    /// Callers may attach custom production machinery with [`Self::with_machinery`].
    pub fn continuation(
        session_store: Arc<dyn SessionStore>,
        controller: Arc<dyn TaskController>,
        org_id: String,
    ) -> Self {
        Self {
            session_store,
            controller,
            org_id,
            inbox: None,
            machinery: None,
        }
    }

    /// Attach the **M2** production resume machinery. When present, `resume`
    /// runs the full continuation recipe to materialize the fresh handle.
    pub fn with_machinery(mut self, machinery: Arc<ProductionResumeMachinery>) -> Self {
        self.machinery = Some(machinery);
        self
    }

    /// Record `workspace` as the session's workspace (its mount path), when
    /// it is not already.
    async fn record_resumed_workspace(
        &self,
        session_id: &str,
        workspace: &std::path::Path,
    ) -> anyhow::Result<()> {
        let mount = workspace.to_string_lossy().into_owned();
        let Some(mut session) = self.session_store.get_session(session_id).await? else {
            anyhow::bail!("session {session_id} disappeared while it was resumed");
        };
        if session.session.workspace.mount_path != mount {
            session.session.workspace.mount_path = mount;
            self.session_store.update_session(session_id, &session).await?;
        }
        Ok(())
    }

    /// Materialize the resumed handle: the production continuation recipe when a
    /// machinery is attached (M2), otherwise the M1 minimal live bridge.
    async fn materialize_handle(
        &self,
        session_id: &str,
        queued: &[String],
        previous_status: SessionStatus,
    ) -> RunningAgentResult<SharedRunningAgent> {
        // `Session::liveness` and process materialization are separated by an
        // await boundary. Re-check before invoking either controller-owned or
        // local-fork resume machinery. A mismatch here is definitively
        // pre-transport, so callers may surface a retryable routing conflict;
        // failures after this point remain ambiguous and must never fall back
        // to live injection.
        let current_status = self
            .session_store
            .get_session(session_id)
            .await
            .map_err(|error| RunningAgentError::Transport(error.to_string()))?
            .ok_or_else(|| {
                RunningAgentError::not_running(format!(
                    "session {session_id} disappeared before dormant resume"
                ))
            })?
            .session
            .status;
        if current_status != SessionStatus::Resuming {
            return Err(RunningAgentError::not_running(format!(
                "session {session_id} changed to {current_status} after reserving dormant resume"
            )));
        }

        let Some(machinery) = self.machinery.as_ref() else {
            let mut internal = self
                .session_store
                .get_session(session_id)
                .await
                .map_err(|error| RunningAgentError::Transport(error.to_string()))?
                .ok_or_else(|| RunningAgentError::not_running("session disappeared"))?;
            if let Err(error) = self.controller.resume_task(session_id).await {
                internal.session.status = previous_status;
                let restore = self.session_store.update_session(session_id, &internal).await;
                return Err(RunningAgentError::Transport(match restore {
                    Ok(()) => error.to_string(),
                    Err(restore) => format!("{error}; failed to restore status: {restore}"),
                }));
            }
            let structured_prompt = self.controller.structured_prompt_ready(session_id).await;
            return Ok(Arc::new(LiveAgentBridge::new(
                session_id,
                self.controller.clone(),
                true,
                structured_prompt,
            )) as SharedRunningAgent);
        };

        // Resolve the durable state the production recipe reconstructs from.
        let internal = self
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
        let reservation = match machinery.reserve(session_id).await {
            // The session itself may not run again: no recipe of it is under
            // way, so its status goes back to what it was.
            Err(error @ RunningAgentError::NotSupported(_)) => {
                let mut restored = internal;
                restored.session.status = previous_status;
                if let Err(restore) = self.session_store.update_session(session_id, &restored).await
                {
                    tracing::warn!(
                        %session_id,
                        %restore,
                        "the status of a session whose resume was refused could not be restored"
                    );
                }
                return Err(error);
            }
            reserved => reserved?,
        };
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
        match machinery.resume_reserved_with_restore(ctx, reservation).await {
            Ok(ResumeOutcome {
                handle,
                restore_events,
                workspace_path,
            }) => {
                // The resumed process runs in the workspace the resume
                // branched: it becomes the session's, so the next resume
                // continues from it rather than from the one before, and the
                // session's completion criteria judge what the resumed turn
                // wrote (Task-Completion-Criteria.md TCC-AREQ3).
                if let Some(workspace_path) = workspace_path {
                    if let Err(error) =
                        self.record_resumed_workspace(session_id, &workspace_path).await
                    {
                        let stop_error = handle.stop().await.err();
                        return Err(RunningAgentError::Transport(format!(
                            "failed to record the resumed session's workspace: {error}{}",
                            stop_error
                                .map(|stop| format!("; runtime stop failed: {stop}"))
                                .unwrap_or_else(|| "; runtime stopped".to_string())
                        )));
                    }
                }
                // A restore by prompt replay is recorded on the session
                // (`contextReconstruction: "replay"` and its warning), with
                // the launched marker, before the resumed handle is adopted.
                let mut persisted = Ok(());
                for event in restore_events.into_iter().chain(std::iter::once(
                    resume_attempt_marker(RESUME_ATTEMPT_LAUNCHED, &resume_generation),
                )) {
                    persisted = self.session_store.add_session_event(session_id, event).await;
                    if persisted.is_err() {
                        break;
                    }
                }
                if let Err(marker_error) = persisted {
                    let stop_error = handle.stop().await.err();
                    return Err(RunningAgentError::Transport(match stop_error {
                        Some(stop_error) => format!(
                            "failed to persist the launched resume generation or its restore \
                             record: {marker_error}; runtime/ZFS cleanup failed: {stop_error}"
                        ),
                        None => format!(
                            "failed to persist the launched resume generation or its restore \
                             record: {marker_error}; runtime stopped"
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

/// Make sure the log holds a `resuming` status event for a reservation made
/// at `reserved_at` (ms), appending one when `update_session` did not.
///
/// The log's start of the new execution must precede the row's `running`:
/// start-up reconciliation settles a `running` row from its latest status
/// event only when no start or revival is newer
/// (`startup_reconciliation::ended_by_events`), so a daemon that stops between
/// activation's row write and its `running` event would otherwise put the
/// resumed row back to the previous execution's `stopped` / `completed`.
/// `update_session` appends the status event only when the session is in its
/// cache, which it is not for a session last touched before a restart.
async fn record_resume_reservation(
    session_store: &Arc<dyn SessionStore>,
    session_id: &str,
    reserved_at: u64,
) -> RunningAgentResult<()> {
    let history = session_store
        .get_session_events(session_id)
        .await
        .map_err(|error| RunningAgentError::Transport(error.to_string()))?;
    let recorded = history.iter().rev().find_map(|event| match event {
        SessionEvent::Status(status) => Some(status),
        _ => None,
    });
    if recorded.is_some_and(|status| {
        status.status == SessionStatus::Resuming && status.timestamp >= reserved_at
    }) {
        return Ok(());
    }
    session_store
        .add_session_event(
            session_id,
            SessionEvent::status(
                SessionStatus::Resuming,
                chrono::Utc::now().timestamp_millis().max(0) as u64,
            ),
        )
        .await
        .map_err(|error| RunningAgentError::Transport(error.to_string()))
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

/// Give a freshly launched ACP process a bounded opportunity to register its
/// structured prompt consumer. The subsequent authoritative send still runs
/// when the snapshot remains false: it closes the final registration race and
/// records a stable explicit rejection if no consumer exists.
async fn await_resume_prompt_registration(
    controller: &dyn TaskController,
    session_id: &str,
) -> bool {
    let deadline = tokio::time::Instant::now() + RESUME_PROMPT_REGISTRATION_TIMEOUT;
    loop {
        if controller.structured_prompt_ready(session_id).await {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(RESUME_PROMPT_REGISTRATION_POLL).await;
    }
}

#[async_trait]
impl SessionResumer for RestSessionResumer {
    async fn resume(&self, session_id: &str) -> RunningAgentResult<SharedRunningAgent> {
        let store = self.session_store.session_delivery_store(&self.org_id).ok_or_else(|| {
            RunningAgentError::not_supported(
                "session resume requires a database-backed durable inbox",
            )
        })?;
        let previous_status = if let Some(inbox) = self.inbox.as_ref() {
            inbox
                .stored_operation()?
                .enqueued_status
                .as_deref()
                .map(persisted_session_status)
                .transpose()?
                .unwrap_or(SessionStatus::Paused)
        } else {
            let mut current = self
                .session_store
                .get_session(session_id)
                .await
                .map_err(|error| RunningAgentError::Transport(error.to_string()))?
                .ok_or_else(|| RunningAgentError::not_running("session disappeared"))?;
            let previous = current.session.status.clone();
            if previous.liveness() != ah_rest_api_contract::SessionLiveness::Dormant {
                return Err(RunningAgentError::not_running(format!(
                    "session {session_id} changed to {previous} before explicit resume"
                )));
            }
            let reserved_at = chrono::Utc::now().timestamp_millis().max(0) as u64;
            current.session.status = SessionStatus::Resuming;
            self.session_store
                .update_session(session_id, &current)
                .await
                .map_err(|error| RunningAgentError::Transport(error.to_string()))?;
            record_resume_reservation(&self.session_store, session_id, reserved_at).await?;
            previous
        };
        // A request that initiated Dormant -> Resuming owns only its primary
        // operation until that operation crosses the transport boundary. This
        // keeps later, independently accepted queued inputs recoverable while a
        // cancelled initiating request expires to `rejected` under the same
        // `rest-delivery-*` rule as a live request. A no-input continuation is
        // background work and may claim the complete pending batch.
        let local_materializer_consumes_initial = self.machinery.is_some();
        let (owner, initial) = if let Some(inbox) = self.inbox.as_ref() {
            let primary = inbox.stored_operation()?;
            let owner = inbox.claim_owner.clone();
            let claim = store
                .claim(&primary.operation_id, &owner, LIVE_DELIVERY_CLAIM_TTL_SECS)
                .await
                .map_err(|error| RunningAgentError::Transport(error.to_string()))?;
            let operation = match claim {
                SessionDeliveryClaim::Send(operation) => operation,
                SessionDeliveryClaim::Finalize(operation) => {
                    finalize_stored_operation(&store, &self.session_store, &operation.operation_id)
                        .await?;
                    return Ok(Arc::new(LiveAgentBridge::new(
                        session_id,
                        self.controller.clone(),
                        false,
                        false,
                    )) as SharedRunningAgent);
                }
                SessionDeliveryClaim::AlreadyDelivered(_) => {
                    return Ok(Arc::new(LiveAgentBridge::new(
                        session_id,
                        self.controller.clone(),
                        false,
                        false,
                    )) as SharedRunningAgent);
                }
                SessionDeliveryClaim::Uncertain(operation) => {
                    return Err(RunningAgentError::Transport(format!(
                        "operation {} has an uncertain outcome and requires reconciliation",
                        operation.operation_id
                    )));
                }
                SessionDeliveryClaim::Busy(operation) => {
                    return Err(RunningAgentError::not_running(format!(
                        "delivery operation {} is owned by another worker",
                        operation.operation_id
                    )));
                }
                SessionDeliveryClaim::BlockedByEarlierOperation(operation) => {
                    return Err(RunningAgentError::not_running(format!(
                        "delivery operation {} is waiting behind an earlier ordered input",
                        operation.operation_id
                    )));
                }
            };
            (owner, vec![operation])
        } else {
            let owner = format!("session-materializer-{}", uuid::Uuid::new_v4());
            let initial = if local_materializer_consumes_initial {
                store
                    .claim_pending_batch(session_id, &owner, LIVE_DELIVERY_CLAIM_TTL_SECS)
                    .await
                    .map_err(|error| RunningAgentError::Transport(error.to_string()))?
            } else {
                store
                    .claim_next_pending_through(
                        session_id,
                        &owner,
                        LIVE_DELIVERY_CLAIM_TTL_SECS,
                        i64::MAX,
                    )
                    .await
                    .map_err(|error| RunningAgentError::Transport(error.to_string()))?
                    .into_iter()
                    .collect()
            };
            (owner, initial)
        };

        // `Session` emitted its Dormant -> Resuming lifecycle event immediately
        // before invoking this hook. Persist that event in the first operation
        // before any materialization side effect.
        if let Some(inbox) = self.inbox.as_ref() {
            let primary = inbox.stored_operation()?;
            if matches!(
                primary.state,
                SessionDeliveryState::Pending | SessionDeliveryState::Claimed
            ) {
                let primary_events = match inbox.durable_events(&primary.message) {
                    Ok(events) => events,
                    Err(error) => {
                        return Err(inbox
                            .reject_before_transport(&store, &primary.operation_id, error)
                            .await);
                    }
                };
                if let Err(error) =
                    store.replace_events(&primary.operation_id, &owner, &primary_events).await
                {
                    return Err(inbox
                        .reject_before_transport(
                            &store,
                            &primary.operation_id,
                            RunningAgentError::Transport(error.to_string()),
                        )
                        .await);
                }
                inbox.events_frozen.store(true, Ordering::Release);
            }
        }

        let queued = initial.iter().map(|operation| operation.message.clone()).collect::<Vec<_>>();
        if local_materializer_consumes_initial {
            for operation in &initial {
                store
                    .mark_in_flight(&operation.operation_id, &owner)
                    .await
                    .map_err(|error| RunningAgentError::Transport(error.to_string()))?;
            }
        }

        // Materialize the fresh handle. Local fork/import injects this exact
        // ordered batch at launch; controller-owned runtimes receive the same
        // stable operations immediately after resume.
        let handle =
            match self.materialize_handle(session_id, &queued, previous_status.clone()).await {
                Ok(handle) => handle,
                Err(error) => {
                    // A resume refused before anything was launched
                    // (`NotSupported`, e.g. a generic ACP agent that cannot
                    // load its session) delivered nothing: the operations are
                    // rejected, not uncertain.
                    if matches!(error, RunningAgentError::NotSupported(_)) {
                        for operation in &initial {
                            let _ = store
                                .mark_rejected(&operation.operation_id, &owner, &error.to_string())
                                .await;
                        }
                    } else if local_materializer_consumes_initial {
                        for operation in &initial {
                            let _ = store
                                .mark_uncertain(&operation.operation_id, &owner, &error.to_string())
                                .await;
                        }
                    } else if self.inbox.is_some() {
                        for operation in &initial {
                            let _ = store
                                .reject_claim_before_transport(
                                    &operation.operation_id,
                                    &owner,
                                    &error.to_string(),
                                )
                                .await;
                        }
                    }
                    return Err(error);
                }
            };

        let drain_result: RunningAgentResult<()> = async {
            if !local_materializer_consumes_initial && !initial.is_empty() {
                let _ =
                    await_resume_prompt_registration(self.controller.as_ref(), session_id).await;
            }
            for operation in &initial {
                if local_materializer_consumes_initial {
                    store
                        .mark_acknowledged(&operation.operation_id, &owner)
                        .await
                        .map_err(|error| RunningAgentError::Transport(error.to_string()))?;
                } else {
                    consume_claimed_operation(&store, self.controller.as_ref(), operation, &owner)
                        .await?;
                }
                finalize_stored_operation(&store, &self.session_store, &operation.operation_id)
                    .await?;
            }

            // Keep draining until activation and enqueue share an empty-queue
            // cut. An input appended during Resuming either joins one of these
            // batches or observes Running and takes the live route itself.
            loop {
                let owner = format!("session-materializer-{}", uuid::Uuid::new_v4());
                let batch: Vec<_> = store
                    .claim_next_pending_through(
                        session_id,
                        &owner,
                        LIVE_DELIVERY_CLAIM_TTL_SECS,
                        i64::MAX,
                    )
                    .await
                    .map_err(|error| RunningAgentError::Transport(error.to_string()))?
                    .into_iter()
                    .collect();
                if !batch.is_empty() {
                    let _ =
                        await_resume_prompt_registration(self.controller.as_ref(), session_id).await;
                }
                for operation in &batch {
                    consume_claimed_operation(&store, self.controller.as_ref(), operation, &owner)
                        .await?;
                    finalize_stored_operation(&store, &self.session_store, &operation.operation_id)
                        .await?;
                }
                if !batch.is_empty() {
                    continue;
                }

                let unresolved = store
                    .next_unresolved_for_session(session_id)
                    .await
                    .map_err(|error| RunningAgentError::Transport(error.to_string()))?;
                if let Some(operation) = unresolved {
                    match operation.state {
                        SessionDeliveryState::Acknowledged => {
                            finalize_stored_operation(
                                &store,
                                &self.session_store,
                                &operation.operation_id,
                            )
                            .await?;
                            continue;
                        }
                        SessionDeliveryState::Reconciled
                            if operation.reconciliation_outcome.as_deref()
                                == Some("delivered") =>
                        {
                            finalize_stored_operation(
                                &store,
                                &self.session_store,
                                &operation.operation_id,
                            )
                            .await?;
                            continue;
                        }
                        SessionDeliveryState::Uncertain => {
                            return Err(RunningAgentError::Transport(format!(
                                "operation {} became uncertain while resuming; reconciliation required",
                                operation.operation_id
                            )));
                        }
                        _ => {
                            tokio::task::yield_now().await;
                            continue;
                        }
                    }
                }

                if activate_session_and_project_status(
                    &store,
                    &self.session_store,
                    session_id,
                )
                .await?
                {
                    return Ok(());
                }
                // Another actor may have published Running after this
                // materializer's final empty-queue check (for example the
                // runtime registration path). Treat that as the same completed
                // activation. Spinning while the durable queue is empty would
                // strand the request forever. Any other transition is a real
                // ownership conflict and must fail before another send.
                let current_status = self
                    .session_store
                    .get_session(session_id)
                    .await
                    .map_err(|error| RunningAgentError::Transport(error.to_string()))?
                    .ok_or_else(|| RunningAgentError::not_running("session disappeared"))?
                    .session
                    .status;
                match current_status {
                    SessionStatus::Running => return Ok(()),
                    SessionStatus::Resuming => {}
                    other => {
                        return Err(RunningAgentError::not_running(format!(
                            "session {session_id} changed to {other} while activating the durable inbox"
                        )));
                    }
                }
                tokio::task::yield_now().await;
            }
        }
        .await;

        match drain_result {
            Ok(()) => Ok(handle),
            Err(error) => {
                // The fresh runtime is stopped here, so this is the only record
                // of why a resume that had already started its process ended.
                tracing::warn!(
                    %session_id,
                    %error,
                    "draining the resumed session's inbox failed; stopping the resumed runtime"
                );
                let stop_error = handle.stop().await.err();
                let restore_error = async {
                    let Some(mut current) = self.session_store.get_session(session_id).await?
                    else {
                        anyhow::bail!("session {session_id} disappeared during failed inbox drain");
                    };
                    if matches!(
                        current.session.status,
                        SessionStatus::Resuming | SessionStatus::Running
                    ) {
                        current.session.status = previous_status;
                        self.session_store.update_session(session_id, &current).await?;
                    }
                    Ok::<(), anyhow::Error>(())
                }
                .await
                .err();
                Err(RunningAgentError::Transport(format!(
                    "{error}{}{}",
                    stop_error
                        .map(|stop| format!("; resumed runtime stop failed: {stop}"))
                        .unwrap_or_default(),
                    restore_error
                        .map(|restore| format!("; dormant status restore failed: {restore}"))
                        .unwrap_or_default()
                )))
            }
        }
    }
}

async fn consume_claimed_operation(
    store: &SessionDeliveryStore<'_>,
    controller: &dyn TaskController,
    operation: &SessionDeliveryOperation,
    owner: &str,
) -> RunningAgentResult<()> {
    store
        .mark_in_flight(&operation.operation_id, owner)
        .await
        .map_err(|error| RunningAgentError::Transport(error.to_string()))?;
    match controller
        .send_prompt_operation(
            &operation.session_id,
            &operation.operation_id,
            &operation.message,
        )
        .await
    {
        Ok(()) => store
            .mark_acknowledged(&operation.operation_id, owner)
            .await
            .map_err(|error| RunningAgentError::Transport(error.to_string())),
        Err(
            error @ ah_core::structured_prompt::StructuredPromptDeliveryError::Unavailable {
                ..
            },
        )
        | Err(error @ ah_core::structured_prompt::StructuredPromptDeliveryError::Rejected { .. }) =>
        {
            store
                .mark_rejected(&operation.operation_id, owner, &error.to_string())
                .await
                .map_err(|db_error| RunningAgentError::Transport(db_error.to_string()))?;
            Err(map_structured_prompt_delivery_error(error))
        }
        Err(error) => {
            store
                .mark_uncertain(&operation.operation_id, owner, &error.to_string())
                .await
                .map_err(|db_error| RunningAgentError::Transport(db_error.to_string()))?;
            Err(map_structured_prompt_delivery_error(error))
        }
    }
}

/// Drain durable inputs when a freshly started/restarted ACP launcher registers
/// its structured consumer. This is the materializer pickup path for inputs
/// queued while the session was `Provisioning` or while the REST process was
/// down. It uses the same stable operation id and acknowledgement protocol as
/// live delivery; ambiguous outcomes stop the drain and remain quarantined.
pub(crate) async fn drain_registered_session_inbox(
    session_store: Arc<dyn SessionStore>,
    subscribers: ah_core::structured_prompt::PromptSubscriberRegistry,
    session_id: String,
    max_delivery_sequence: Option<i64>,
) -> RunningAgentResult<()> {
    let store = session_store.session_delivery_worker_store().ok_or_else(|| {
        RunningAgentError::not_supported(
            "registered session inbox drain requires an explicit background-worker store",
        )
    })?;
    let max_delivery_sequence = max_delivery_sequence.unwrap_or(i64::MAX);
    loop {
        let owner = format!("registered-materializer-{}", uuid::Uuid::new_v4());
        let batch: Vec<_> = store
            .claim_next_pending_through(
                &session_id,
                &owner,
                LIVE_DELIVERY_CLAIM_TTL_SECS,
                max_delivery_sequence,
            )
            .await
            .map_err(|error| RunningAgentError::Transport(error.to_string()))?
            .into_iter()
            .collect();
        for operation in &batch {
            store
                .mark_in_flight(&operation.operation_id, &owner)
                .await
                .map_err(|error| RunningAgentError::Transport(error.to_string()))?;
            match subscribers
                .send_prompt_operation(
                    &session_id,
                    &operation.operation_id,
                    operation.message.as_bytes().to_vec(),
                )
                .await
            {
                Ok(()) => store
                    .mark_acknowledged(&operation.operation_id, &owner)
                    .await
                    .map_err(|error| RunningAgentError::Transport(error.to_string()))?,
                Err(
                    error
                    @ ah_core::structured_prompt::StructuredPromptDeliveryError::Unavailable {
                        ..
                    },
                )
                | Err(
                    error @ ah_core::structured_prompt::StructuredPromptDeliveryError::Rejected {
                        ..
                    },
                ) => {
                    store
                        .mark_rejected(&operation.operation_id, &owner, &error.to_string())
                        .await
                        .map_err(|db_error| RunningAgentError::Transport(db_error.to_string()))?;
                    return Err(map_structured_prompt_delivery_error(error));
                }
                Err(error) => {
                    store
                        .mark_uncertain(&operation.operation_id, &owner, &error.to_string())
                        .await
                        .map_err(|db_error| RunningAgentError::Transport(db_error.to_string()))?;
                    return Err(map_structured_prompt_delivery_error(error));
                }
            }
            finalize_stored_operation(&store, &session_store, &operation.operation_id).await?;
        }
        if !batch.is_empty() {
            continue;
        }

        let Some(operation) = store
            .next_unresolved_for_session_through(&session_id, max_delivery_sequence)
            .await
            .map_err(|error| RunningAgentError::Transport(error.to_string()))?
        else {
            // Only a Dormant-delivery reservation uses Resuming. Provisioning
            // and ordinary Running sessions retain their owner-controlled
            // lifecycle status.
            activate_session_and_project_status(&store, &session_store, &session_id).await?;
            return Ok(());
        };
        match operation.state {
            SessionDeliveryState::Acknowledged => {
                finalize_stored_operation(&store, &session_store, &operation.operation_id).await?;
            }
            SessionDeliveryState::Reconciled
                if operation.reconciliation_outcome.as_deref() == Some("delivered") =>
            {
                finalize_stored_operation(&store, &session_store, &operation.operation_id).await?;
            }
            SessionDeliveryState::Uncertain => {
                return Err(RunningAgentError::Transport(format!(
                    "operation {} has an uncertain outcome and requires reconciliation",
                    operation.operation_id
                )));
            }
            // Another live request/materializer owns this ordered head. It will
            // finish the drain; do not compete or spin.
            _ => return Ok(()),
        }
    }
}

async fn rest_delivery_session(
    session_store: Arc<dyn SessionStore>,
    controller: Arc<dyn TaskController>,
    session_id: &str,
    status: &SessionStatus,
    inbox: &RestSessionInbox,
) -> Session {
    let liveness = status.liveness();
    // Keep a late-bound bridge even for an observed dormant session. The inbox
    // returns the status observed atomically with enqueue, closing the
    // enqueue-vs-activation race without attempting both transports.
    let structured_prompt = controller.structured_prompt_ready(session_id).await;
    let bridge: SharedRunningAgent = Arc::new(
        LiveAgentBridge::new(
            session_id,
            controller.clone(),
            matches!(liveness, ah_rest_api_contract::SessionLiveness::Live),
            structured_prompt,
        )
        .with_session_store(session_store.clone())
        .with_durable_inbox(inbox.clone()),
    );
    let mut session = Session::live(session_id, bridge);
    if matches!(liveness, ah_rest_api_contract::SessionLiveness::Resuming) {
        session.mark_resuming();
    }
    session.set_inbox(Arc::new(inbox.clone()));
    session.set_resumer(Arc::new(rest_session_resumer(
        session_store,
        controller,
        inbox.clone(),
    )));
    session
}

fn map_session_delivery_error(error: RunningAgentError) -> ServerError {
    match error {
        // `NotRunning` is emitted only before the selected transport accepts
        // input (including the late persisted-status guards above), so a caller
        // may retry the whole authorized request. Every other transport error
        // is ambiguous and must remain a single-attempt server failure.
        RunningAgentError::NotRunning(reason) => ServerError::Conflict(format!(
            "session routing changed before message delivery: {reason}"
        )),
        RunningAgentError::NotSupported(reason) => ServerError::StructuredPromptUnavailable(reason),
        error => ServerError::Internal(format!("failed to deliver message: {error}")),
    }
}

/// Dispatch `message` into `session_id` through the unified
/// [`Session::deliver`] entry point, the M1 replacement for the previous
/// "only logs" stubs on `POST /sessions/{id}/input` and the `respond_to_feedback`
/// "write DB and poll" path.
///
/// `liveness_status` is the caller's latest observation. The delivery boundary
/// refreshes the persisted status before deciding whether `Session::deliver`
/// pushes to the live agent or resumes the dormant one. After routing, the
/// captured messages are flushed to the durable recorded history after either
/// successful route, following any lifecycle or roster events it emitted.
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
///
/// # Security
///
/// This is an internal delivery boundary, not an authorization boundary. The
/// caller must authorize `session_id` for its tenant or sharing grant before
/// calling. The unscoped refresh below only re-reads that already-authorized
/// session's routing state; it must never be used to discover a session id.
fn session_delivery_idempotency_key(
    message: &str,
    deliverer: SessionDeliverer,
    from: Option<&Participant>,
    completion: &SessionDeliveryCompletion,
    history_actor: &str,
) -> ServerResult<String> {
    // `decided_at` is intentionally absent: it is generated by the server on
    // each retry and the first durable reservation owns that timestamp. Every
    // caller-controlled source-decision field remains part of the identity.
    let completion = match completion {
        SessionDeliveryCompletion::Direct => serde_json::json!({"kind": "direct"}),
        SessionDeliveryCompletion::Suggestion {
            suggestion_id,
            decided_by,
            edited_body,
            audit_events,
            ..
        } => serde_json::json!({
            "kind": "suggestion",
            "suggestionId": suggestion_id,
            "decidedBy": decided_by,
            "editedBody": edited_body,
            "auditEvents": audit_events,
        }),
        SessionDeliveryCompletion::Feedback {
            feedback_id,
            response_json,
            response_comment,
            responder_user_id,
        } => serde_json::json!({
            "kind": "feedback",
            "feedbackId": feedback_id,
            "responseJson": response_json,
            "responseComment": response_comment,
            "responderUserId": responder_user_id,
        }),
    };
    serde_json::to_string(&serde_json::json!({
        "version": 1,
        "message": message,
        "deliverer": deliverer,
        "from": from,
        "historyActor": history_actor,
        "completion": completion,
    }))
    .map_err(|error| ServerError::Internal(format!("serialize delivery identity: {error}")))
}

/// Caller-owned values that identify a durable REST prompt operation.
///
/// The session and message remain borrowed for the duration of delivery; the
/// participant and stable operation identity move into the durable request.
pub(crate) struct PromptDeliveryRequest<'a> {
    pub(crate) session_id: &'a str,
    pub(crate) liveness_status: SessionStatus,
    pub(crate) message: &'a str,
    pub(crate) deliverer: SessionDeliverer,
    pub(crate) from: Option<Participant>,
    pub(crate) operation_id: String,
    pub(crate) idempotency_key: String,
}

/// An approved suggestion plus the context and audit records that must commit
/// atomically with its durable delivery.
pub(crate) struct PreframedSuggestionRequest<'a> {
    pub(crate) session_id: &'a str,
    pub(crate) liveness_status: SessionStatus,
    pub(crate) message: &'a str,
    pub(crate) context_events: Vec<SessionEvent>,
    pub(crate) suggestion_id: String,
    pub(crate) decided_by: String,
    pub(crate) edited_body: Option<String>,
    pub(crate) decided_at: i64,
    pub(crate) audit_events: Vec<SessionDeliveryAuditEvent>,
}

/// A feedback answer and the canonical source/history values finalized after
/// its durable delivery is acknowledged.
pub(crate) struct FeedbackResponseRequest<'a> {
    pub(crate) session_id: &'a str,
    pub(crate) liveness_status: SessionStatus,
    pub(crate) message: &'a str,
    pub(crate) response_event: SessionEvent,
    pub(crate) feedback_id: i64,
    pub(crate) response_json: String,
    pub(crate) response_comment: Option<String>,
    pub(crate) responder_user_id: Option<String>,
    /// Who answered: [`SessionDeliverer::Human`] for a person's answer,
    /// [`SessionDeliverer::Manager`] for the Manager's answer to an async
    /// request (q7), recorded on the delivery and in the session's history.
    pub(crate) deliverer: SessionDeliverer,
}

/// Complete request consumed by the common durable-delivery implementation.
/// Wrapper-specific request types above constrain which combinations their
/// callers can construct while this type keeps the shared routing path DRY.
struct DurableDeliveryRequest<'a> {
    lifecycle: Option<Arc<dyn ah_running_agent::SessionLifecycleSink>>,
    session_id: &'a str,
    liveness_status: SessionStatus,
    message: &'a str,
    deliverer: SessionDeliverer,
    from: Option<Participant>,
    context_events: Vec<SessionEvent>,
    completion: SessionDeliveryCompletion,
    operation_id_override: Option<String>,
    idempotency_key_override: Option<String>,
    history_actor: &'static str,
}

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
    deliver_to_session_as_inner(
        session_store,
        controller,
        DurableDeliveryRequest {
            lifecycle,
            session_id,
            liveness_status,
            message,
            deliverer,
            from,
            context_events: Vec::new(),
            completion: SessionDeliveryCompletion::Direct,
            operation_id_override: None,
            idempotency_key_override: None,
            history_actor: "user",
        },
    )
    .await
    .map(|(outcome, _newly_finalized)| outcome)
}

/// [`deliver_to_session_as`] for a message whose sender the server
/// authenticated as a session by its own capability token (ANC-AREQ7): it is
/// attributed to that session, and the operation's identity records the
/// sender (`fromSession`), which the channel route reads to carry the words
/// inline (`crate::inbound_messages::channel_sender`).
pub async fn deliver_to_session_from_session(
    session_store: Arc<dyn SessionStore>,
    controller: Option<Arc<dyn TaskController>>,
    session_id: &str,
    liveness_status: SessionStatus,
    message: &str,
    sender: &crate::session_sender::SenderIdentity,
) -> ServerResult<SessionDeliveryOutcome> {
    let from = sender.participant();
    let deliverer = SessionDeliverer::System;
    let completion = SessionDeliveryCompletion::Direct;
    let key =
        session_delivery_idempotency_key(message, deliverer, Some(&from), &completion, "user")?;
    let mut identity: serde_json::Value = serde_json::from_str(&key)
        .map_err(|error| ServerError::Internal(format!("read delivery identity: {error}")))?;
    identity["fromSession"] = sender.recorded();
    let key = serde_json::to_string(&identity)
        .map_err(|error| ServerError::Internal(format!("serialize delivery identity: {error}")))?;
    deliver_to_session_as_inner(
        session_store,
        controller,
        DurableDeliveryRequest {
            lifecycle: None,
            session_id,
            liveness_status,
            message,
            deliverer,
            from: Some(from),
            context_events: Vec::new(),
            completion,
            operation_id_override: None,
            idempotency_key_override: Some(key),
            history_actor: "user",
        },
    )
    .await
    .map(|(outcome, _newly_finalized)| outcome)
}

/// REST prompt variant with a caller-visible idempotency key. The key is
/// reserved before transport and lets the HTTP surface report the exact
/// durable state, including an ambiguous outcome that requires reconciliation.
pub(crate) async fn deliver_prompt_operation(
    session_store: Arc<dyn SessionStore>,
    controller: Option<Arc<dyn TaskController>>,
    request: PromptDeliveryRequest<'_>,
) -> ServerResult<SessionDeliveryOutcome> {
    let PromptDeliveryRequest {
        session_id,
        liveness_status,
        message,
        deliverer,
        from,
        operation_id,
        idempotency_key,
    } = request;
    deliver_to_session_as_inner(
        session_store,
        controller,
        DurableDeliveryRequest {
            lifecycle: None,
            session_id,
            liveness_status,
            message,
            deliverer,
            from,
            context_events: Vec::new(),
            completion: SessionDeliveryCompletion::Direct,
            operation_id_override: Some(operation_id),
            idempotency_key_override: Some(idempotency_key),
            history_actor: "user",
        },
    )
    .await
    .map(|(outcome, _newly_finalized)| outcome)
}

/// Moderated approval variant whose source decision is completed in the same
/// transaction as delivered history and the terminal operation state.
pub(crate) async fn deliver_preframed_suggestion(
    session_store: Arc<dyn SessionStore>,
    controller: Option<Arc<dyn TaskController>>,
    request: PreframedSuggestionRequest<'_>,
) -> ServerResult<(SessionDeliveryOutcome, bool)> {
    let PreframedSuggestionRequest {
        session_id,
        liveness_status,
        message,
        context_events,
        suggestion_id,
        decided_by,
        edited_body,
        decided_at,
        audit_events,
    } = request;
    deliver_to_session_as_inner(
        session_store,
        controller,
        DurableDeliveryRequest {
            lifecycle: None,
            session_id,
            liveness_status,
            message,
            deliverer: SessionDeliverer::Human,
            from: None,
            context_events,
            completion: SessionDeliveryCompletion::Suggestion {
                suggestion_id,
                decided_by,
                edited_body,
                decided_at,
                audit_events,
            },
            operation_id_override: None,
            idempotency_key_override: None,
            history_actor: "user",
        },
    )
    .await
}

/// Deliver a human feedback answer while deferring both the feedback terminal
/// state and its canonical history to the journal's acknowledged finalization
/// transaction. A queued result intentionally leaves the feedback pending;
/// the materializer completes it after the structured consumer acknowledges.
///
/// A `Live` session whose launcher registered no structured-prompt consumer
/// does **not** reject the answer: it is written to the session's terminal,
/// which is the delivery, and the same finalization transaction commits the
/// row. Only an ambiguous transport (`uncertain`), an explicit consumer
/// rejection, or a session with no reachable transport at all leaves the
/// request unanswered.
pub(crate) async fn deliver_feedback_response(
    session_store: Arc<dyn SessionStore>,
    controller: Option<Arc<dyn TaskController>>,
    request: FeedbackResponseRequest<'_>,
) -> ServerResult<SessionDeliveryOutcome> {
    let FeedbackResponseRequest {
        session_id,
        liveness_status,
        message,
        response_event,
        feedback_id,
        response_json,
        response_comment,
        responder_user_id,
        deliverer,
    } = request;
    let history_actor = match deliverer {
        SessionDeliverer::Manager => "manager",
        _ => "user",
    };
    deliver_to_session_as_inner(
        session_store,
        controller,
        DurableDeliveryRequest {
            lifecycle: None,
            session_id,
            liveness_status,
            message,
            deliverer,
            from: None,
            context_events: vec![response_event],
            completion: SessionDeliveryCompletion::Feedback {
                feedback_id,
                response_json,
                response_comment,
                responder_user_id,
            },
            operation_id_override: None,
            idempotency_key_override: None,
            history_actor,
        },
    )
    .await
    .map(|(outcome, _newly_finalized)| outcome)
}

async fn deliver_to_session_as_inner(
    session_store: Arc<dyn SessionStore>,
    controller: Option<Arc<dyn TaskController>>,
    request: DurableDeliveryRequest<'_>,
) -> ServerResult<(SessionDeliveryOutcome, bool)> {
    let DurableDeliveryRequest {
        lifecycle,
        session_id,
        liveness_status,
        message,
        deliverer,
        from,
        context_events,
        completion,
        operation_id_override,
        idempotency_key_override,
        history_actor,
    } = request;
    let controller = controller
        .ok_or_else(|| ServerError::NotImplemented("session delivery unavailable".into()))?;
    // Callers commonly authorize and resolve attribution before they reach this
    // boundary.  A queued task can become live during that work, so their
    // `InternalSession` is only an observation, not routing authority.  Refresh
    // at the single live/dormant decision point; otherwise a live runtime can be
    // sent through the resume recipe and rejected as a duplicate runtime.
    let current = session_store
        .get_session(session_id)
        .await
        .map_err(|error| {
            ServerError::Internal(format!(
                "failed to refresh session before message delivery: {error}"
            ))
        })?
        .ok_or_else(|| ServerError::SessionNotFound(session_id.to_string()))?;
    let current_status = current.session.status.clone();
    // While a cap blocks it, a budget pause is released by an approval
    // alone: a message would resume the session into a turn its spend gate
    // refuses again. (The prompt route releases a pause no cap blocks before
    // it delivers: `crate::budget_release::admit_continuation`.)
    if current_status == SessionStatus::PausedByBudget {
        return Err(crate::budget_approval::paused_by_budget_refusal_on_record(
            session_store.as_ref(),
            session_id,
        )
        .await);
    }
    if current_status != liveness_status {
        tracing::debug!(
            %session_id,
            observed_status = %liveness_status,
            current_status = %current_status,
            "session status changed before message delivery; routing on current state"
        );
    }
    let recording = RecordingLifecycleSink::new();
    let org_id = current
        .session
        .org_id
        .clone()
        .unwrap_or_else(|| TenantContext::default().org_id().as_str().to_string());
    let operation_id = operation_id_override.unwrap_or_else(|| match &completion {
        SessionDeliveryCompletion::Suggestion { suggestion_id, .. } => {
            stable_session_delivery_operation_id(&org_id, session_id, "suggestion", suggestion_id)
        }
        SessionDeliveryCompletion::Feedback { feedback_id, .. } => {
            stable_session_delivery_operation_id(
                &org_id,
                session_id,
                "feedback",
                &feedback_id.to_string(),
            )
        }
        SessionDeliveryCompletion::Direct => uuid::Uuid::new_v4().to_string(),
    });
    let idempotency_key = match idempotency_key_override {
        Some(key) => key,
        None => session_delivery_idempotency_key(
            message,
            deliverer,
            from.as_ref(),
            &completion,
            history_actor,
        )?,
    };
    if session_store.session_delivery_store(&org_id).is_none() {
        return Err(ServerError::NotImplemented(
            "session delivery requires a database-backed durable inbox".into(),
        ));
    }
    let inbox = RestSessionInbox::new(RestSessionInboxConfig {
        session_store: session_store.clone(),
        operation_id,
        org_id,
        recording: recording.clone(),
        context_events,
        history_actor,
        human_input: matches!(
            from.as_ref().map(Participant::deliverer).unwrap_or(deliverer),
            SessionDeliverer::Human
        ),
        completion,
        idempotency_key,
    });
    let mut session = rest_delivery_session(
        session_store.clone(),
        controller.clone(),
        session_id,
        &current_status,
        &inbox,
    )
    .await;
    if from.is_some() {
        let events = session_store.get_session_events(session_id).await.map_err(|error| {
            ServerError::Internal(format!(
                "failed to restore participant context before delivery: {error}"
            ))
        })?;
        let roster = SessionRoster::from_events(&events);
        let active_participant_ids = roster
            .participants
            .into_iter()
            .filter(|entry| entry.state != ParticipantState::Left)
            .map(|entry| entry.participant.participant_id);
        let preamble_injected = events.iter().any(|event| {
            matches!(
                event,
                SessionEvent::ContextInjection(injection)
                    if injection.tag == ContextInjectionTag::Preamble
            )
        });
        session.restore_participant_context(active_participant_ids, preamble_injected);
    }
    // Capture every emitted lifecycle event so a dormant human continuation is
    // just as durable as a Manager/participant continuation. Participant roster
    // transitions and attribution context also flow through this recorder. Any
    // externally supplied observer is chained alongside it.
    session.set_lifecycle_sink(Arc::new(recording.clone()));

    let outcome = match from {
        Some(participant) => session
            .deliver_as(message, participant)
            .await
            .map_err(map_session_delivery_error)?,
        None => session.deliver(message, deliverer).await.map_err(map_session_delivery_error)?,
    };

    let newly_finalized = if !matches!(outcome, SessionDeliveryOutcome::Queued) {
        let newly_finalized = inbox.finalize().await.map_err(map_session_delivery_error)?;
        let operation = inbox.stored_operation().map_err(map_session_delivery_error)?;
        let store = inbox.store().map_err(map_session_delivery_error)?;
        let operation = store
            .get(&operation.operation_id)
            .await
            .map_err(|error| ServerError::Internal(error.to_string()))?
            .ok_or_else(|| ServerError::Internal("finalized delivery disappeared".into()))?;
        project_finalized_operation(&store, &session_store, &operation)
            .await
            .map_err(map_session_delivery_error)?;
        newly_finalized
    } else {
        false
    };

    // Optional observers are notified only after the selected transport and
    // durable lifecycle writes succeed. Sending to them from inside
    // `Session::deliver` would leak false roster/resume events when the live
    // structured-prompt write is rejected.
    if let Some(external) = lifecycle {
        recording.replay_to(session_id, external.as_ref());
    }

    Ok((outcome, newly_finalized))
}

/// Continue a `Dormant` session from its canonical history **without** a new
/// message — the `ah session resume` path (Session-Lifecycle **M2**,
/// deliverable 2).
///
/// This runs the production resume continuation recipe (`SessionForker` +
/// the agent's adapter check + per-agent resume flags + snapshot restore)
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
    // While a cap blocks it, a budget pause is resumed by an approval, which
    // raises the ceiling first; a plain resume would start a turn the spend
    // gate refuses.
    if liveness_status == SessionStatus::PausedByBudget {
        return Err(crate::budget_approval::paused_by_budget_refusal_on_record(
            session_store.as_ref(),
            session_id,
        )
        .await);
    }
    if matches!(
        liveness_status.liveness(),
        ah_rest_api_contract::SessionLiveness::Live
    ) {
        return Ok(false);
    }
    let controller = controller
        .ok_or_else(|| ServerError::NotImplemented("session resume unavailable".into()))?;

    let current = session_store
        .get_session(session_id)
        .await
        .map_err(|error| ServerError::Internal(error.to_string()))?
        .ok_or_else(|| ServerError::SessionNotFound(session_id.to_string()))?;
    // While a cap blocks it, a budget pause is resumed by an approval, which
    // raises the ceiling first; a plain resume would start a turn the spend
    // gate refuses. (The resume route releases a pause no cap blocks first:
    // `crate::budget_release::admit_continuation`.)
    if current.session.status == SessionStatus::PausedByBudget {
        return Err(crate::budget_approval::paused_by_budget_refusal_on_record(
            session_store.as_ref(),
            session_id,
        )
        .await);
    }
    if let Some(why) =
        crate::handlers::tasks::sandbox_profile_problem(current.session.sandbox.as_ref())
    {
        return Err(ServerError::BadRequest(why));
    }
    // The relaunch runs under the stored sandbox: refused here, before the
    // session is marked as resuming.
    if let Some(why) = crate::handlers::tasks::path_lists_problem(
        current.session.sandbox.as_ref(),
        std::slice::from_ref(&current.session.agent),
    ) {
        return Err(ServerError::BadRequest(why));
    }
    let org_id = current
        .session
        .org_id
        .unwrap_or_else(|| TenantContext::default().org_id().as_str().to_string());
    if session_store.session_delivery_store(&org_id).is_none() {
        return Err(ServerError::NotImplemented(
            "session resume requires the database-backed durable inbox".into(),
        ));
    }
    let resumer =
        RestSessionResumer::continuation(session_store.clone(), controller.clone(), org_id);
    let resumer = match controller.resume_materialization() {
        ResumeMaterialization::ControllerOwned => resumer,
        ResumeMaterialization::LocalFilesystemFork => resumer.with_machinery(Arc::new(
            ProductionResumeMachinery::for_controller(controller, session_store),
        )),
    };

    // Drive the resume seam directly (no queued message): reconstruct history,
    // fork, adapter check, launch, and adopt under the same session id.
    resumer.resume(session_id).await.map_err(|error| match error {
        // The session may not run again: nothing was started.
        RunningAgentError::NotSupported(reason) => ServerError::Conflict(reason),
        error => ServerError::Internal(format!("failed to resume session: {error}")),
    })?;
    Ok(true)
}

/// A [`SessionLifecycleSink`] that captures every emitted lifecycle event and
/// status transition into an in-memory buffer synchronously (the trait is
/// sync), so the async dispatch helper can flush durable events and notify any
/// external observer only after delivery succeeds.
///
/// This is what makes a Manager-driven `SessionResumed{deliverer=Manager}`
/// observable in the recorded session-event stream — the signal the
/// Prevented-Halts metric (`specs/Prevented-Halts-Metric.md`) reads.
#[derive(Clone, Default)]
pub struct RecordingLifecycleSink {
    actions: Arc<Mutex<Vec<RecordedLifecycleAction>>>,
}

#[derive(Clone)]
enum RecordedLifecycleAction {
    Event(Box<SessionEvent>),
    Status(SessionStatus),
}

impl RecordingLifecycleSink {
    /// Construct an empty capture buffer.
    pub fn new() -> Self {
        Self::default()
    }

    /// Snapshot of every lifecycle event captured so far, in emit order.
    pub fn captured(&self) -> Vec<SessionEvent> {
        self.actions
            .lock()
            .expect("lifecycle sink mutex poisoned")
            .iter()
            .filter_map(|action| match action {
                RecordedLifecycleAction::Event(event) => Some(event.as_ref().clone()),
                RecordedLifecycleAction::Status(_) => None,
            })
            .collect()
    }

    fn replay_to(&self, session_id: &str, sink: &dyn SessionLifecycleSink) {
        let actions = self.actions.lock().expect("lifecycle sink mutex poisoned").clone();
        for action in actions {
            match action {
                RecordedLifecycleAction::Event(event) => sink.record_event(session_id, *event),
                RecordedLifecycleAction::Status(status) => sink.persist_status(session_id, status),
            }
        }
    }
}

impl SessionLifecycleSink for RecordingLifecycleSink {
    fn record_event(&self, _session_id: &str, event: SessionEvent) {
        self.actions
            .lock()
            .expect("lifecycle sink mutex poisoned")
            .push(RecordedLifecycleAction::Event(Box::new(event)));
    }

    fn persist_status(&self, _session_id: &str, status: SessionStatus) {
        self.actions
            .lock()
            .expect("lifecycle sink mutex poisoned")
            .push(RecordedLifecycleAction::Status(status));
    }
}

/// The REST-backed [`FeedbackAnswerSink`] finalizes the feedback source,
/// acknowledged history, and stable delivery operation in one transaction.
/// Queued operations remain pending for the active materializer; ambiguous
/// outcomes remain quarantined until explicit reconciliation.
///
/// This is the concrete seam the Manager's answer-a-blocking-question path uses
/// to resolve the request it is unblocking — the analogue of a human posting to
/// `POST /feedback/{fid}/respond`, but attributed to the Manager.
pub struct RestFeedbackAnswerSink {
    inbox: RestSessionInbox,
    session_store: Arc<dyn SessionStore>,
}

impl RestFeedbackAnswerSink {
    fn new(inbox: RestSessionInbox, session_store: Arc<dyn SessionStore>) -> Self {
        Self {
            inbox,
            session_store,
        }
    }
}

#[async_trait]
impl FeedbackAnswerSink for RestFeedbackAnswerSink {
    async fn mark_answered(
        &self,
        _session_id: &str,
        _request_id: &str,
        _answer: &str,
    ) -> Result<(), FeedbackAnswerError> {
        let operation = self
            .inbox
            .stored_operation()
            .map_err(|error| FeedbackAnswerError::Store(error.to_string()))?;
        let store = self
            .inbox
            .store()
            .map_err(|error| FeedbackAnswerError::Store(error.to_string()))?;
        let state = store
            .get(&operation.operation_id)
            .await
            .map_err(|error| FeedbackAnswerError::Store(error.to_string()))?
            .ok_or_else(|| FeedbackAnswerError::Store("delivery operation disappeared".into()))?
            .state;
        if matches!(
            state,
            SessionDeliveryState::Pending
                | SessionDeliveryState::Claimed
                | SessionDeliveryState::InFlight
                | SessionDeliveryState::Rejected
        ) {
            // Queued during Resuming: the running materializer owns completion.
            return Ok(());
        }
        self.inbox
            .finalize()
            .await
            .map_err(|error| FeedbackAnswerError::Store(error.to_string()))?;
        let operation = store
            .get(&operation.operation_id)
            .await
            .map_err(|error| FeedbackAnswerError::Store(error.to_string()))?
            .ok_or_else(|| FeedbackAnswerError::Store("finalized operation disappeared".into()))?;
        project_finalized_operation(&store, &self.session_store, &operation)
            .await
            .map_err(|error| FeedbackAnswerError::Store(error.to_string()))?;
        Ok(())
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
/// - It builds the same request-scoped [`Session`] (durable inbox + resume machinery
///   plus a recording lifecycle sink) the human-delivery path
///   ([`deliver_to_session`]) builds, so routing (push-to-live vs. resume-dormant)
///   is identical.
/// - It hands the decision to [`ManagerDelivery::carry_out`], which distinguishes
///   the parked answer path (deliver the answer as the Manager, then advance
///   the originating feedback request to `Answered` via
///   [`RestFeedbackAnswerSink`]) from the turn-end continue/steer path (deliver
///   the continuation as the Manager, touching no feedback request).
/// - Acknowledged operations atomically finalize captured lifecycle events
///   (including `SessionResumed{deliverer=Manager}` on the dormant path), the
///   delivered message, and any feedback answer. Rejected or uncertain delivery
///   cannot create false terminal source state or delivered history.
///
/// `liveness_status` is the caller's latest observation. This boundary refreshes
/// it and uses the same late transport guards as human/participant delivery.
#[allow(clippy::too_many_arguments)]
pub async fn deliver_manager_decision(
    session_store: Arc<dyn SessionStore>,
    controller: Option<Arc<dyn TaskController>>,
    _db: sqlx::AnyPool,
    tenant: TenantContext,
    session_id: &str,
    liveness_status: SessionStatus,
    decision_point: &DecisionPoint,
    outcome: &DecisionOutcome,
) -> ServerResult<DeliveredDecision> {
    let controller = controller
        .ok_or_else(|| ServerError::NotImplemented("manager delivery unavailable".into()))?;
    let lifecycle = RecordingLifecycleSink::new();
    let current = session_store
        .get_session(session_id)
        .await
        .map_err(|error| ServerError::Internal(error.to_string()))?
        .ok_or_else(|| ServerError::SessionNotFound(session_id.to_string()))?;
    let current_status = current.session.status.clone();
    // As for any delivery: while a cap blocks it, only a budget approval
    // resumes a budget pause, and the Manager never decides one.
    if current_status == SessionStatus::PausedByBudget {
        return Err(crate::budget_approval::paused_by_budget_refusal_on_record(
            session_store.as_ref(),
            session_id,
        )
        .await);
    }
    if current_status != liveness_status {
        tracing::debug!(
            %session_id,
            observed_status = %liveness_status,
            current_status = %current_status,
            "session status changed before manager delivery; routing on current state"
        );
    }
    // A question a native TUI session's recorder parked is held under the
    // agent's own id for it, not a feedback request's: its answer goes to
    // that recorder's question pipe (`specs/Agent-Question-Automation.md`
    // § Delivering to a held question).
    if let Some(delivered) = deliver_native_question_answer(
        controller.as_ref(),
        session_id,
        &current.events,
        decision_point,
        outcome,
    )
    .await?
    {
        return Ok(delivered);
    }
    let completion = match (&decision_point.implementer_state, &outcome.consent) {
        (ImplementerState::ParkedOnQuestion { request_id, .. }, ConsentDecision::Act(action))
            if action.kind() == ManagerActionKind::AnswerBlockingQuestion =>
        {
            let feedback_id = request_id.parse::<i64>().map_err(|error| {
                ServerError::BadRequest(format!(
                    "invalid feedback request id {request_id:?}: {error}"
                ))
            })?;
            let answer = action.answer.as_deref().ok_or_else(|| {
                ServerError::BadRequest("manager answer action has no answer".into())
            })?;
            SessionDeliveryCompletion::Feedback {
                feedback_id,
                response_json: serde_json::to_string(&serde_json::Value::String(
                    answer.to_string(),
                ))
                .map_err(|error| ServerError::Internal(error.to_string()))?,
                response_comment: None,
                responder_user_id: None,
            }
        }
        _ => SessionDeliveryCompletion::Direct,
    };
    let org_id = current
        .session
        .org_id
        .clone()
        .unwrap_or_else(|| tenant.org_id().as_str().to_string());
    let operation_id = match &completion {
        SessionDeliveryCompletion::Feedback { feedback_id, .. } => {
            stable_session_delivery_operation_id(
                &org_id,
                session_id,
                "feedback",
                &feedback_id.to_string(),
            )
        }
        _ => uuid::Uuid::new_v4().to_string(),
    };
    let inbox = RestSessionInbox::new(RestSessionInboxConfig {
        session_store: session_store.clone(),
        operation_id,
        org_id,
        recording: lifecycle.clone(),
        context_events: Vec::new(),
        history_actor: "manager",
        human_input: false,
        completion: completion.clone(),
        idempotency_key: session_delivery_idempotency_key(
            "",
            SessionDeliverer::Manager,
            None,
            &completion,
            "manager",
        )?,
    });
    let mut session = rest_delivery_session(
        session_store.clone(),
        controller.clone(),
        session_id,
        &current_status,
        &inbox,
    )
    .await;
    session.set_lifecycle_sink(Arc::new(lifecycle.clone()));

    let delivery = ManagerDelivery::new(Arc::new(RestFeedbackAnswerSink::new(
        inbox.clone(),
        session_store.clone(),
    )));
    let delivered = delivery
        .carry_out(&mut session, decision_point, outcome)
        .await
        .map_err(map_delivery_error)?;
    if !matches!(delivered.outcome, SessionDeliveryOutcome::Queued) {
        inbox.finalize().await.map_err(map_session_delivery_error)?;
        let operation = inbox.stored_operation().map_err(map_session_delivery_error)?;
        let store = inbox.store().map_err(map_session_delivery_error)?;
        let operation = store
            .get(&operation.operation_id)
            .await
            .map_err(|error| ServerError::Internal(error.to_string()))?
            .ok_or_else(|| ServerError::Internal("finalized operation disappeared".into()))?;
        project_finalized_operation(&store, &session_store, &operation)
            .await
            .map_err(map_session_delivery_error)?;
    }

    Ok(delivered)
}

/// Whether `request_id`, the id a held question parked under, names a
/// feedback request (an SDK or ACP question, answered through the feedback
/// table) rather than a question a native TUI recorder parked (the agent's
/// tool-use id, or the recorder's own `<session>:native-question:<n>`).
fn is_feedback_request_id(request_id: &str) -> bool {
    request_id.parse::<i64>().is_ok()
}

/// Deliver the Manager's answer to a question a native TUI session's recorder
/// parked, when that is what `decision_point` holds the session on and the
/// boundary allowed an answer. `None` for every other decision, which the
/// caller delivers.
///
/// The answer travels to the recorder as `DeliverManagerQuestionAnswer`,
/// which its question pipe drives into the agent's question as it does a
/// human's answer (recognize, drive, confirm). Nothing acknowledges it here:
/// the wait ends when the recorder reports `SessionResumed { Manager }`, and
/// a recorder with no such question leaves it parked for the operator.
///
/// A tool-approval dialog the recorder parked is a permission gate (its
/// options carry permission kinds, read from the session's `events`). Its
/// answer is mapped onto the option it chooses, as an ACP gate's is
/// ([`crate::blocking_question_bridge::gate_option_for`]), and that option's
/// label is what the pipe drives. An answer that chooses none is refused and
/// the gate stays open for the operator
/// (`specs/Agent-Question-Automation.md` § "Answering a permission gate").
async fn deliver_native_question_answer(
    controller: &dyn TaskController,
    session_id: &str,
    events: &[SessionEvent],
    decision_point: &DecisionPoint,
    outcome: &DecisionOutcome,
) -> ServerResult<Option<DeliveredDecision>> {
    let (ImplementerState::ParkedOnQuestion { request_id, .. }, ConsentDecision::Act(action)) =
        (&decision_point.implementer_state, &outcome.consent)
    else {
        return Ok(None);
    };
    if action.kind() != ManagerActionKind::AnswerBlockingQuestion
        || is_feedback_request_id(request_id)
    {
        return Ok(None);
    }
    let answer = action
        .answer
        .as_deref()
        .ok_or_else(|| ServerError::BadRequest("manager answer action has no answer".into()))?;
    let options = held_question_options(events, request_id);
    let driven = if SessionAgentQuestionOption::is_permission_gate(&options) {
        crate::blocking_question_bridge::gate_option_for(&options, answer)
            .map(|option| option.label.as_str())
            .ok_or_else(|| {
                ServerError::BadRequest(format!(
                    "the answer {answer:?} neither names an option of permission gate \
                     {request_id} nor approves or refuses it"
                ))
            })?
    } else {
        answer
    };
    controller
        .deliver_manager_question_answer(session_id, driven)
        .await
        .map_err(|error| {
            ServerError::Conflict(format!(
                "the Manager's answer to {request_id} could not reach session {session_id}'s \
                 recorder: {error}"
            ))
        })?;
    tracing::info!(
        %session_id,
        %request_id,
        %driven,
        "the Manager's answer was handed to the recorder's question pipe"
    );
    Ok(Some(DeliveredDecision {
        kind: ah_manager_agent::delivery::DecisionKind::Answer,
        action: action.action,
        message: answer.to_string(),
        answered_request_id: Some(request_id.clone()),
        outcome: SessionDeliveryOutcome::PushedToLive,
    }))
}

/// The options of the question `request_id` parked on, from the latest
/// question event `events` hold for it; none when no event describes it.
fn held_question_options(
    events: &[SessionEvent],
    request_id: &str,
) -> Vec<SessionAgentQuestionOption> {
    events
        .iter()
        .rev()
        .find_map(|event| match event {
            SessionEvent::AgentQuestion(question) if question.request == request_id.as_bytes() => {
                Some(serde_json::from_slice(&question.options_json).unwrap_or_default())
            }
            _ => None,
        })
        .unwrap_or_default()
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
        // Not deliverable to this wait: the session is held on its question
        // and the decision does not answer it. The caller leaves the question
        // open, as for a deferred decision.
        // A reframe or a pass-on is recorded on the item, never delivered.
        DeliveryError::NothingToDeliver { kind } => ServerError::BadRequest(format!(
            "manager decision {kind} sends nothing into the session"
        )),
        DeliveryError::HeldOnQuestion { kind } => ServerError::BadRequest(format!(
            "manager decision {kind} was not delivered: the session is held on its question"
        )),
        DeliveryError::Delivery(RunningAgentError::NotRunning(reason)) => ServerError::Conflict(
            format!("session routing changed before manager delivery: {reason}"),
        ),
        DeliveryError::Delivery(RunningAgentError::NotSupported(reason)) => {
            ServerError::StructuredPromptUnavailable(reason)
        }
        other => ServerError::Internal(format!("failed to deliver manager decision: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dependencies::TaskController;
    use crate::models::DatabaseSessionStore;
    use crate::resume_machinery::ResumeLauncher;
    use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
    use ah_local_db::{
        CreateFeedbackRequestParams, CreateTaskParams, Database, FeedbackRequestId,
        FeedbackRequestStore, FeedbackStatus, FeedbackType, PoolConfig, TaskId, TaskStore,
    };
    use ah_rest_api_contract::{
        CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    };
    use std::io::Write as _;

    struct FailureLog(std::path::PathBuf);

    impl FailureLog {
        fn new(name: &str) -> Self {
            let path =
                std::path::PathBuf::from("target/test-logs/ah-rest-server/session-delivery").join(
                    format!("{name}-{}-{}.log", std::process::id(), uuid::Uuid::new_v4()),
                );
            std::fs::create_dir_all(path.parent().expect("log parent"))
                .expect("create session-delivery log directory");
            let mut file =
                std::fs::File::create(&path).expect("create unique session-delivery test log");
            writeln!(file, "test={name}").expect("initialize session-delivery test log");
            Self(path)
        }

        fn record(&self, message: impl std::fmt::Display) {
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&self.0)
                .expect("open session-delivery test log");
            writeln!(file, "{message}").expect("append session-delivery test log");
        }
    }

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

    #[derive(Default)]
    struct DeliveryRecordingController {
        /// Structured follow-ups accepted through `send_prompt`.
        injected: Mutex<Vec<(String, String)>>,
        /// Terminal input accepted through `inject_message`, i.e. the PTY
        /// route a live session without a structured consumer takes.
        terminal: Mutex<Vec<(String, String)>>,
        resumed: Mutex<Vec<String>>,
        stopped: Mutex<Vec<String>>,
        refuse_injection: bool,
        refuse_resume: bool,
        prompt_unavailable: bool,
        /// Models a live session with no recorder connection either, so no
        /// transport at all can reach it.
        terminal_unavailable: bool,
        readiness_checks_remaining: std::sync::atomic::AtomicUsize,
        /// The session's recorder types prompts at the boundary and answers
        /// this; `None` models a recorder that predates it.
        boundary: Option<crate::boundary_prompts::BoundaryOutcome>,
        /// Prompts handed to the recorder at the boundary:
        /// (session, org, operation, message).
        boundary_calls: Mutex<Vec<(String, String, String, String)>>,
    }

    impl DeliveryRecordingController {
        fn refusing_injection() -> Self {
            Self {
                refuse_injection: true,
                ..Self::default()
            }
        }

        fn refusing_resume() -> Self {
            Self {
                refuse_resume: true,
                ..Self::default()
            }
        }

        /// A one-turn launcher: no structured-prompt consumer, but its
        /// recorder is connected, so the terminal route is available.
        fn unavailable_prompt_consumer() -> Self {
            Self {
                prompt_unavailable: true,
                ..Self::default()
            }
        }

        /// Neither transport exists for a session the store still reports as
        /// running -- the only case that must still be refused.
        fn unreachable_session() -> Self {
            Self {
                prompt_unavailable: true,
                terminal_unavailable: true,
                ..Self::default()
            }
        }

        fn terminal(&self) -> Vec<(String, String)> {
            self.terminal.lock().expect("terminal records").clone()
        }

        /// No structured consumer; the session's recorder types prompts at
        /// the boundary and answers `outcome`.
        fn boundary_recorder(outcome: crate::boundary_prompts::BoundaryOutcome) -> Self {
            Self {
                prompt_unavailable: true,
                boundary: Some(outcome),
                ..Self::default()
            }
        }

        fn boundary_calls(&self) -> Vec<(String, String, String, String)> {
            self.boundary_calls.lock().expect("boundary records").clone()
        }

        fn delayed_prompt_registration(checks: usize) -> Self {
            Self {
                readiness_checks_remaining: std::sync::atomic::AtomicUsize::new(checks),
                ..Self::default()
            }
        }
    }

    struct BlockingResumeController {
        resume_entered: tokio::sync::Notify,
        resume_release: tokio::sync::Notify,
        injected: Mutex<Vec<(String, String)>>,
    }

    impl BlockingResumeController {
        fn new() -> Self {
            Self {
                resume_entered: tokio::sync::Notify::new(),
                resume_release: tokio::sync::Notify::new(),
                injected: Mutex::new(Vec::new()),
            }
        }
    }

    #[async_trait]
    impl TaskController for BlockingResumeController {
        async fn stop_task(&self, _session_id: &str) -> anyhow::Result<()> {
            Ok(())
        }

        async fn resume_task(&self, _session_id: &str) -> anyhow::Result<()> {
            self.resume_entered.notify_one();
            self.resume_release.notified().await;
            Ok(())
        }

        async fn inject_message(&self, session_id: &str, message: &str) -> anyhow::Result<()> {
            self.injected
                .lock()
                .expect("injection records")
                .push((session_id.to_string(), message.to_string()));
            Ok(())
        }

        async fn send_prompt(
            &self,
            session_id: &str,
            message: &str,
        ) -> Result<(), ah_core::structured_prompt::StructuredPromptDeliveryError> {
            self.injected
                .lock()
                .expect("injection records")
                .push((session_id.to_string(), message.to_string()));
            Ok(())
        }
    }

    /// A transport whose outcome is unknown: it may or may not have produced a
    /// new agent turn, so it is never known-not-delivered.
    struct AmbiguousPromptController;

    #[async_trait]
    impl TaskController for AmbiguousPromptController {
        async fn stop_task(&self, _session_id: &str) -> anyhow::Result<()> {
            Ok(())
        }

        async fn send_prompt(
            &self,
            session_id: &str,
            _message: &str,
        ) -> Result<(), ah_core::structured_prompt::StructuredPromptDeliveryError> {
            Err(
                ah_core::structured_prompt::StructuredPromptDeliveryError::Ambiguous {
                    session_id: session_id.to_string(),
                    detail: "acknowledgement was never observed".to_string(),
                },
            )
        }
    }

    #[derive(Default)]
    struct ExternalLifecycleRecorder {
        events: Mutex<Vec<(String, SessionEvent)>>,
        statuses: Mutex<Vec<(String, SessionStatus)>>,
    }

    impl SessionLifecycleSink for ExternalLifecycleRecorder {
        fn record_event(&self, session_id: &str, event: SessionEvent) {
            self.events
                .lock()
                .expect("external event records")
                .push((session_id.to_string(), event));
        }

        fn persist_status(&self, session_id: &str, status: SessionStatus) {
            self.statuses
                .lock()
                .expect("external status records")
                .push((session_id.to_string(), status));
        }
    }

    #[async_trait]
    impl TaskController for DeliveryRecordingController {
        async fn stop_task(&self, session_id: &str) -> anyhow::Result<()> {
            self.stopped.lock().expect("stop records").push(session_id.to_string());
            Ok(())
        }

        async fn resume_task(&self, session_id: &str) -> anyhow::Result<()> {
            self.resumed.lock().expect("resume records").push(session_id.to_string());
            anyhow::ensure!(!self.refuse_resume, "controller refused resume");
            Ok(())
        }

        async fn inject_message(&self, session_id: &str, message: &str) -> anyhow::Result<()> {
            anyhow::ensure!(
                !self.terminal_unavailable,
                "no terminal transport is available for session {session_id}"
            );
            self.terminal
                .lock()
                .expect("terminal records")
                .push((session_id.to_string(), message.to_string()));
            anyhow::ensure!(!self.refuse_injection, "controller refused injection");
            Ok(())
        }

        async fn deliver_prompt_at_boundary(
            &self,
            session_id: &str,
            org_id: &str,
            operation_id: &str,
            message: &str,
        ) -> Result<
            crate::boundary_prompts::BoundaryOutcome,
            crate::boundary_prompts::BoundaryUnavailable,
        > {
            let Some(outcome) = self.boundary.clone() else {
                return Err(crate::boundary_prompts::BoundaryUnavailable::NoRecorder(
                    session_id.to_string(),
                ));
            };
            self.boundary_calls.lock().expect("boundary records").push((
                session_id.to_string(),
                org_id.to_string(),
                operation_id.to_string(),
                message.to_string(),
            ));
            Ok(outcome)
        }

        async fn structured_prompt_ready(&self, _session_id: &str) -> bool {
            if self.prompt_unavailable {
                return false;
            }
            self.readiness_checks_remaining
                .fetch_update(
                    std::sync::atomic::Ordering::SeqCst,
                    std::sync::atomic::Ordering::SeqCst,
                    |remaining| remaining.checked_sub(1),
                )
                .is_err()
        }

        async fn send_prompt(
            &self,
            session_id: &str,
            message: &str,
        ) -> Result<(), ah_core::structured_prompt::StructuredPromptDeliveryError> {
            if self.prompt_unavailable
                || self.readiness_checks_remaining.load(std::sync::atomic::Ordering::SeqCst) != 0
            {
                return Err(
                    ah_core::structured_prompt::StructuredPromptDeliveryError::unavailable(
                        session_id,
                    ),
                );
            }
            self.injected
                .lock()
                .expect("injection records")
                .push((session_id.to_string(), message.to_string()));
            if self.refuse_injection {
                return Err(
                    ah_core::structured_prompt::StructuredPromptDeliveryError::DeliveryFailed {
                        session_id: session_id.to_string(),
                        detail: "controller refused injection".to_string(),
                    },
                );
            }
            Ok(())
        }
    }

    async fn delivery_test_session(status: SessionStatus) -> (Arc<dyn SessionStore>, String) {
        let db = Arc::new(Database::open_in_memory().await.expect("open delivery test database"));
        let store: Arc<dyn SessionStore> = Arc::new(DatabaseSessionStore::new(db));
        let session_id = store
            .create_session(&resume_test_request())
            .await
            .expect("create delivery test session")
            .pop()
            .expect("created delivery test session id");
        let mut session = store
            .get_session(&session_id)
            .await
            .expect("read delivery test session")
            .expect("delivery test session exists");
        session.session.status = status;
        store
            .update_session(&session_id, &session)
            .await
            .expect("set delivery test status");
        (store, session_id)
    }

    /// The one operation a delivery to `session_id` made.
    async fn only_operation(
        store: &Arc<dyn SessionStore>,
        session_id: &str,
    ) -> ah_local_db::SessionDeliveryOperation {
        let pool = store.session_delivery_pool().expect("durable test pool");
        let mut operations = SessionDeliveryStore::new(&pool)
            .list_for_session(session_id)
            .await
            .expect("read the operation");
        assert_eq!(operations.len(), 1, "{operations:?}");
        operations.pop().expect("one operation")
    }

    /// The defect agent-upgrades found (2026-12-08): with no structured
    /// consumer, a live session's message was written to the terminal raw
    /// (text and a carriage return in one write), appended to an unsent draft
    /// and never submitted, while the delivery said it had been delivered.
    /// Now the session's recorder types it at the agent's prompt boundary:
    /// the raw terminal write is not used, and the operation is delivered,
    /// with the boundary as its evidence, only because the recorder said so
    /// (`specs/Session-Lifecycle.md` § Unified Delivery).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_live_session_without_a_consumer_is_delivered_by_its_recorder_at_the_boundary() {
        let (store, session_id) = delivery_test_session(SessionStatus::Running).await;
        let mut changes = store
            .subscribe_prompt_status_changes()
            .expect("the database store announces prompt status changes");
        let controller = Arc::new(DeliveryRecordingController::boundary_recorder(
            crate::boundary_prompts::BoundaryOutcome::Delivered,
        ));
        let outcome = deliver_to_session(
            store.clone(),
            Some(controller.clone()),
            None,
            &session_id,
            SessionStatus::Running,
            "HUB-PROMPT",
            SessionDeliverer::Human,
        )
        .await;
        assert!(outcome.is_ok(), "{outcome:?}");
        assert!(
            controller.terminal().is_empty(),
            "never the raw terminal write"
        );
        let calls = controller.boundary_calls();
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert_eq!(calls[0].0, session_id);
        assert_eq!(calls[0].3, "HUB-PROMPT");
        let operation = only_operation(&store, &session_id).await;
        assert_eq!(calls[0].2, operation.operation_id);
        assert_eq!(operation.state, SessionDeliveryState::Delivered);
        assert_eq!(
            operation.delivery_evidence.as_deref(),
            Some(ah_local_db::DELIVERY_EVIDENCE_BOUNDARY)
        );
        assert_eq!(
            operation.prompt_status(),
            ah_local_db::PromptStatus::Delivered
        );
        // Announced once its finalization is checkpointed, for an origin to
        // tell the hub that relayed it (part 2 of the async prompt route).
        assert_eq!(
            changes.try_recv().expect("the delivery is announced"),
            crate::models::PromptStatusChange {
                org_id: operation.org_id.clone(),
                session_id: session_id.clone(),
                operation_id: operation.operation_id.clone(),
                prompt_status: ah_local_db::PromptStatus::Delivered,
            }
        );

        // The recorder then saw the turn start: processed, once.
        let journal = store.session_delivery_store(&operation.org_id).expect("journal");
        assert!(
            journal
                .mark_processed(&session_id, &operation.operation_id)
                .await
                .expect("mark")
        );
        assert!(
            !journal
                .mark_processed(&session_id, &operation.operation_id)
                .await
                .expect("again")
        );
        assert!(
            !journal
                .mark_processed("another-session", &operation.operation_id)
                .await
                .expect("other"),
            "another session's recorder cannot mark it"
        );
        let operation = only_operation(&store, &session_id).await;
        assert_eq!(
            operation.prompt_status(),
            ah_local_db::PromptStatus::Processed
        );
    }

    /// A message the recorder could not type at the boundary (the composer
    /// kept a draft for the whole hold) is rejected with the recorder's reason
    /// and may be sent again; it is never written to the terminal instead.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_message_the_recorder_could_not_type_is_rejected_with_its_reason() {
        let (store, session_id) = delivery_test_session(SessionStatus::Running).await;
        let controller = Arc::new(DeliveryRecordingController::boundary_recorder(
            crate::boundary_prompts::BoundaryOutcome::NotDelivered(
                "not delivered within 120s: the agent's composer kept text nobody submitted"
                    .to_string(),
            ),
        ));
        let outcome = deliver_to_session(
            store.clone(),
            Some(controller.clone()),
            None,
            &session_id,
            SessionStatus::Running,
            "HUB-PROMPT",
            SessionDeliverer::Human,
        )
        .await;
        assert!(outcome.is_err(), "{outcome:?}");
        assert!(
            controller.terminal().is_empty(),
            "never the raw terminal write"
        );
        let operation = only_operation(&store, &session_id).await;
        assert_eq!(operation.state, SessionDeliveryState::Rejected);
        assert!(
            operation.last_error.as_deref().is_some_and(|error| error.contains("composer")),
            "{operation:?}"
        );
        assert_eq!(operation.processed_at, None);
    }

    /// A message the recorder may have typed is uncertain, never retried.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_message_the_recorder_may_have_typed_is_uncertain() {
        let (store, session_id) = delivery_test_session(SessionStatus::Running).await;
        let controller = Arc::new(DeliveryRecordingController::boundary_recorder(
            crate::boundary_prompts::BoundaryOutcome::Ambiguous(
                "pasted, and its submit key could not be written".to_string(),
            ),
        ));
        let outcome = deliver_to_session(
            store.clone(),
            Some(controller.clone()),
            None,
            &session_id,
            SessionStatus::Running,
            "HUB-PROMPT",
            SessionDeliverer::Human,
        )
        .await;
        assert!(outcome.is_err(), "{outcome:?}");
        assert!(controller.terminal().is_empty());
        let operation = only_operation(&store, &session_id).await;
        assert_eq!(operation.state, SessionDeliveryState::Uncertain);
    }

    /// The server's real half of boundary delivery
    /// ([`crate::boundary_prompts::BoundaryPrompts`], as the executor uses
    /// it), with only the recorder's end of the control connection scripted
    /// by the test. The recorder is a separate process the server talks to
    /// over a socket, so scripting its frames is the boundary; everything on
    /// the server's side of it is real.
    struct BoundaryRoutesController {
        routes: crate::boundary_prompts::BoundaryPrompts,
        terminal: Mutex<Vec<(String, String)>>,
    }

    #[async_trait]
    impl TaskController for BoundaryRoutesController {
        async fn stop_task(&self, _session_id: &str) -> anyhow::Result<()> {
            Ok(())
        }

        async fn inject_message(&self, session_id: &str, message: &str) -> anyhow::Result<()> {
            self.terminal
                .lock()
                .expect("terminal records")
                .push((session_id.to_string(), message.to_string()));
            Ok(())
        }

        async fn deliver_prompt_at_boundary(
            &self,
            session_id: &str,
            org_id: &str,
            operation_id: &str,
            message: &str,
        ) -> Result<
            crate::boundary_prompts::BoundaryOutcome,
            crate::boundary_prompts::BoundaryUnavailable,
        > {
            self.routes
                .deliver(
                    session_id,
                    org_id,
                    operation_id,
                    message,
                    crate::boundary_prompts::RECORDER_PROMPT_HOLD
                        + crate::boundary_prompts::ANSWER_SLACK,
                )
                .await
        }
    }

    /// notif-routing's review of step A (2026-12-08, defect 1): the recorder
    /// holds a prompt for the agent's boundary for up to two minutes, and the
    /// operation stays in flight meanwhile. A second prompt to the same
    /// session waited for it only 35 s and was then refused, so a busy
    /// session could never be sent two prompts. The second now waits as long
    /// as the first is held, and both reach the recorder, in order.
    ///
    /// Real time: a paused clock would also run out the database pool's
    /// acquire timeout while SQLite works on its own thread.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_second_prompt_waits_while_the_first_is_held_for_the_boundary() {
        use ah_core::task_manager_wire::{
            PROMPT_ACK_DELIVERED, PromptDeliveryAckPayload, TaskManagerMessage,
        };
        let (store, session_id) = delivery_test_session(SessionStatus::Running).await;
        let controller = Arc::new(BoundaryRoutesController {
            routes: crate::boundary_prompts::BoundaryPrompts::default(),
            terminal: Mutex::new(Vec::new()),
        });
        let (link, mut recorder_rx) = tokio::sync::mpsc::unbounded_channel();
        controller.routes.offered(&session_id, &link.downgrade());

        // The recorder holds the first prompt past the time a later prompt
        // used to wait (the agent's turn is still running), then submits it;
        // the second goes in at once.
        let answering = controller.routes.clone();
        let recorder_session = session_id.clone();
        let (first_held_tx, first_held) = tokio::sync::oneshot::channel();
        let mut first_held_tx = Some(first_held_tx);
        let recorder = tokio::spawn(async move {
            let mut typed = Vec::new();
            for hold in [
                LIVE_DELIVERY_ORDER_TIMEOUT + Duration::from_secs(2),
                Duration::ZERO,
            ] {
                let Some(TaskManagerMessage::SendPromptOperation(payload)) =
                    recorder_rx.recv().await
                else {
                    panic!("the recorder got no prompt");
                };
                if let Some(held) = first_held_tx.take() {
                    let _ = held.send(());
                }
                tokio::time::sleep(hold).await;
                typed.push(String::from_utf8(payload.prompt).expect("utf-8"));
                answering.answered(
                    &recorder_session,
                    &PromptDeliveryAckPayload {
                        operation_id: payload.operation_id,
                        accepted: PROMPT_ACK_DELIVERED,
                        detail: Vec::new(),
                    },
                );
            }
            typed
        });

        let first = {
            let (store, controller, session_id) =
                (store.clone(), controller.clone(), session_id.clone());
            tokio::spawn(async move {
                deliver_to_session(
                    store,
                    Some(controller),
                    None,
                    &session_id,
                    SessionStatus::Running,
                    "FIRST-PROMPT",
                    SessionDeliverer::Human,
                )
                .await
            })
        };
        // The second is accepted only once the recorder holds the first.
        first_held.await.expect("the first prompt reached the recorder");
        let second = deliver_to_session(
            store.clone(),
            Some(controller.clone()),
            None,
            &session_id,
            SessionStatus::Running,
            "SECOND-PROMPT",
            SessionDeliverer::Human,
        )
        .await;
        let first = first.await.expect("first delivery task");
        assert!(first.is_ok(), "{first:?}");
        assert!(second.is_ok(), "{second:?}");
        assert_eq!(
            recorder.await.expect("recorder"),
            vec!["FIRST-PROMPT".to_string(), "SECOND-PROMPT".to_string()]
        );
        assert!(controller.terminal.lock().expect("terminal").is_empty());
    }

    /// notif-routing's review of step A (2026-12-08, item 5): the recorder
    /// typed the message and could not read the agent's composer to confirm
    /// the submit. That is not delivered (`specs/REST-Service/API.md`:
    /// delivered means received as a turn of its own), and it is not
    /// ambiguous either: nothing shows the text stayed, and quarantining it
    /// would hold every later message to an agent whose composer the
    /// recorder can never read. It is accepted, with its own evidence, and
    /// the next message goes through.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_submit_the_recorder_could_not_confirm_is_accepted_and_blocks_nothing() {
        let (store, session_id) = delivery_test_session(SessionStatus::Running).await;
        let controller = Arc::new(DeliveryRecordingController::boundary_recorder(
            crate::boundary_prompts::BoundaryOutcome::Unconfirmed,
        ));
        for message in ["FIRST-PROMPT", "SECOND-PROMPT"] {
            let outcome = deliver_to_session(
                store.clone(),
                Some(controller.clone()),
                None,
                &session_id,
                SessionStatus::Running,
                message,
                SessionDeliverer::Human,
            )
            .await;
            assert!(outcome.is_ok(), "{message}: {outcome:?}");
        }
        assert_eq!(controller.boundary_calls().len(), 2);
        let pool = store.session_delivery_pool().expect("durable test pool");
        let operations = SessionDeliveryStore::new(&pool)
            .list_for_session(&session_id)
            .await
            .expect("read the operations");
        assert_eq!(operations.len(), 2, "{operations:?}");
        for operation in &operations {
            assert_eq!(
                operation.delivery_evidence.as_deref(),
                Some(ah_local_db::DELIVERY_EVIDENCE_BOUNDARY_UNCONFIRMED)
            );
            assert_eq!(
                operation.prompt_status(),
                ah_local_db::PromptStatus::Accepted,
                "{operation:?}"
            );
            let journal = store.session_delivery_store(&operation.org_id).expect("journal");
            assert!(
                !journal
                    .mark_processed(&session_id, &operation.operation_id)
                    .await
                    .expect("mark"),
                "an unconfirmed submit is never processed"
            );
        }
    }

    /// The wait for an earlier message in flight still ends (notif-routing,
    /// 2026-12-08): it lasts only while that operation's owner renews its
    /// lease. An owner that died mid-hold stops renewing; its lease expires,
    /// the operation is recovered as uncertain, and the later message is
    /// refused as blocked by it rather than waiting forever.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_later_prompt_behind_an_abandoned_in_flight_one_is_refused_once_its_lease_expires() {
        let (store, session_id) = delivery_test_session(SessionStatus::Running).await;
        let pool = store.session_delivery_pool().expect("real SQLite pool");
        let journal = SessionDeliveryStore::new(&pool);
        let org_id = TenantContext::default().org_id().as_str().to_string();
        let head_id = format!("abandoned-head-{}", uuid::Uuid::new_v4());
        journal
            .enqueue_claimed(
                &NewSessionDelivery {
                    operation_id: head_id.clone(),
                    session_id: session_id.clone(),
                    org_id: org_id.clone(),
                    message: "HELD-PROMPT".into(),
                    idempotency_key: "abandoned head".into(),
                    events: vec![],
                    completion: SessionDeliveryCompletion::Direct,
                },
                "a-server-that-died",
                LIVE_DELIVERY_CLAIM_TTL_SECS,
            )
            .await
            .expect("enqueue the head");
        assert!(
            journal
                .mark_in_flight_if_ordered(
                    &head_id,
                    "a-server-that-died",
                    LIVE_DELIVERY_CLAIM_TTL_SECS
                )
                .await
                .expect("in flight")
        );

        let controller = Arc::new(DeliveryRecordingController::boundary_recorder(
            crate::boundary_prompts::BoundaryOutcome::Delivered,
        ));
        let later = {
            let (store, controller, session_id) =
                (store.clone(), controller.clone(), session_id.clone());
            tokio::spawn(async move {
                deliver_to_session(
                    store,
                    Some(controller),
                    None,
                    &session_id,
                    SessionStatus::Running,
                    "LATER-PROMPT",
                    SessionDeliverer::Human,
                )
                .await
            })
        };
        // While the head's lease is live, the later message waits.
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(!later.is_finished(), "the later message waits for the head");
        // The owner is gone: nothing renews the lease, and it runs out.
        sqlx::query(
            "UPDATE session_delivery_operations SET claim_deadline = '1970-01-01 00:00:00' \
             WHERE operation_id = ?",
        )
        .bind(&head_id)
        .execute(&pool)
        .await
        .expect("expire the head's lease");
        let outcome = tokio::time::timeout(Duration::from_secs(10), later)
            .await
            .expect("the later message's wait ends")
            .expect("delivery task");
        let error = outcome.expect_err("refused behind the uncertain head");
        assert!(error.to_string().contains("uncertain"), "{error}");
        assert!(controller.boundary_calls().is_empty(), "never typed");
        assert_eq!(
            journal.get(&head_id).await.expect("read").expect("head").state,
            SessionDeliveryState::Uncertain
        );
    }

    /// A recorder that predates boundary delivery still gets the terminal
    /// write, and nothing confirms it: the prompt stays accepted, never
    /// reported delivered.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_raw_terminal_write_is_accepted_and_never_reported_delivered() {
        let (store, session_id) = delivery_test_session(SessionStatus::Running).await;
        let controller = Arc::new(DeliveryRecordingController::unavailable_prompt_consumer());
        let outcome = deliver_to_session(
            store.clone(),
            Some(controller.clone()),
            None,
            &session_id,
            SessionStatus::Running,
            "HUB-PROMPT",
            SessionDeliverer::Human,
        )
        .await;
        assert!(outcome.is_ok(), "{outcome:?}");
        assert_eq!(controller.terminal().len(), 1);
        let operation = only_operation(&store, &session_id).await;
        assert_eq!(
            operation.delivery_evidence.as_deref(),
            Some(ah_local_db::DELIVERY_EVIDENCE_TERMINAL_UNVERIFIED)
        );
        assert_eq!(
            operation.prompt_status(),
            ah_local_db::PromptStatus::Accepted
        );
        let journal = store.session_delivery_store(&operation.org_id).expect("journal");
        assert!(
            !journal
                .mark_processed(&session_id, &operation.operation_id)
                .await
                .expect("mark"),
            "only a boundary delivery is processed by its recorder"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn typed_context_accounting_uses_delivered_identity_and_read_only_scope() {
        let (store, session_id) = delivery_test_session(SessionStatus::Running).await;
        let session = store.get_session(&session_id).await.unwrap().unwrap().session;
        let initial = session.task.prompt.clone();
        store
            .add_session_event(
                &session_id,
                SessionEvent::user_input(initial.clone(), "text", None, Some("user".into()), 1),
            )
            .await
            .expect("record initial typed input");
        assert_eq!(
            current_context_chars(&store, &session_id, &session).await.unwrap(),
            initial.chars().count(),
            "the initial typed recording is already represented by task.prompt"
        );
        let controller = Arc::new(DeliveryRecordingController::default());
        let ids = [
            format!("same-text-a-{}", uuid::Uuid::new_v4()),
            format!("same-text-b-{}", uuid::Uuid::new_v4()),
        ];
        for id in [&ids[0], &ids[1], &ids[0]] {
            deliver_prompt_operation(
                store.clone(),
                Some(controller.clone()),
                PromptDeliveryRequest {
                    session_id: &session_id,
                    liveness_status: SessionStatus::Running,
                    message: &initial,
                    deliverer: SessionDeliverer::Human,
                    from: None,
                    operation_id: id.clone(),
                    idempotency_key: "identical input".into(),
                },
            )
            .await
            .expect("deliver two same-text turns and retry the first");
        }
        assert_eq!(
            current_context_chars(&store, &session_id, &session).await.unwrap(),
            3 * initial.chars().count(),
            "both same-text follow-ups count, stable retry and initial recording do not count twice"
        );
        assert_eq!(controller.injected.lock().unwrap().len(), 2);
        store
            .add_session_event(
                &session_id,
                SessionEvent::log(
                    SessionLogLevel::Info,
                    "user: archived input".into(),
                    None,
                    2,
                ),
            )
            .await
            .unwrap();
        store
            .add_session_event(
                &session_id,
                SessionEvent::log(
                    SessionLogLevel::Info,
                    "manager: retained manager event".into(),
                    None,
                    3,
                ),
            )
            .await
            .unwrap();
        let expected = 3 * initial.chars().count() + "archived input".chars().count();
        assert_eq!(
            current_context_chars(&store, &session_id, &session).await.unwrap(),
            expected,
            "legacy user history remains counted and manager history remains excluded"
        );

        let pool = store.session_delivery_pool().expect("real SQLite pool");
        let journal = SessionDeliveryStore::new(&pool);
        let org_id = TenantContext::default().org_id().as_str().to_string();
        assert_eq!(
            journal.list_delivered_for_session(&session_id, &org_id).await.unwrap().len(),
            2
        );
        assert!(
            journal
                .list_delivered_for_session(&session_id, "different-org")
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            journal
                .list_delivered_for_session("different-session", &org_id)
                .await
                .unwrap()
                .is_empty()
        );
        let pending_id = format!("expired-context-{}", uuid::Uuid::new_v4());
        journal
            .enqueue_claimed(
                &NewSessionDelivery {
                    operation_id: pending_id.clone(),
                    session_id: session_id.clone(),
                    org_id: org_id.clone(),
                    message: "not delivered".into(),
                    idempotency_key: "expired context control".into(),
                    events: vec![],
                    completion: SessionDeliveryCompletion::Direct,
                },
                "context-read-control",
                30,
            )
            .await
            .expect("create actual claimed row");
        sqlx::query("UPDATE session_delivery_operations SET claim_deadline = '1970-01-01 00:00:00' WHERE operation_id = ?")
            .bind(&pending_id).execute(&pool).await.unwrap();
        let before = journal.get(&pending_id).await.unwrap().unwrap();
        assert_eq!(before.state, SessionDeliveryState::Claimed);
        assert_eq!(
            current_context_chars(&store, &session_id, &session).await.unwrap(),
            expected,
            "an unacknowledged input cannot consume delivered context"
        );
        let after = journal.get(&pending_id).await.unwrap().unwrap();
        assert_eq!(
            after.state, before.state,
            "context read cannot recover or reject an expired claim"
        );
        assert_eq!(after.claim_owner, before.claim_owner);
        assert_eq!(after.claim_deadline, before.claim_deadline);
        assert_eq!(after.attempt, before.attempt);
        for payload in [
            "not JSON".to_string(),
            serde_json::to_string(&SessionEvent::status(SessionStatus::Running, 1)).unwrap(),
            serde_json::to_string(&SessionEvent::user_input(
                "different immutable content".into(),
                "text",
                None,
                None,
                1,
            ))
            .unwrap(),
        ] {
            let corrupt = serde_json::to_string(&vec![DurableDeliveryEvent {
                kind: "user_input".into(),
                payload,
            }])
            .unwrap();
            sqlx::query(
                "UPDATE session_delivery_operations SET events_json = ? WHERE operation_id = ?",
            )
            .bind(corrupt)
            .bind(&ids[0])
            .execute(&pool)
            .await
            .unwrap();
            assert!(
                matches!(
                    current_context_chars(&store, &session_id, &session).await,
                    Err(ServerError::Internal(_))
                ),
                "invalid typed delivered history must fail admission accounting rather than be excluded"
            );
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn human_prompt_history_is_typed_once_across_retry_and_cold_restart() {
        let log = FailureLog::new("human-prompt-typed-history-retry-restart");
        let temp = tempfile::tempdir().expect("create real SQLite fixture");
        let database_url = format!("sqlite:{}", temp.path().join("history.sqlite").display());
        let operation_id = format!("typed-human-{}", uuid::Uuid::new_v4());
        let message = "A follow-up\nwith unchanged human context";
        let assistant = SessionEvent::log(
            SessionLogLevel::Info,
            "user: is a legitimate prefix in this assistant explanation".into(),
            None,
            1,
        );
        let controller = Arc::new(DeliveryRecordingController::default());
        let session_id;
        let original_history;
        {
            let db = Arc::new(
                Database::open(&database_url, &PoolConfig::default())
                    .await
                    .expect("open file SQLite"),
            );
            let store: Arc<dyn SessionStore> = Arc::new(DatabaseSessionStore::new(db.clone()));
            session_id = store
                .create_session(&resume_test_request())
                .await
                .expect("create real session")
                .pop()
                .expect("session id");
            let mut session = store.get_session(&session_id).await.expect("load session").unwrap();
            session.session.status = SessionStatus::Running;
            store.update_session(&session_id, &session).await.expect("persist live status");
            store
                .add_session_event(&session_id, assistant.clone())
                .await
                .expect("record assistant prose");
            for _ in 0..2 {
                deliver_prompt_operation(
                    store.clone(),
                    Some(controller.clone()),
                    PromptDeliveryRequest {
                        session_id: &session_id,
                        liveness_status: SessionStatus::Running,
                        message,
                        deliverer: SessionDeliverer::Human,
                        from: None,
                        operation_id: operation_id.clone(),
                        idempotency_key: "exact human payload".into(),
                    },
                )
                .await
                .expect("deliver or replay exact stable human operation");
            }
            let operation = SessionDeliveryStore::new(db.pool())
                .get(&operation_id)
                .await
                .expect("load journal")
                .expect("journal row");
            assert_eq!(operation.state, SessionDeliveryState::Delivered);
            assert!(operation.projection_completed_at.is_some());
            assert_eq!(operation.events.len(), 1);
            assert_eq!(operation.events[0].kind, "user_input");
            let org_id = TenantContext::default().org_id().as_str().to_string();
            let scoped = SessionDeliveryStore::for_database(db.as_ref(), &org_id);
            assert_eq!(
                scoped.list_delivered_for_session(&session_id, &org_id).await.unwrap().len(),
                1
            );
            assert!(
                matches!(
                    scoped.list_delivered_for_session(&session_id, "different-org").await,
                    Err(SessionDeliveryStoreError::Invalid(_))
                ),
                "request scope cannot be overridden by a query argument"
            );
            original_history =
                store.get_session_events(&session_id).await.expect("load projected history");
            log.record(format!(
                "journal={operation:?} history={original_history:?}"
            ));
            db.pool().close().await;
        }
        let db = Arc::new(
            Database::open(&database_url, &PoolConfig::default())
                .await
                .expect("reopen SQLite"),
        );
        let store: Arc<dyn SessionStore> = Arc::new(DatabaseSessionStore::new(db.clone()));
        deliver_prompt_operation(
            store.clone(),
            Some(controller.clone()),
            PromptDeliveryRequest {
                session_id: &session_id,
                liveness_status: SessionStatus::Running,
                message,
                deliverer: SessionDeliverer::Human,
                from: None,
                operation_id,
                idempotency_key: "exact human payload".into(),
            },
        )
        .await
        .expect("cold replay must not redispatch");
        let history = store.get_session_events(&session_id).await.expect("cold history");
        assert_eq!(
            history, original_history,
            "cold exact replay cannot append or change roles"
        );
        let inputs: Vec<_> = history
            .iter()
            .filter_map(|event| match event {
                SessionEvent::UserInput(input) => Some(input),
                _ => None,
            })
            .collect();
        assert_eq!(
            inputs.len(),
            1,
            "host journal projects exactly one actual delivered human input"
        );
        assert_eq!(inputs[0].content, message.as_bytes());
        assert_eq!(inputs[0].input_type, b"text");
        assert_eq!(inputs[0].user_name.as_deref(), Some(b"user".as_slice()));
        assert_eq!(inputs[0].user_id, None);
        assert_eq!(
            history.iter().filter(|event| **event == assistant).count(),
            1,
            "legitimate assistant text starting user: must stay intact"
        );
        assert!(
            !history.iter().any(|event| matches!(event, SessionEvent::Log(entry)
            if entry.message == format!("user: {message}").as_bytes())),
            "human delivery cannot masquerade as assistant output"
        );
        assert_eq!(
            *controller.injected.lock().expect("real delivery boundary records"),
            vec![(session_id, message.to_string())],
            "stable retries must not resend a turn"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn nonhuman_delivery_retains_log_and_participant_role_precedence() {
        let mut peer = Participant::from_deliverer(SessionDeliverer::System);
        peer.kind = ah_rest_api_contract::ParticipantKind::PeerAgent;
        for (deliverer, participant, human) in [
            (SessionDeliverer::Manager, None, false),
            (SessionDeliverer::System, None, false),
            (SessionDeliverer::Human, Some(peer), false),
            (
                SessionDeliverer::System,
                Some(Participant::from_deliverer(SessionDeliverer::Human)),
                true,
            ),
        ] {
            let (store, session_id) = delivery_test_session(SessionStatus::Running).await;
            let controller = Arc::new(DeliveryRecordingController::default());
            deliver_to_session_as(
                store.clone(),
                Some(controller.clone()),
                None,
                &session_id,
                SessionStatus::Running,
                "role precedence control",
                deliverer,
                participant,
            )
            .await
            .expect("deliver actual journal operation");
            let delivered = controller.injected.lock().expect("controller records")[0].1.clone();
            let history = store.get_session_events(&session_id).await.expect("projected history");
            let inputs: Vec<_> = history
                .iter()
                .filter_map(|event| match event {
                    SessionEvent::UserInput(input) => Some(input),
                    _ => None,
                })
                .collect();
            assert_eq!(inputs.len(), usize::from(human));
            if human {
                assert_eq!(inputs[0].content, delivered.as_bytes());
            } else {
                assert!(
                    history.iter().any(|event| matches!(event, SessionEvent::Log(entry)
                    if entry.message == format!("user: {delivered}").as_bytes())),
                    "existing nonhuman journal payload must remain unchanged"
                );
            }
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn live_bridge_reports_snapshot_but_revalidates_prompt_at_send_boundary() {
        let log = FailureLog::new("live-bridge-structured-capability");
        let recording = Arc::new(DeliveryRecordingController::default());
        let controller: Arc<dyn TaskController> = recording.clone();
        let initially_unready =
            LiveAgentBridge::new("direct-session", controller.clone(), true, false);
        let available = LiveAgentBridge::new("acp-session", controller, true, true);
        let send_result = initially_unready
            .send_input(AgentInput::Prompt("registered after snapshot".to_string()))
            .await;
        log.record(format!(
            "initially_unready={:?} available={:?} send_result={send_result:?}",
            initially_unready.capabilities(),
            available.capabilities(),
        ));

        assert!(!initially_unready.capabilities().structured_prompt);
        assert!(available.capabilities().structured_prompt);
        send_result.expect("authoritative send must revalidate a late subscriber");
        assert_eq!(
            recording.injected.lock().expect("injection records").as_slice(),
            &[(
                "direct-session".to_string(),
                "registered after snapshot".to_string()
            )]
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn attributed_delivery_restores_roster_and_records_repeat_sender_active() {
        let log = FailureLog::new("attributed-delivery-restores-roster");
        let (store, session_id) = delivery_test_session(SessionStatus::Running).await;
        let mut participant = Participant::from_deliverer(SessionDeliverer::Human);
        participant.participant_id = "owner-42".to_string();
        participant.display_name = "Alice".to_string();
        store
            .add_session_event(
                &session_id,
                SessionEvent::participant(
                    &participant,
                    ah_rest_api_contract::ParticipantTransition::Joined,
                    1,
                ),
            )
            .await
            .expect("seed durable roster");
        store
            .add_session_event(
                &session_id,
                SessionEvent::context_injection(
                    ContextInjectionTag::Preamble,
                    None,
                    ah_rest_api_contract::MULTI_PARTICIPANT_PREAMBLE,
                    2,
                ),
            )
            .await
            .expect("seed durable preamble");
        let before = store.get_session_events(&session_id).await.expect("read seeded events").len();
        let controller = Arc::new(DeliveryRecordingController::default());

        let result = deliver_to_session_as(
            store.clone(),
            Some(controller.clone()),
            None,
            &session_id,
            SessionStatus::Running,
            "repeat delivery",
            SessionDeliverer::Human,
            Some(participant),
        )
        .await;
        let events = store.get_session_events(&session_id).await.expect("read events");
        let appended = &events[before..];
        log.record(format!("result={result:?}\nappended={appended:?}"));

        assert_eq!(
            result.expect("repeat attributed delivery"),
            SessionDeliveryOutcome::PushedToLive
        );
        assert!(appended.iter().any(|event| matches!(
            event,
            SessionEvent::Participant(event)
                if event.transition == ah_rest_api_contract::ParticipantTransition::Active
        )));
        assert!(appended.iter().all(|event| !matches!(
            event,
            SessionEvent::Participant(event)
                if event.transition == ah_rest_api_contract::ParticipantTransition::Joined
        )));
        assert!(appended.iter().all(|event| !matches!(
            event,
            SessionEvent::ContextInjection(event)
                if event.tag == ContextInjectionTag::Preamble
        )));
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn rejected_attributed_delivery_does_not_notify_lifecycle_observer() {
        let log = FailureLog::new("rejected-attributed-delivery-no-observer-events");
        let (store, session_id) = delivery_test_session(SessionStatus::Running).await;
        let controller = Arc::new(DeliveryRecordingController::refusing_injection());
        let observer = Arc::new(ExternalLifecycleRecorder::default());
        let before = store.get_session_events(&session_id).await.expect("read initial events");

        let result = deliver_to_session_as(
            store.clone(),
            Some(controller),
            Some(observer.clone()),
            &session_id,
            SessionStatus::Running,
            "must reject",
            SessionDeliverer::Human,
            Some(Participant::from_deliverer(SessionDeliverer::Human)),
        )
        .await;
        let events = store.get_session_events(&session_id).await.expect("read events");
        let observer_events = observer.events.lock().expect("external event records").clone();
        let observer_statuses = observer.statuses.lock().expect("external status records").clone();
        log.record(format!(
            "result={result:?}\nevents={events:?}\nobserver_events={observer_events:?}\nobserver_statuses={observer_statuses:?}"
        ));

        assert!(matches!(result, Err(ServerError::Internal(_))));
        assert_eq!(
            events, before,
            "rejected delivery must not persist lifecycle/history"
        );
        assert!(
            observer_events.is_empty() && observer_statuses.is_empty(),
            "rejected delivery must not notify an observer as if it succeeded"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn pretransport_history_freeze_failure_closes_the_live_claim() {
        let log = FailureLog::new("pretransport-history-freeze-closes-claim");
        let (store, session_id) = delivery_test_session(SessionStatus::Running).await;
        let pool = store.session_delivery_pool().expect("durable test pool");
        sqlx::query(
            "CREATE TRIGGER reject_delivery_event_freeze \
             BEFORE UPDATE OF events_json ON session_delivery_operations \
             BEGIN SELECT RAISE(FAIL, 'injected event freeze failure'); END",
        )
        .execute(&pool)
        .await
        .expect("install focused pretransport failure trigger");
        let controller = Arc::new(DeliveryRecordingController::default());
        let before = store.get_session_events(&session_id).await.expect("read initial events");

        let result = deliver_to_session(
            store.clone(),
            Some(controller.clone()),
            None,
            &session_id,
            SessionStatus::Running,
            "must not survive a failed history freeze",
            SessionDeliverer::Human,
        )
        .await;
        let operations = SessionDeliveryStore::new(&pool)
            .list_for_session(&session_id)
            .await
            .expect("read failed operation");
        let after = store.get_session_events(&session_id).await.expect("read final events");
        log.record(format!(
            "result={result:?}\noperations={operations:?}\nbefore={before:?}\nafter={after:?}"
        ));

        assert!(matches!(result, Err(ServerError::Internal(_))));
        assert_eq!(operations.len(), 1);
        assert_eq!(
            operations[0].state,
            SessionDeliveryState::Rejected,
            "a pretransport persistence failure must not leave a live claim that a caller could mistake for accepted work"
        );
        assert!(
            controller.injected.lock().expect("injection records").is_empty(),
            "transport must not start after durable history freezing fails"
        );
        assert_eq!(after, before, "failed delivery must not publish history");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn explicit_direct_rejection_is_not_silently_drained_after_registration() {
        let log = FailureLog::new("direct-rejection-no-later-auto-delivery");
        let (store, session_id) = delivery_test_session(SessionStatus::Running).await;
        // Neither a structured consumer nor a terminal: the only shape that is
        // still refused once delivery falls back to the PTY.
        let controller = Arc::new(DeliveryRecordingController::unreachable_session());
        let before = store.get_session_events(&session_id).await.expect("read initial events");

        let delivery = deliver_to_session_as(
            store.clone(),
            Some(controller),
            None,
            &session_id,
            SessionStatus::Running,
            "caller was told this was rejected",
            SessionDeliverer::Human,
            None,
        )
        .await;
        let pool = store.session_delivery_pool().expect("durable test pool");
        let durable_before = SessionDeliveryStore::new(&pool)
            .list_for_session(&session_id)
            .await
            .expect("read rejected durable operation");
        let subscribers = ah_core::structured_prompt::PromptSubscriberRegistry::new();
        let (_subscriber_id, mut requests) = subscribers.register(session_id.clone()).await;
        let drain = tokio::time::timeout(
            Duration::from_millis(250),
            drain_registered_session_inbox(
                store.clone(),
                subscribers.clone(),
                session_id.clone(),
                Some(
                    SessionDeliveryStore::new(&pool)
                        .delivery_sequence_watermark(&session_id)
                        .await
                        .expect("capture registration recovery watermark"),
                ),
            ),
        )
        .await;
        let unexpected_request = requests.try_recv();
        let durable_after = SessionDeliveryStore::new(&pool)
            .list_for_session(&session_id)
            .await
            .expect("read operation after registration drain");
        let events_after = store.get_session_events(&session_id).await.expect("read final events");
        log.record(format!(
            "delivery={delivery:?}\ndurable_before={durable_before:?}\ndrain={drain:?}\nunexpected_request={unexpected_request:?}\ndurable_after={durable_after:?}\nevents_after={events_after:?}"
        ));

        assert!(matches!(
            delivery,
            Err(ServerError::StructuredPromptUnavailable(_))
        ));
        assert_eq!(durable_before.len(), 1);
        assert_eq!(durable_before[0].state, SessionDeliveryState::Rejected);
        assert!(
            matches!(drain, Ok(Ok(()))),
            "registration drain must finish without resending: {drain:?}"
        );
        assert!(matches!(
            unexpected_request,
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ));
        assert_eq!(durable_after[0].state, SessionDeliveryState::Rejected);
        assert_eq!(
            events_after, before,
            "rejected direct input must never enter history"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn cancelled_dormant_request_claim_expires_rejected_without_later_delivery() {
        let log = FailureLog::new("cancelled-dormant-request-no-later-delivery");
        let (store, session_id) = delivery_test_session(SessionStatus::Paused).await;
        let pool = store.session_delivery_pool().expect("durable test pool");
        let controller = Arc::new(BlockingResumeController::new());
        let operation_id = format!("cancelled-dormant-{}", uuid::Uuid::new_v4());
        let before = store.get_session_events(&session_id).await.expect("read initial events");

        let delivery_store = store.clone();
        let delivery_controller = controller.clone();
        let delivery_session_id = session_id.clone();
        let delivery_operation_id = operation_id.clone();
        let delivery = tokio::spawn(async move {
            deliver_prompt_operation(
                delivery_store,
                Some(delivery_controller),
                PromptDeliveryRequest {
                    session_id: &delivery_session_id,
                    liveness_status: SessionStatus::Paused,
                    message: "caller disconnected before dormant transport",
                    deliverer: SessionDeliverer::Human,
                    from: None,
                    operation_id: delivery_operation_id,
                    idempotency_key: "cancelled-dormant-request-payload".to_string(),
                },
            )
            .await
        });
        tokio::time::timeout(Duration::from_secs(1), controller.resume_entered.notified())
            .await
            .expect("dormant materializer reached the blocking resume boundary");

        let claimed = SessionDeliveryStore::new(&pool)
            .get(&operation_id)
            .await
            .expect("read caller-owned operation")
            .expect("caller-owned operation exists");
        assert_eq!(claimed.state, SessionDeliveryState::Claimed);
        assert!(
            claimed
                .claim_owner
                .as_deref()
                .is_some_and(|owner| owner.starts_with("rest-delivery-")),
            "the initiating HTTP request must retain the pre-transport lease"
        );

        delivery.abort();
        assert!(
            delivery.await.expect_err("delivery future must be cancelled").is_cancelled(),
            "test must cancel at the caller-owned pre-transport boundary"
        );
        sqlx::query(
            "UPDATE session_delivery_operations SET claim_deadline = '1970-01-01 00:00:00' \
             WHERE operation_id = ?",
        )
        .bind(&operation_id)
        .execute(&pool)
        .await
        .expect("expire abandoned caller lease");
        SessionDeliveryStore::new(&pool)
            .recover_stale_claims()
            .await
            .expect("recover abandoned caller lease");

        let subscribers = ah_core::structured_prompt::PromptSubscriberRegistry::new();
        let (_subscriber_id, mut requests) = subscribers.register(session_id.clone()).await;
        let watermark = SessionDeliveryStore::new(&pool)
            .delivery_sequence_watermark(&session_id)
            .await
            .expect("capture registration watermark");
        let drain = drain_registered_session_inbox(
            store.clone(),
            subscribers.clone(),
            session_id.clone(),
            Some(watermark),
        )
        .await;
        let recovered = SessionDeliveryStore::new(&pool)
            .get(&operation_id)
            .await
            .expect("read recovered operation")
            .expect("recovered operation exists");
        let after = store.get_session_events(&session_id).await.expect("read final events");
        let unexpected_request = requests.try_recv();
        log.record(format!(
            "claimed={claimed:?}\ndrain={drain:?}\nrecovered={recovered:?}\n\
             unexpected_request={unexpected_request:?}\nafter={after:?}"
        ));

        drain.expect("registration recovery must ignore rejected caller operation");
        assert_eq!(recovered.state, SessionDeliveryState::Rejected);
        assert!(matches!(
            unexpected_request,
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ));
        assert!(controller.injected.lock().expect("injection records").is_empty());
        assert_eq!(
            &after[..before.len()],
            before.as_slice(),
            "registration must preserve the existing history prefix"
        );
        assert_eq!(
            after.len(),
            before.len() + 1,
            "runtime registration may publish only its Running status"
        );
        assert!(matches!(
            after.last(),
            Some(SessionEvent::Status(event)) if event.status == SessionStatus::Running
        ));
        assert!(
            !after.iter().any(|event| matches!(
                event,
                SessionEvent::UserInput(_) | SessionEvent::SessionResumed(_)
            )),
            "cancelled request must publish neither input nor resume history"
        );
    }

    /// A REST-launched session is a one-turn, non-interactive ACP launch, so it
    /// never registers a structured-prompt consumer. Delivery is
    /// liveness-agnostic, so the answer goes to the PTY that wraps its TUI and
    /// the request still reaches `answered`: `specs/REST-Service/API.md` admits
    /// `409` on this route only for a request that is already `answered`,
    /// `expired` or `withdrawn`, and `specs/Agent-Feedback.md` has the asking
    /// agent blocking on this very row ("Poll until `status != \"pending\"`").
    ///
    /// The terminal write is the delivery, and the row, the canonical history
    /// and the durable operation still finalize in one transaction.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn live_feedback_answer_without_prompt_consumer_is_delivered_through_the_terminal() {
        let log = FailureLog::new("feedback-response-delivered-through-terminal");
        let (session_store, session_id) = delivery_test_session(SessionStatus::Running).await;
        let pool = session_store.session_delivery_pool().expect("durable test pool");
        let tenant = TenantContext::default();
        let task_id = format!("feedback-delivery-task-{}", uuid::Uuid::new_v4());
        TaskStore::new(&pool, &tenant)
            .create(&CreateTaskParams {
                id: Some(TaskId(task_id.clone())),
                prompt: "atomic feedback delivery".to_string(),
                workspace_path: None,
                created_by_user_id: None,
            })
            .await
            .expect("create feedback task");
        let feedback = FeedbackRequestStore::new(&pool, &tenant)
            .create(&CreateFeedbackRequestParams {
                questions: None,
                task_id,
                feedback_type: FeedbackType::Question,
                question: "Proceed?".to_string(),
                options: None,
                attachments: None,
                context: None,
                session_id: Some(session_id.clone()),
                content_dir: None,
                timeout: None,
                expires_at: None,
                origin: None,
            })
            .await
            .expect("create pending feedback");
        let original_event = SessionEvent::log(
            SessionLogLevel::Info,
            "feedback_responded original".to_string(),
            None,
            100,
        );
        let before = session_store
            .get_session_events(&session_id)
            .await
            .expect("read history before response");

        let controller = Arc::new(DeliveryRecordingController::unavailable_prompt_consumer());
        let delivered = deliver_feedback_response(
            session_store.clone(),
            Some(controller.clone()),
            FeedbackResponseRequest {
                session_id: &session_id,
                liveness_status: SessionStatus::Running,
                message: "yes\n\nbecause",
                response_event: original_event.clone(),
                feedback_id: feedback.id.0,
                response_json: r#"{"text":"yes"}"#.to_string(),
                response_comment: Some("because".to_string()),
                responder_user_id: Some("user-42".to_string()),
                deliverer: SessionDeliverer::Human,
            },
        )
        .await;
        let finalized = FeedbackRequestStore::new(&pool, &tenant)
            .get(FeedbackRequestId(feedback.id.0))
            .await
            .expect("read finalized feedback")
            .expect("feedback remains present");
        let final_history = session_store
            .get_session_events(&session_id)
            .await
            .expect("read finalized history");
        let operation_id = stable_session_delivery_operation_id(
            tenant.org_id().as_str(),
            &session_id,
            "feedback",
            &feedback.id.0.to_string(),
        );
        let operation = SessionDeliveryStore::new(&pool)
            .get(&operation_id)
            .await
            .expect("read finalized operation")
            .expect("operation exists");
        let injected = controller.injected.lock().expect("injection records").clone();
        let terminal = controller.terminal();
        log.record(format!(
            "delivered={delivered:?} finalized={finalized:?} operation={operation:?} \
             injected={injected:?} terminal={terminal:?} before={before:?} \
             final_history={final_history:?}"
        ));

        assert!(matches!(
            delivered,
            Ok(SessionDeliveryOutcome::PushedToLive)
        ));
        assert_eq!(finalized.status, FeedbackStatus::Answered);
        assert_eq!(finalized.response, Some(serde_json::json!({"text": "yes"})));
        assert_eq!(finalized.response_comment.as_deref(), Some("because"));
        assert_eq!(finalized.responder_user_id.as_deref(), Some("user-42"));
        assert_eq!(operation.state, SessionDeliveryState::Delivered);
        assert_eq!(
            operation.events[0].payload,
            serde_json::to_string(&original_event).unwrap()
        );
        assert_eq!(
            final_history.len(),
            before.len() + operation.events.len(),
            "the acknowledged answer publishes exactly its durable events"
        );
        assert!(
            injected.is_empty(),
            "a session without a structured consumer receives no structured prompt: {injected:?}"
        );
        assert_eq!(
            terminal,
            vec![(session_id.clone(), "yes\n\nbecause".to_string())],
            "the answer must actually reach the agent through its terminal"
        );
    }

    /// The retry half of the feedback-delivery contract, kept from the test
    /// that used to pin the (spec-contradicting) rejection of a live answer.
    ///
    /// A status flip at the transport boundary is still a pre-transport
    /// rejection under the feedback-source acknowledgement, because nothing
    /// was ever offered to the transport. The exact retry must then adopt the
    /// first caller's immutable durable payload rather than its own
    /// regenerated wall-clock metadata.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn rejected_feedback_answer_retry_adopts_the_original_durable_payload() {
        let log = FailureLog::new("feedback-response-retry-adopts-original-payload");
        let (session_store, session_id) = delivery_test_session(SessionStatus::Running).await;
        let pool = session_store.session_delivery_pool().expect("durable test pool");
        let tenant = TenantContext::default();
        let org_id = tenant.org_id().as_str().to_string();
        let task_id = format!("feedback-retry-task-{}", uuid::Uuid::new_v4());
        TaskStore::new(&pool, &tenant)
            .create(&CreateTaskParams {
                id: Some(TaskId(task_id.clone())),
                prompt: "feedback retry payload".to_string(),
                workspace_path: None,
                created_by_user_id: None,
            })
            .await
            .expect("create feedback task");
        let feedback = FeedbackRequestStore::new(&pool, &tenant)
            .create(&CreateFeedbackRequestParams {
                questions: None,
                task_id,
                feedback_type: FeedbackType::Question,
                question: "Proceed?".to_string(),
                options: None,
                attachments: None,
                context: None,
                session_id: Some(session_id.clone()),
                content_dir: None,
                timeout: None,
                expires_at: None,
                origin: None,
            })
            .await
            .expect("create pending feedback");
        let operation_id = stable_session_delivery_operation_id(
            &org_id,
            &session_id,
            "feedback",
            &feedback.id.0.to_string(),
        );
        let completion = SessionDeliveryCompletion::Feedback {
            feedback_id: feedback.id.0,
            response_json: r#"{"text":"yes"}"#.to_string(),
            response_comment: Some("because".to_string()),
            responder_user_id: Some("user-42".to_string()),
        };
        let feedback_inbox = |context_event: SessionEvent| {
            RestSessionInbox::new(RestSessionInboxConfig {
                session_store: session_store.clone(),
                operation_id: operation_id.clone(),
                org_id: org_id.clone(),
                recording: RecordingLifecycleSink::new(),
                context_events: vec![context_event],
                history_actor: "user",
                human_input: true,
                completion: completion.clone(),
                idempotency_key: "feedback retry exact payload".to_string(),
            })
        };

        let original_event = SessionEvent::log(
            SessionLogLevel::Info,
            "feedback_responded original".to_string(),
            None,
            100,
        );
        let inbox = feedback_inbox(original_event.clone());
        inbox
            .enqueue(&session_id, "yes\n\nbecause")
            .await
            .expect("durably enqueue and claim the live answer");
        let mut stopped = session_store
            .get_session(&session_id)
            .await
            .expect("read live session")
            .expect("live session exists");
        stopped.session.status = SessionStatus::Stopped;
        session_store
            .update_session(&session_id, &stopped)
            .await
            .expect("stop the session before the transport check");
        let before = session_store
            .get_session_events(&session_id)
            .await
            .expect("read history before the rejected attempt");
        let rejecting_controller =
            Arc::new(DeliveryRecordingController::unavailable_prompt_consumer());
        let rejected = LiveAgentBridge::new(&session_id, rejecting_controller.clone(), true, false)
            .with_session_store(session_store.clone())
            .with_durable_inbox(inbox.clone())
            .send_input(AgentInput::Prompt("yes\n\nbecause".to_string()))
            .await;
        let after_rejection = FeedbackRequestStore::new(&pool, &tenant)
            .get(FeedbackRequestId(feedback.id.0))
            .await
            .expect("read feedback after rejection")
            .expect("feedback remains present");
        let rejected_operation = SessionDeliveryStore::new(&pool)
            .get(&operation_id)
            .await
            .expect("read rejected operation")
            .expect("operation exists");
        let rejected_history = session_store
            .get_session_events(&session_id)
            .await
            .expect("read history after rejection");

        let mut running = stopped;
        running.session.status = SessionStatus::Running;
        session_store
            .update_session(&session_id, &running)
            .await
            .expect("restore the live session for the retry");
        let retry_event = SessionEvent::log(
            SessionLogLevel::Info,
            "feedback_responded regenerated metadata".to_string(),
            None,
            999,
        );
        let retry_inbox = feedback_inbox(retry_event);
        retry_inbox
            .enqueue(&session_id, "yes\n\nbecause")
            .await
            .expect("re-arm the known-not-delivered operation");
        let controller = Arc::new(DeliveryRecordingController::default());
        let delivered = LiveAgentBridge::new(&session_id, controller.clone(), true, true)
            .with_session_store(session_store.clone())
            .with_durable_inbox(retry_inbox.clone())
            .send_input(AgentInput::Prompt("yes\n\nbecause".to_string()))
            .await;
        let newly_finalized = retry_inbox.finalize().await;
        let finalized = FeedbackRequestStore::new(&pool, &tenant)
            .get(FeedbackRequestId(feedback.id.0))
            .await
            .expect("read finalized feedback")
            .expect("feedback remains present");
        let operation = SessionDeliveryStore::new(&pool)
            .get(&operation_id)
            .await
            .expect("read finalized operation")
            .expect("operation exists");
        log.record(format!(
            "rejected={rejected:?} after_rejection={after_rejection:?} \
             rejected_operation={rejected_operation:?} rejected_history={rejected_history:?} \
             before={before:?} delivered={delivered:?} newly_finalized={newly_finalized:?} \
             finalized={finalized:?} operation={operation:?}"
        ));

        assert!(matches!(rejected, Err(RunningAgentError::NotRunning(_))));
        assert_eq!(rejected_operation.state, SessionDeliveryState::Rejected);
        assert_eq!(after_rejection.status, FeedbackStatus::Pending);
        assert!(after_rejection.response.is_none());
        assert_eq!(rejected_history, before);
        assert!(
            rejecting_controller.injected.lock().expect("injection records").is_empty()
                && rejecting_controller.terminal().is_empty(),
            "a pre-transport rejection must reach neither transport"
        );

        assert!(delivered.is_ok(), "the exact retry delivers: {delivered:?}");
        assert!(newly_finalized.expect("finalize the retried answer"));
        assert_eq!(finalized.status, FeedbackStatus::Answered);
        assert_eq!(operation.state, SessionDeliveryState::Delivered);
        assert_eq!(
            operation.events[0].payload,
            serde_json::to_string(&original_event).unwrap(),
            "an exact retry must adopt the first caller's immutable durable payload"
        );
    }

    /// The one shape that is still refused: the store reports the session
    /// running, but it has neither a structured-prompt consumer nor a recorder
    /// connection, so no transport can carry the answer. That must be an
    /// honest error naming both causes -- never a silent drop and never a
    /// finalized row.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn live_delivery_without_consumer_or_terminal_is_rejected_without_history() {
        let log = FailureLog::new("feedback-response-unreachable-session");
        let (session_store, session_id) = delivery_test_session(SessionStatus::Running).await;
        let pool = session_store.session_delivery_pool().expect("durable test pool");
        let tenant = TenantContext::default();
        let task_id = format!("feedback-unreachable-task-{}", uuid::Uuid::new_v4());
        TaskStore::new(&pool, &tenant)
            .create(&CreateTaskParams {
                id: Some(TaskId(task_id.clone())),
                prompt: "unreachable live session".to_string(),
                workspace_path: None,
                created_by_user_id: None,
            })
            .await
            .expect("create feedback task");
        let feedback = FeedbackRequestStore::new(&pool, &tenant)
            .create(&CreateFeedbackRequestParams {
                questions: None,
                task_id,
                feedback_type: FeedbackType::Question,
                question: "Proceed?".to_string(),
                options: None,
                attachments: None,
                context: None,
                session_id: Some(session_id.clone()),
                content_dir: None,
                timeout: None,
                expires_at: None,
                origin: None,
            })
            .await
            .expect("create pending feedback");
        let before = session_store
            .get_session_events(&session_id)
            .await
            .expect("read history before response");

        let rejected = deliver_feedback_response(
            session_store.clone(),
            Some(Arc::new(DeliveryRecordingController::unreachable_session())),
            FeedbackResponseRequest {
                session_id: &session_id,
                liveness_status: SessionStatus::Running,
                message: "yes",
                response_event: SessionEvent::log(
                    SessionLogLevel::Info,
                    "feedback_responded unreachable".to_string(),
                    None,
                    100,
                ),
                feedback_id: feedback.id.0,
                response_json: r#"{"text":"yes"}"#.to_string(),
                response_comment: None,
                responder_user_id: None,
                deliverer: SessionDeliverer::Human,
            },
        )
        .await;
        let operation_id = stable_session_delivery_operation_id(
            tenant.org_id().as_str(),
            &session_id,
            "feedback",
            &feedback.id.0.to_string(),
        );
        let operation = SessionDeliveryStore::new(&pool)
            .get(&operation_id)
            .await
            .expect("read rejected operation")
            .expect("operation exists");
        let stored = FeedbackRequestStore::new(&pool, &tenant)
            .get(FeedbackRequestId(feedback.id.0))
            .await
            .expect("read feedback after rejection")
            .expect("feedback remains present");
        let after = session_store
            .get_session_events(&session_id)
            .await
            .expect("read history after rejection");
        log.record(format!(
            "rejected={rejected:?} operation={operation:?} stored={stored:?} \
             before={before:?} after={after:?}"
        ));

        match rejected {
            Err(ServerError::StructuredPromptUnavailable(detail)) => {
                assert!(
                    detail.contains("no live prompt subscriber")
                        && detail.contains("terminal delivery also failed"),
                    "the failure must name both transports: {detail}"
                );
            }
            other => panic!("an unreachable live session must fail honestly: {other:?}"),
        }
        assert_eq!(operation.state, SessionDeliveryState::Rejected);
        assert_eq!(stored.status, FeedbackStatus::Pending);
        assert_eq!(after, before, "a refused delivery must not publish history");
    }

    /// An ambiguous transport outcome is never known-not-delivered, so it is
    /// quarantined for explicit reconciliation instead of being consumed by
    /// the pending request.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn ambiguous_feedback_transport_stays_uncertain_and_pending() {
        let log = FailureLog::new("feedback-ambiguous-transport-stays-uncertain");
        let (session_store, session_id) = delivery_test_session(SessionStatus::Running).await;
        let pool = session_store.session_delivery_pool().expect("durable test pool");
        let tenant = TenantContext::default();
        let task_id = format!("feedback-ambiguous-task-{}", uuid::Uuid::new_v4());
        TaskStore::new(&pool, &tenant)
            .create(&CreateTaskParams {
                id: Some(TaskId(task_id.clone())),
                prompt: "ambiguous feedback transport".to_string(),
                workspace_path: None,
                created_by_user_id: None,
            })
            .await
            .expect("create feedback task");
        let feedback = FeedbackRequestStore::new(&pool, &tenant)
            .create(&CreateFeedbackRequestParams {
                questions: None,
                task_id,
                feedback_type: FeedbackType::Question,
                question: "Proceed?".to_string(),
                options: None,
                attachments: None,
                context: None,
                session_id: Some(session_id.clone()),
                content_dir: None,
                timeout: None,
                expires_at: None,
                origin: None,
            })
            .await
            .expect("create pending feedback");
        let before = session_store
            .get_session_events(&session_id)
            .await
            .expect("read history before response");

        let uncertain = deliver_feedback_response(
            session_store.clone(),
            Some(Arc::new(AmbiguousPromptController)),
            FeedbackResponseRequest {
                session_id: &session_id,
                liveness_status: SessionStatus::Running,
                message: "yes",
                response_event: SessionEvent::log(
                    SessionLogLevel::Info,
                    "feedback_responded ambiguous".to_string(),
                    None,
                    100,
                ),
                feedback_id: feedback.id.0,
                response_json: r#"{"text":"yes"}"#.to_string(),
                response_comment: None,
                responder_user_id: None,
                deliverer: SessionDeliverer::Human,
            },
        )
        .await;
        let operation_id = stable_session_delivery_operation_id(
            tenant.org_id().as_str(),
            &session_id,
            "feedback",
            &feedback.id.0.to_string(),
        );
        let operation = SessionDeliveryStore::new(&pool)
            .get(&operation_id)
            .await
            .expect("read quarantined operation")
            .expect("operation exists");
        let stored = FeedbackRequestStore::new(&pool, &tenant)
            .get(FeedbackRequestId(feedback.id.0))
            .await
            .expect("read feedback after ambiguity")
            .expect("feedback remains present");
        let after = session_store
            .get_session_events(&session_id)
            .await
            .expect("read history after ambiguity");
        log.record(format!(
            "uncertain={uncertain:?} operation={operation:?} stored={stored:?} \
             before={before:?} after={after:?}"
        ));

        assert!(uncertain.is_err(), "an ambiguous send is not a success");
        assert_eq!(operation.state, SessionDeliveryState::Uncertain);
        assert_eq!(stored.status, FeedbackStatus::Pending);
        assert_eq!(
            after, before,
            "an ambiguous outcome must not publish history"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn concurrent_exact_retry_adopts_the_winning_generated_history() {
        let log = FailureLog::new("concurrent-exact-retry-generated-history");
        let (session_store, session_id) = delivery_test_session(SessionStatus::Running).await;
        let pool = session_store.session_delivery_pool().expect("durable test pool");
        let store = SessionDeliveryStore::new(&pool);
        let operation_id = format!("concurrent-retry-{}", uuid::Uuid::new_v4());
        let org_id = TenantContext::default().org_id().as_str().to_string();
        let winning_event = DurableDeliveryEvent {
            kind: "log".to_string(),
            payload: "winning generated timestamp".to_string(),
        };
        let stale_event = DurableDeliveryEvent {
            kind: "log".to_string(),
            payload: "concurrent generated timestamp".to_string(),
        };
        store
            .enqueue(&NewSessionDelivery {
                operation_id: operation_id.clone(),
                session_id: session_id.clone(),
                org_id: org_id.clone(),
                message: "same caller payload".to_string(),
                idempotency_key: "canonical caller payload".to_string(),
                events: vec![winning_event.clone()],
                completion: SessionDeliveryCompletion::Direct,
            })
            .await
            .expect("commit the winning concurrent reservation");

        let exact = enqueue_claimed_stable_retry(
            &store,
            NewSessionDelivery {
                operation_id: operation_id.clone(),
                session_id: session_id.clone(),
                org_id: org_id.clone(),
                message: "same caller payload".to_string(),
                idempotency_key: "canonical caller payload".to_string(),
                events: vec![stale_event],
                completion: SessionDeliveryCompletion::Direct,
            },
            "rest-delivery-concurrent-retry",
        )
        .await;
        let conflict = enqueue_claimed_stable_retry(
            &store,
            NewSessionDelivery {
                operation_id,
                session_id,
                org_id,
                message: "same caller payload".to_string(),
                idempotency_key: "changed caller payload".to_string(),
                events: vec![winning_event.clone()],
                completion: SessionDeliveryCompletion::Direct,
            },
            "rest-delivery-conflicting-retry",
        )
        .await;
        log.record(format!("exact={exact:?}\nconflict={conflict:?}"));

        let exact = exact.expect("exact retry must adopt the durable generated history");
        assert_eq!(exact.state, SessionDeliveryState::Claimed);
        assert_eq!(exact.events, vec![winning_event]);
        assert!(
            matches!(conflict, Err(SessionDeliveryStoreError::Invalid(_))),
            "changed caller identity must remain a conflict: {conflict:?}"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn running_enqueue_claim_cannot_be_stolen_by_registration_watermark_drain() {
        let log = FailureLog::new("running-enqueue-registration-claim-fence");
        let (session_store, session_id) = delivery_test_session(SessionStatus::Running).await;
        let pool = session_store.session_delivery_pool().expect("durable test pool");
        let controller = Arc::new(DeliveryRecordingController::default());
        let inbox = RestSessionInbox::new(RestSessionInboxConfig {
            session_store: session_store.clone(),
            operation_id: format!("registration-race-{}", uuid::Uuid::new_v4()),
            org_id: TenantContext::default().org_id().as_str().to_string(),
            recording: RecordingLifecycleSink::new(),
            context_events: Vec::new(),
            history_actor: "user",
            human_input: true,
            completion: SessionDeliveryCompletion::Direct,
            idempotency_key: "direct:owned live request".to_string(),
        });

        let liveness = inbox
            .enqueue(&session_id, "owned live request")
            .await
            .expect("durably enqueue live request");
        let enqueued = inbox.stored_operation().expect("read enqueued operation");
        let watermark = SessionDeliveryStore::new(&pool)
            .delivery_sequence_watermark(&session_id)
            .await
            .expect("capture registration watermark");
        let subscribers = ah_core::structured_prompt::PromptSubscriberRegistry::new();
        let (_subscriber_id, mut requests) = subscribers.register(session_id.clone()).await;
        let drain = drain_registered_session_inbox(
            session_store.clone(),
            subscribers,
            session_id.clone(),
            Some(watermark),
        )
        .await;
        let recovery_request = requests.try_recv();

        let send = inbox
            .send_via(
                controller.as_ref(),
                Some(&session_store),
                "owned live request",
            )
            .await;
        let finalized = inbox.finalize().await;
        let final_operation = SessionDeliveryStore::new(&pool)
            .get(&enqueued.operation_id)
            .await
            .expect("read final operation")
            .expect("final operation exists");
        let injected = controller.injected.lock().expect("injection records").clone();
        log.record(format!(
            "liveness={liveness:?}\nenqueued={enqueued:?}\nwatermark={watermark}\n\
             drain={drain:?}\nrecovery_request={recovery_request:?}\nsend={send:?}\n\
             finalized={finalized:?}\nfinal_operation={final_operation:?}\ninjected={injected:?}"
        ));

        assert_eq!(liveness, Some(SessionLiveness::Live));
        assert_eq!(enqueued.state, SessionDeliveryState::Claimed);
        assert_eq!(
            enqueued.claim_owner.as_deref(),
            Some(inbox.claim_owner.as_str())
        );
        drain.expect("registration drain must honor the live request's claim");
        assert!(matches!(
            recovery_request,
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
                | Err(tokio::sync::mpsc::error::TryRecvError::Disconnected)
        ));
        send.expect("the original live request must retain transport ownership");
        assert!(finalized.expect("finalize delivery"));
        assert_eq!(final_operation.state, SessionDeliveryState::Delivered);
        assert_eq!(
            injected,
            vec![(session_id, "owned live request".to_string())],
            "the original request must deliver exactly once"
        );
    }

    struct TransitionAfterReadStore {
        inner: Arc<dyn SessionStore>,
        transition_after_read: usize,
        transition_to: SessionStatus,
        reads: std::sync::atomic::AtomicUsize,
        projection_calls: std::sync::atomic::AtomicUsize,
    }

    impl TransitionAfterReadStore {
        fn new(
            inner: Arc<dyn SessionStore>,
            transition_after_read: usize,
            transition_to: SessionStatus,
        ) -> Self {
            Self {
                inner,
                transition_after_read,
                transition_to,
                reads: std::sync::atomic::AtomicUsize::new(0),
                projection_calls: std::sync::atomic::AtomicUsize::new(0),
            }
        }

        fn projection_calls(&self) -> usize {
            self.projection_calls.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    #[async_trait::async_trait]
    impl ah_local_db::session_git_state::Store for TransitionAfterReadStore {
        async fn inspection_load(&self, id: &str) -> anyhow::Result<Option<String>> {
            self.inner.inspection_load(id).await
        }
        async fn inspection_cas(
            &self,
            id: &str,
            expected: Option<&str>,
            value: &str,
        ) -> anyhow::Result<bool> {
            self.inner.inspection_cas(id, expected, value).await
        }
    }

    #[async_trait]
    impl SessionStore for TransitionAfterReadStore {
        async fn publish_recorder_terminal_status(
            &self,
            id: &str,
            status: ah_rest_api_contract::SessionStatus,
        ) -> anyhow::Result<()> {
            self.inner.publish_recorder_terminal_status(id, status).await
        }

        fn session_delivery_pool(&self) -> Option<sqlx::AnyPool> {
            self.inner.session_delivery_pool()
        }

        fn session_delivery_store(&self, org_id: &str) -> Option<SessionDeliveryStore<'_>> {
            self.inner.session_delivery_store(org_id)
        }

        fn session_delivery_worker_store(&self) -> Option<SessionDeliveryStore<'_>> {
            self.inner.session_delivery_worker_store()
        }

        async fn create_session(&self, request: &CreateTaskRequest) -> anyhow::Result<Vec<String>> {
            self.inner.create_session(request).await
        }

        async fn get_session(
            &self,
            session_id: &str,
        ) -> anyhow::Result<Option<crate::models::InternalSession>> {
            let observed = self.inner.get_session(session_id).await?;
            let read = self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            if read == self.transition_after_read {
                let mut transitioned = observed
                    .clone()
                    .ok_or_else(|| anyhow::anyhow!("transition target session disappeared"))?;
                transitioned.session.status = self.transition_to.clone();
                self.inner.update_session(session_id, &transitioned).await?;
            }
            Ok(observed)
        }

        async fn update_session(
            &self,
            session_id: &str,
            session: &crate::models::InternalSession,
        ) -> anyhow::Result<()> {
            self.inner.update_session(session_id, session).await
        }

        async fn delete_session(&self, session_id: &str) -> anyhow::Result<()> {
            self.inner.delete_session(session_id).await
        }

        async fn list_sessions(
            &self,
            filters: &ah_rest_api_contract::FilterQuery,
        ) -> anyhow::Result<Vec<ah_rest_api_contract::Session>> {
            self.inner.list_sessions(filters).await
        }

        async fn add_session_event(
            &self,
            session_id: &str,
            event: SessionEvent,
        ) -> anyhow::Result<()> {
            self.inner.add_session_event(session_id, event).await
        }

        async fn add_session_log(
            &self,
            session_id: &str,
            log: ah_rest_api_contract::LogEntry,
        ) -> anyhow::Result<()> {
            self.inner.add_session_log(session_id, log).await
        }

        async fn get_session_logs(
            &self,
            session_id: &str,
            query: &ah_rest_api_contract::LogQuery,
        ) -> anyhow::Result<Vec<ah_rest_api_contract::LogEntry>> {
            self.inner.get_session_logs(session_id, query).await
        }

        async fn get_session_events(&self, session_id: &str) -> anyhow::Result<Vec<SessionEvent>> {
            self.inner.get_session_events(session_id).await
        }

        async fn project_persisted_delivery_event(
            &self,
            session_id: &str,
            org_id: &str,
            sequence: i64,
            operation_id: &str,
            operation_event_index: usize,
            event: SessionEvent,
        ) -> anyhow::Result<()> {
            self.projection_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.inner
                .project_persisted_delivery_event(
                    session_id,
                    org_id,
                    sequence,
                    operation_id,
                    operation_event_index,
                    event,
                )
                .await
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn delivery_reroutes_dormant_to_live_after_boundary_refresh() {
        let log = FailureLog::new("post-refresh-dormant-to-live");
        let (inner, session_id) = delivery_test_session(SessionStatus::Stopped).await;
        let store: Arc<dyn SessionStore> = Arc::new(TransitionAfterReadStore::new(
            inner,
            1,
            SessionStatus::Running,
        ));
        let controller = Arc::new(DeliveryRecordingController::default());

        let result = deliver_to_session_as(
            store,
            Some(controller.clone()),
            None,
            &session_id,
            SessionStatus::Stopped,
            "startup won after refresh",
            SessionDeliverer::Human,
            None,
        )
        .await;
        let injected = controller.injected.lock().expect("injection records").clone();
        let resumed = controller.resumed.lock().expect("resume records").clone();
        log.record(format!(
            "session={session_id}\nresult={result:?}\ninjected={injected:?}\nresumed={resumed:?}"
        ));

        assert_eq!(
            result.expect("late live transition must use live transport"),
            SessionDeliveryOutcome::PushedToLive
        );
        assert_eq!(injected.len(), 1);
        assert!(
            resumed.is_empty(),
            "delivery must use exactly one transport"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn delivery_reroutes_live_to_dormant_after_boundary_refresh() {
        let log = FailureLog::new("post-refresh-live-to-dormant");
        let (inner, session_id) = delivery_test_session(SessionStatus::Running).await;
        let store: Arc<dyn SessionStore> = Arc::new(TransitionAfterReadStore::new(
            inner,
            1,
            SessionStatus::Stopped,
        ));
        let controller = Arc::new(DeliveryRecordingController::default());

        let result = deliver_to_session_as(
            store,
            Some(controller.clone()),
            None,
            &session_id,
            SessionStatus::Running,
            "runtime stopped after refresh",
            SessionDeliverer::Human,
            None,
        )
        .await;
        let injected = controller.injected.lock().expect("injection records").clone();
        let resumed = controller.resumed.lock().expect("resume records").clone();
        log.record(format!(
            "session={session_id}\nresult={result:?}\ninjected={injected:?}\nresumed={resumed:?}"
        ));

        assert_eq!(
            result.expect("late dormant transition must use resume transport"),
            SessionDeliveryOutcome::ResumedAndConsumed
        );
        assert_eq!(
            injected,
            vec![(
                session_id.clone(),
                "runtime stopped after refresh".to_string()
            )],
            "controller-owned resume must deliver the captured continuation after materialization"
        );
        assert_eq!(resumed, vec![session_id]);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn dormant_resume_waits_for_delayed_structured_prompt_registration() {
        let log = FailureLog::new("dormant-resume-delayed-prompt-registration");
        let (store, session_id) = delivery_test_session(SessionStatus::Stopped).await;
        let controller = Arc::new(DeliveryRecordingController::delayed_prompt_registration(3));

        let result = deliver_to_session_as(
            store.clone(),
            Some(controller.clone()),
            None,
            &session_id,
            SessionStatus::Stopped,
            "deliver after subscriber registration",
            SessionDeliverer::Human,
            None,
        )
        .await;
        let status = store
            .get_session(&session_id)
            .await
            .expect("read resumed session")
            .expect("resumed session exists")
            .session
            .status;
        let injected = controller.injected.lock().expect("injection records").clone();
        let remaining =
            controller.readiness_checks_remaining.load(std::sync::atomic::Ordering::SeqCst);
        log.record(format!(
            "result={result:?}\nstatus={status}\nremaining_checks={remaining}\ninjected={injected:?}"
        ));

        assert_eq!(
            result.expect("resume must wait for the new structured consumer"),
            SessionDeliveryOutcome::ResumedAndConsumed
        );
        assert_eq!(status, SessionStatus::Running);
        assert_eq!(remaining, 0);
        assert_eq!(
            injected,
            vec![(
                session_id,
                "deliver after subscriber registration".to_string()
            )]
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn delivery_keeps_single_acked_live_route_when_status_changes_at_transport_boundary() {
        let log = FailureLog::new("transport-boundary-live-to-dormant");
        let (inner, session_id) = delivery_test_session(SessionStatus::Running).await;
        let store: Arc<dyn SessionStore> = Arc::new(TransitionAfterReadStore::new(
            inner,
            2,
            SessionStatus::Stopped,
        ));
        let controller = Arc::new(DeliveryRecordingController::default());

        let result = deliver_to_session_as(
            store,
            Some(controller.clone()),
            None,
            &session_id,
            SessionStatus::Running,
            "never attempt both transports",
            SessionDeliverer::Human,
            None,
        )
        .await;
        log.record(format!("session={session_id}\nresult={result:?}"));

        assert_eq!(
            result.expect("an acknowledged live transport remains authoritative"),
            SessionDeliveryOutcome::PushedToLive
        );
        assert_eq!(
            controller.injected.lock().expect("injection records").len(),
            1
        );
        assert!(controller.resumed.lock().expect("resume records").is_empty());
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn late_live_status_rejection_closes_pretransport_claim_immediately() {
        let log = FailureLog::new("late-live-status-closes-claim");
        let (store, session_id) = delivery_test_session(SessionStatus::Running).await;
        let current = store
            .get_session(&session_id)
            .await
            .expect("read live session")
            .expect("live session exists");
        let org_id = current
            .session
            .org_id
            .clone()
            .unwrap_or_else(|| TenantContext::default().org_id().as_str().to_string());
        let inbox = RestSessionInbox::new(RestSessionInboxConfig {
            session_store: store.clone(),
            operation_id: format!("late-live-status-{}", uuid::Uuid::new_v4()),
            org_id: org_id.clone(),
            recording: RecordingLifecycleSink::new(),
            context_events: Vec::new(),
            history_actor: "user",
            human_input: true,
            completion: SessionDeliveryCompletion::Direct,
            idempotency_key: "late live status exact payload".to_string(),
        });
        inbox
            .enqueue(&session_id, "runtime stopped before transport")
            .await
            .expect("durably enqueue and claim live delivery");
        let mut stopped = current;
        stopped.session.status = SessionStatus::Stopped;
        store
            .update_session(&session_id, &stopped)
            .await
            .expect("stop session before transport check");
        let history_before = store
            .get_session_events(&session_id)
            .await
            .expect("read history before rejected transport");
        let controller = Arc::new(DeliveryRecordingController::default());
        let bridge = LiveAgentBridge::new(&session_id, controller.clone(), true, true)
            .with_session_store(store.clone())
            .with_durable_inbox(inbox.clone());
        let result = bridge
            .send_input(AgentInput::Prompt(
                "runtime stopped before transport".to_string(),
            ))
            .await;
        let operation = store
            .session_delivery_store(&org_id)
            .expect("durable delivery store")
            .get(&inbox.operation_id)
            .await
            .expect("read rejected operation")
            .expect("rejected operation exists");
        let history = store.get_session_events(&session_id).await.expect("read session history");
        log.record(format!(
            "result={result:?}\noperation={operation:?}\nhistory={history:?}"
        ));

        assert!(matches!(result, Err(RunningAgentError::NotRunning(_))));
        assert_eq!(operation.state, SessionDeliveryState::Rejected);
        assert!(operation.claim_owner.is_none());
        assert!(operation.claim_deadline.is_none());
        assert!(controller.injected.lock().expect("injection records").is_empty());
        assert_eq!(
            history, history_before,
            "pre-transport rejection must not publish history"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn delivery_finishes_reserved_resume_when_running_is_published_at_activation_boundary() {
        let log = FailureLog::new("transport-boundary-dormant-to-live");
        let (inner, session_id) = delivery_test_session(SessionStatus::Stopped).await;
        let store: Arc<dyn SessionStore> = Arc::new(TransitionAfterReadStore::new(
            inner,
            2,
            SessionStatus::Running,
        ));
        let controller = Arc::new(DeliveryRecordingController::default());

        let result = deliver_to_session_as(
            store,
            Some(controller.clone()),
            None,
            &session_id,
            SessionStatus::Stopped,
            "never attempt both transports",
            SessionDeliverer::Human,
            None,
        )
        .await;
        log.record(format!("session={session_id}\nresult={result:?}"));

        assert_eq!(
            result.expect("the reserved materializer must finish instead of spinning"),
            SessionDeliveryOutcome::ResumedAndConsumed
        );
        assert_eq!(
            controller.injected.lock().expect("injection records").len(),
            1
        );
        assert_eq!(controller.resumed.lock().expect("resume records").len(), 1);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn manager_delivery_preserves_typed_pre_transport_conflict() {
        let log = FailureLog::new("manager-typed-routing-conflict");
        let mapped = map_delivery_error(DeliveryError::Delivery(RunningAgentError::not_running(
            "session changed to running",
        )));
        log.record(format!("mapped={mapped:?}"));

        match mapped {
            ServerError::Conflict(message) => {
                assert!(message.contains("session changed to running"), "{message}");
            }
            other => panic!("typed pre-transport conflict was flattened: {other:?}"),
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn delivery_refreshes_stale_dormant_observation_to_live_transport() {
        let log = FailureLog::new("stale-dormant-to-live");
        let (store, session_id) = delivery_test_session(SessionStatus::Running).await;
        let controller = Arc::new(DeliveryRecordingController::default());

        let result = deliver_to_session_as(
            store,
            Some(controller.clone()),
            None,
            &session_id,
            SessionStatus::Stopped,
            "approved while startup completed",
            SessionDeliverer::Human,
            None,
        )
        .await;

        let injected = controller.injected.lock().expect("injection records").clone();
        let resumed = controller.resumed.lock().expect("resume records").clone();
        log.record(format!(
            "session={session_id}\nobserved=stopped\ncurrent=running\nresult={result:?}\ninjected={injected:?}\nresumed={resumed:?}"
        ));

        let outcome = result.expect("current live state must select live transport");
        assert_eq!(outcome, SessionDeliveryOutcome::PushedToLive);
        assert_eq!(
            injected,
            vec![(session_id, "approved while startup completed".to_string())]
        );
        assert!(
            resumed.is_empty(),
            "a live runtime must not enter the resume recipe"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn delivery_refreshes_stale_live_observation_to_stopped_resume() {
        let log = FailureLog::new("stale-live-to-stopped");
        let (store, session_id) = delivery_test_session(SessionStatus::Stopped).await;
        let controller = Arc::new(DeliveryRecordingController::default());

        let result = deliver_to_session_as(
            store.clone(),
            Some(controller.clone()),
            None,
            &session_id,
            SessionStatus::Running,
            "continue from stopped state",
            SessionDeliverer::Human,
            None,
        )
        .await;

        let injected = controller.injected.lock().expect("injection records").clone();
        let resumed = controller.resumed.lock().expect("resume records").clone();
        let current = store
            .get_session(&session_id)
            .await
            .expect("read resumed session")
            .expect("resumed session exists")
            .session
            .status;
        log.record(format!(
            "session={session_id}\nobserved=running\ncurrent_before=stopped\nresult={result:?}\ninjected={injected:?}\nresumed={resumed:?}\ncurrent_after={current}"
        ));

        let outcome = result.expect("current stopped state must select resume transport");
        assert_eq!(outcome, SessionDeliveryOutcome::ResumedAndConsumed);
        assert_eq!(
            injected,
            vec![(
                session_id.clone(),
                "continue from stopped state".to_string()
            )],
            "controller-owned resume must receive the captured continuation"
        );
        assert_eq!(resumed, vec![session_id]);
        assert_eq!(current, SessionStatus::Running);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn delivery_routes_stable_persisted_statuses_once_for_controller_owned_runtimes() {
        use SessionDeliveryOutcome::{PushedToLive, ResumedAndConsumed};
        use SessionStatus::{
            Cancelled, Completed, Failed, Paused, Pausing, Queued, Running, Stopped, Stopping,
        };

        let log = FailureLog::new("persisted-status-routing");
        let cases = [
            (Queued, ResumedAndConsumed, 1, 1),
            (Running, PushedToLive, 1, 0),
            (Pausing, ResumedAndConsumed, 1, 1),
            (Paused, ResumedAndConsumed, 1, 1),
            (Stopping, ResumedAndConsumed, 1, 1),
            (Stopped, ResumedAndConsumed, 1, 1),
            (Completed, ResumedAndConsumed, 1, 1),
            (Failed, ResumedAndConsumed, 1, 1),
            (Cancelled, ResumedAndConsumed, 1, 1),
        ];

        for (status, expected, expected_injections, expected_resumes) in cases {
            let (store, session_id) = delivery_test_session(status.clone()).await;
            // The default materialization mode models a remote/synthetic
            // controller that owns its own resume operation.
            let controller = Arc::new(DeliveryRecordingController::default());
            let result = deliver_to_session_as(
                store,
                Some(controller.clone()),
                None,
                &session_id,
                status.clone(),
                "status routing probe",
                SessionDeliverer::System,
                None,
            )
            .await;
            log.record(format!("status={status} result={result:?}"));

            assert_eq!(
                result.expect("status route must succeed"),
                expected,
                "status={status}"
            );
            assert_eq!(
                controller.injected.lock().expect("injection records").len(),
                expected_injections,
                "status={status}"
            );
            assert_eq!(
                controller.resumed.lock().expect("resume records").len(),
                expected_resumes,
                "status={status}"
            );
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn inflight_materialization_queues_durably_without_false_history() {
        let log = FailureLog::new("inflight-materialization-durable-queue");

        for status in [SessionStatus::Provisioning, SessionStatus::Resuming] {
            let (store, session_id) = delivery_test_session(status.clone()).await;
            let controller = Arc::new(DeliveryRecordingController::default());
            let result = deliver_to_session_as(
                store.clone(),
                Some(controller.clone()),
                None,
                &session_id,
                status.clone(),
                "must not disappear during materialization",
                SessionDeliverer::Human,
                None,
            )
            .await;
            let events = store.get_session_events(&session_id).await.expect("read events");
            let pool = store.session_delivery_pool().expect("durable test pool");
            let operations = SessionDeliveryStore::new(&pool)
                .list_for_session(&session_id)
                .await
                .expect("read durable inbox");
            log.record(format!(
                "status={status} result={result:?} operations={operations:?} events={events:?}"
            ));

            assert_eq!(
                result.expect("in-flight materialization must durably accept input"),
                SessionDeliveryOutcome::Queued,
                "status={status}"
            );
            assert!(controller.injected.lock().expect("injection records").is_empty());
            assert!(controller.resumed.lock().expect("resume records").is_empty());
            assert_eq!(operations.len(), 1, "status={status}");
            assert_eq!(operations[0].state, SessionDeliveryState::Pending);
            assert_eq!(
                operations[0].message,
                "must not disappear during materialization"
            );
            assert!(events.iter().all(|event| !matches!(
                event,
                SessionEvent::Log(entry)
                    if String::from_utf8_lossy(&entry.message)
                        .contains("must not disappear during materialization")
            )));
            assert!(
                events.iter().all(|event| !matches!(event, SessionEvent::UserInput(input)
                if input.content == b"must not disappear during materialization"))
            );
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn controller_owned_resume_cleans_up_when_continuation_is_undeliverable() {
        let log = FailureLog::new("controller-owned-resume-undeliverable-cleanup");
        let (store, session_id) = delivery_test_session(SessionStatus::Stopped).await;
        let controller = Arc::new(DeliveryRecordingController::refusing_injection());

        let result = deliver_to_session_as(
            store.clone(),
            Some(controller.clone()),
            None,
            &session_id,
            SessionStatus::Stopped,
            "must not be lost after resume",
            SessionDeliverer::Human,
            None,
        )
        .await;
        let events = store.get_session_events(&session_id).await.expect("read events");
        let status = store
            .get_session(&session_id)
            .await
            .expect("read restored session")
            .expect("restored session exists")
            .session
            .status;
        let resumed = controller.resumed.lock().expect("resume records").clone();
        let stopped = controller.stopped.lock().expect("stop records").clone();
        log.record(format!(
            "session={session_id} result={result:?} status={status} resumed={resumed:?} stopped={stopped:?} events={events:?}"
        ));

        assert!(
            matches!(result, Err(ServerError::Internal(ref detail)) if detail.contains("controller refused injection")),
            "post-resume delivery failure must remain visible: {result:?}"
        );
        assert_eq!(resumed, vec![session_id.clone()]);
        assert_eq!(stopped, vec![session_id]);
        assert_eq!(status, SessionStatus::Stopped);
        assert!(events.iter().all(|event| !matches!(
            event,
            SessionEvent::Log(entry)
                if String::from_utf8_lossy(&entry.message)
                    .contains("must not be lost after resume")
        )));
        assert!(
            events.iter().all(|event| !matches!(event, SessionEvent::UserInput(input)
            if input.content == b"must not be lost after resume"))
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn delivery_does_not_fall_back_to_resume_after_live_injection_refusal() {
        let log = FailureLog::new("live-refusal-no-resume-fallback");
        let (store, session_id) = delivery_test_session(SessionStatus::Running).await;
        let controller = Arc::new(DeliveryRecordingController::refusing_injection());

        let result = deliver_to_session_as(
            store,
            Some(controller.clone()),
            None,
            &session_id,
            SessionStatus::Running,
            "do not duplicate me",
            SessionDeliverer::Human,
            None,
        )
        .await;
        log.record(format!("session={session_id} result={result:?}"));

        match result {
            Err(ServerError::Internal(message)) => {
                assert!(
                    message.contains("controller refused injection"),
                    "{message}"
                );
            }
            other => panic!("live refusal must remain visible, got {other:?}"),
        }
        assert_eq!(
            controller.injected.lock().expect("injection records").len(),
            1
        );
        assert!(
            controller.resumed.lock().expect("resume records").is_empty(),
            "an ambiguous live-send failure must not retry through resume"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn delivery_does_not_fall_back_to_live_injection_after_resume_refusal() {
        let log = FailureLog::new("resume-refusal-no-live-fallback");
        let (store, session_id) = delivery_test_session(SessionStatus::Stopped).await;
        let controller = Arc::new(DeliveryRecordingController::refusing_resume());

        let result = deliver_to_session_as(
            store,
            Some(controller.clone()),
            None,
            &session_id,
            SessionStatus::Stopped,
            "do not duplicate me",
            SessionDeliverer::Human,
            None,
        )
        .await;
        log.record(format!("session={session_id} result={result:?}"));

        match result {
            Err(ServerError::Internal(message)) => {
                assert!(message.contains("controller refused resume"), "{message}");
            }
            other => panic!("resume refusal must remain visible, got {other:?}"),
        }
        assert_eq!(controller.resumed.lock().expect("resume records").len(), 1);
        assert!(
            controller.injected.lock().expect("injection records").is_empty(),
            "an ambiguous resume failure must not retry through live injection"
        );
    }

    fn resume_test_request() -> CreateTaskRequest {
        CreateTaskRequest {
            execution_profile: None,
            budget: None,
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
                tier: None,
            }],
            llm_provider: None,
            statistics: None,
            delivery: None,
            output: OutputConfig::default(),
            task_executor: None,
            extensions: None,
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
            requires: Vec::new(),
            origin: None,
            sub_session_launch: None,
            priority: None,
            origin_front_end: None,
            allowed_tools: None,
            completion_criteria: None,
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

    /// A controller that lets no session run again.
    struct RefusingController;

    #[async_trait]
    impl TaskController for RefusingController {
        fn resume_materialization(&self) -> ResumeMaterialization {
            ResumeMaterialization::LocalFilesystemFork
        }

        async fn stop_task(&self, _session_id: &str) -> anyhow::Result<()> {
            Ok(())
        }

        async fn reserve_resumed_task(
            &self,
            session_id: &str,
        ) -> anyhow::Result<crate::dependencies::ResumeTaskReservation> {
            Err(crate::executor::SessionControlRefused {
                session_id: session_id.to_string(),
                verb: "resumed",
                reason: "it would leave out gamma".to_string(),
            }
            .into())
        }
    }

    /// A relaunch the controller refuses for the session itself is
    /// `NotSupported`, so its messages are rejected, not uncertain.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_refused_relaunch_is_not_a_transport_failure() {
        match BridgeLauncher::new(Arc::new(RefusingController)).reserve("s-refused").await {
            Ok(_) => panic!("the refused relaunch was reserved"),
            Err(RunningAgentError::NotSupported(reason)) => {
                assert!(reason.contains("it would leave out gamma"), "{reason}");
            }
            Err(other) => panic!("not the refusal: {other:?}"),
        }
    }

    /// The status of a session whose relaunch is refused goes back to what it
    /// was, and no resume of it is recorded.
    ///
    /// Falsifying mutation: returning the refusal without writing the status
    /// back.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_refused_relaunch_leaves_the_status_as_it_was() {
        let db = Arc::new(Database::open_in_memory().await.expect("a database"));
        let store = Arc::new(DatabaseSessionStore::new(db));
        let session_id = store
            .create_session(&resume_test_request())
            .await
            .expect("create a session")
            .pop()
            .expect("its id");
        let mut session =
            store.get_session(&session_id).await.expect("read it").expect("the session");
        session.session.status = SessionStatus::Stopped;
        store.update_session(&session_id, &session).await.expect("stop it");

        let resumed = resume_session_continuation(
            store.clone(),
            Some(Arc::new(RefusingController)),
            &session_id,
            SessionStatus::Stopped,
        )
        .await;
        match resumed {
            Ok(_) => panic!("the refused relaunch went ahead"),
            Err(ServerError::Conflict(reason)) => {
                assert!(reason.contains("it would leave out gamma"), "{reason}");
            }
            Err(other) => panic!("not the refusal: {other:?}"),
        }
        let status = store
            .get_session(&session_id)
            .await
            .expect("read it")
            .expect("the session")
            .session
            .status;
        assert_eq!(
            status,
            SessionStatus::Stopped,
            "the refused relaunch moved the session"
        );
        let events = store.get_session_events(&session_id).await.expect("its events");
        assert_eq!(
            open_resume_generation(&events).expect("its attempts"),
            None,
            "the refused relaunch was recorded as begun"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn startup_replays_sql_finalization_to_ahr_and_cache_exactly_once() {
        let log = FailureLog::new("delivery-projection-restart-replay");
        let temp = tempfile::tempdir().expect("create projection replay tempdir");
        let db_path = temp.path().join("projection.sqlite");
        let database_url = format!("sqlite:{}", db_path.display());
        let recordings_dir = temp.path().join("recordings");
        let operation_id = format!("projection-replay-{}", uuid::Uuid::new_v4());
        let delivered_event = SessionEvent::log(
            SessionLogLevel::Info,
            "user: crash-safe continuation".to_string(),
            None,
            42,
        );
        let delivered_payload =
            serde_json::to_string(&delivered_event).expect("serialize projection event");
        let delivered_kind = serde_json::from_str::<serde_json::Value>(&delivered_payload)
            .expect("decode serialized projection event")
            .get("type")
            .and_then(serde_json::Value::as_str)
            .expect("projection event type")
            .to_string();
        let session_id;

        {
            let db = Arc::new(
                Database::open(&database_url, &PoolConfig::default())
                    .await
                    .expect("open first projection database"),
            );
            let writers = Arc::new(crate::ahr_events::AhrEventWriterRegistry::new(
                recordings_dir.clone(),
                ah_core::EventStoragePolicy::SqliteIndexed,
            ));
            let concrete = DatabaseSessionStore::with_ahr_writers(db.clone(), writers);
            let session_store: Arc<dyn SessionStore> = Arc::new(concrete);
            session_id = session_store
                .create_session(&resume_test_request())
                .await
                .expect("create projection session")
                .pop()
                .expect("created projection session id");
            let delivery_store = SessionDeliveryStore::new(db.pool());
            delivery_store
                .enqueue(&NewSessionDelivery {
                    operation_id: operation_id.clone(),
                    session_id: session_id.clone(),
                    org_id: TenantContext::default().org_id().as_str().to_string(),
                    message: "crash-safe continuation".to_string(),
                    idempotency_key: "direct:crash-safe continuation".to_string(),
                    events: vec![DurableDeliveryEvent {
                        kind: delivered_kind.clone(),
                        payload: delivered_payload.clone(),
                    }],
                    completion: SessionDeliveryCompletion::Direct,
                })
                .await
                .expect("enqueue projection operation");
            let claim = delivery_store
                .claim(&operation_id, "projection-worker", 30)
                .await
                .expect("claim projection operation");
            delivery_store
                .mark_in_flight(&operation_id, "projection-worker")
                .await
                .expect("mark projection operation in flight");
            delivery_store
                .mark_acknowledged(&operation_id, "projection-worker")
                .await
                .expect("acknowledge projection operation");
            delivery_store
                .finalize(&operation_id)
                .await
                .expect("commit SQL-only finalization");
            let committed = delivery_store
                .get(&operation_id)
                .await
                .expect("read SQL-only finalization")
                .expect("SQL-only operation exists");
            log.record(format!(
                "before_restart claim={claim:?} state={} projection={:?}",
                committed.state.as_str(),
                committed.projection_completed_at
            ));
            assert!(matches!(claim, SessionDeliveryClaim::Send(_)));
            assert_eq!(committed.state, SessionDeliveryState::Delivered);
            assert_eq!(committed.projection_completed_at, None);
            db.pool().close().await;
        }

        let db = Arc::new(
            Database::open(&database_url, &PoolConfig::default())
                .await
                .expect("reopen projection database"),
        );
        let writers = Arc::new(crate::ahr_events::AhrEventWriterRegistry::new(
            recordings_dir.clone(),
            ah_core::EventStoragePolicy::SqliteIndexed,
        ));
        let session_store: Arc<dyn SessionStore> = Arc::new(
            DatabaseSessionStore::with_ahr_writers(db.clone(), writers.clone()),
        );
        let recovered = recover_unprojected_delivery_history(&session_store).await;
        let replayed = recover_unprojected_delivery_history(&session_store).await;
        writers.flush_session(&session_id);
        let history = session_store
            .get_session_events(&session_id)
            .await
            .expect("load recovered SQL history");
        let ahr_path = crate::ahr_events::events_ahr_path(&recordings_dir, &session_id);
        let ahr_history = crate::ahr_events::reconstruct_session_events(&ahr_path);
        let checkpoint = SessionDeliveryStore::new(db.pool())
            .get(&operation_id)
            .await
            .expect("read recovered operation")
            .expect("recovered operation exists")
            .projection_completed_at;
        let sql_matches = history.iter().filter(|event| *event == &delivered_event).count();
        let ahr_matches = ahr_history
            .as_ref()
            .map(|events| events.iter().filter(|event| *event == &delivered_event).count());
        log.record(format!(
            "after_restart recovered={recovered:?} replayed={replayed:?} checkpoint={checkpoint:?} sql_matches={sql_matches} ahr_matches={ahr_matches:?} ahr_path={}",
            ahr_path.display()
        ));

        assert_eq!(recovered.expect("recover unprojected delivery"), 1);
        assert_eq!(replayed.expect("idempotent projection replay"), 0);
        assert!(checkpoint.is_some(), "recovery must persist its checkpoint");
        assert_eq!(
            sql_matches, 1,
            "SQL/cache history must contain one delivery"
        );
        assert_eq!(
            ahr_matches.expect("decode recovered AHR history"),
            1,
            "AHR recovery replay must not duplicate delivery history"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn startup_periodic_recovery_quarantines_expired_in_flight_claims() {
        let log = FailureLog::new("delivery-startup-periodic-lease-recovery");
        let (session_store, session_id) = delivery_test_session(SessionStatus::Running).await;
        let pool = session_store.session_delivery_pool().expect("durable test pool");
        let operation_id = format!("periodic-recovery-{}", uuid::Uuid::new_v4());
        let delivery_store = SessionDeliveryStore::new(&pool);
        delivery_store
            .enqueue(&NewSessionDelivery {
                operation_id: operation_id.clone(),
                session_id,
                org_id: TenantContext::default().org_id().as_str().to_string(),
                message: "ambiguous transport".to_string(),
                idempotency_key: "direct:ambiguous transport".to_string(),
                events: Vec::new(),
                completion: SessionDeliveryCompletion::Direct,
            })
            .await
            .expect("enqueue recovery fixture");
        assert!(matches!(
            delivery_store.claim(&operation_id, "crashed-periodic-worker", 30).await,
            Ok(SessionDeliveryClaim::Send(_))
        ));
        delivery_store
            .mark_in_flight(&operation_id, "crashed-periodic-worker")
            .await
            .expect("enter ambiguous transport state");
        sqlx::query(
            "UPDATE session_delivery_operations SET claim_deadline = '1970-01-01 00:00:00' \
             WHERE operation_id = ?",
        )
        .bind(&operation_id)
        .execute(&pool)
        .await
        .expect("expire in-flight recovery fixture");

        let acknowledged_session_id = session_store
            .create_session(&resume_test_request())
            .await
            .expect("create acknowledged recovery session")
            .pop()
            .expect("acknowledged recovery session id");
        let acknowledged_operation_id = format!("acknowledged-recovery-{}", uuid::Uuid::new_v4());
        delivery_store
            .enqueue(&NewSessionDelivery {
                operation_id: acknowledged_operation_id.clone(),
                session_id: acknowledged_session_id,
                org_id: TenantContext::default().org_id().as_str().to_string(),
                message: "already accepted transport".to_string(),
                idempotency_key: "direct:already accepted transport".to_string(),
                events: Vec::new(),
                completion: SessionDeliveryCompletion::Direct,
            })
            .await
            .expect("enqueue acknowledged recovery fixture");
        assert!(matches!(
            delivery_store
                .claim(&acknowledged_operation_id, "acknowledged-worker", 30)
                .await,
            Ok(SessionDeliveryClaim::Send(_))
        ));
        delivery_store
            .mark_in_flight(&acknowledged_operation_id, "acknowledged-worker")
            .await
            .expect("mark acknowledged fixture in flight");
        delivery_store
            .mark_acknowledged(&acknowledged_operation_id, "acknowledged-worker")
            .await
            .expect("acknowledge recovery fixture");

        let recovered = recover_unprojected_delivery_history(&session_store).await;
        let operation = delivery_store
            .get(&operation_id)
            .await
            .expect("read recovered fixture")
            .expect("recovered fixture exists");
        let acknowledged = delivery_store
            .get(&acknowledged_operation_id)
            .await
            .expect("read acknowledged recovery fixture")
            .expect("acknowledged recovery fixture exists");
        log.record(format!(
            "recovered={recovered:?} operation={operation:?} acknowledged={acknowledged:?}"
        ));

        assert_eq!(recovered.expect("run startup/periodic recovery"), 1);
        assert_eq!(operation.state, SessionDeliveryState::Uncertain);
        assert_eq!(operation.projection_completed_at, None);
        assert_eq!(acknowledged.state, SessionDeliveryState::Delivered);
        assert!(acknowledged.projection_completed_at.is_some());
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn multi_event_delivery_projection_publishes_each_event_once() {
        let log = FailureLog::new("delivery-projection-multi-event-publication");
        let (session_store, session_id) = delivery_test_session(SessionStatus::Running).await;
        let pool = session_store.session_delivery_pool().expect("durable test pool");
        let first = SessionEvent::log(
            SessionLogLevel::Info,
            "participant joined before delivery".to_string(),
            None,
            100,
        );
        let second = SessionEvent::log(
            SessionLogLevel::Info,
            "user: projected prompt".to_string(),
            None,
            101,
        );
        let operation_id = format!("multi-event-projection-{}", uuid::Uuid::new_v4());
        let durable_events = [&first, &second]
            .into_iter()
            .map(|event| {
                let payload = serde_json::to_string(event).expect("serialize projection fixture");
                let kind = serde_json::from_str::<serde_json::Value>(&payload)
                    .expect("decode projection fixture")
                    .get("type")
                    .and_then(serde_json::Value::as_str)
                    .expect("projection fixture type")
                    .to_string();
                DurableDeliveryEvent { kind, payload }
            })
            .collect();
        let delivery_store = SessionDeliveryStore::new(&pool);
        delivery_store
            .enqueue(&NewSessionDelivery {
                operation_id: operation_id.clone(),
                session_id: session_id.clone(),
                org_id: TenantContext::default().org_id().as_str().to_string(),
                message: "projected prompt".to_string(),
                idempotency_key: "direct:projected prompt".to_string(),
                events: durable_events,
                completion: SessionDeliveryCompletion::Direct,
            })
            .await
            .expect("enqueue multi-event projection");
        delivery_store
            .claim(&operation_id, "multi-event-worker", 30)
            .await
            .expect("claim multi-event projection");
        delivery_store
            .mark_in_flight(&operation_id, "multi-event-worker")
            .await
            .expect("mark multi-event projection in flight");
        delivery_store
            .mark_acknowledged(&operation_id, "multi-event-worker")
            .await
            .expect("acknowledge multi-event projection");
        let finalized = delivery_store
            .finalize(&operation_id)
            .await
            .expect("finalize multi-event projection");
        let mut subscriber = session_store
            .subscribe_session_events(&session_id)
            .await
            .expect("created session has an event broadcaster");

        let first_projection =
            project_finalized_operation(&delivery_store, &session_store, &finalized.operation)
                .await;
        let published_first = tokio::time::timeout(Duration::from_secs(1), subscriber.recv()).await;
        let published_second =
            tokio::time::timeout(Duration::from_secs(1), subscriber.recv()).await;
        let replay_projection =
            project_finalized_operation(&delivery_store, &session_store, &finalized.operation)
                .await;
        let replay_publication =
            tokio::time::timeout(Duration::from_millis(100), subscriber.recv()).await;
        let checkpointed = delivery_store
            .get(&operation_id)
            .await
            .expect("reload checkpointed projection")
            .expect("checkpointed operation exists");
        let fresh_process_probe = Arc::new(TransitionAfterReadStore::new(
            session_store.clone(),
            usize::MAX,
            SessionStatus::Running,
        ));
        let fresh_process_store: Arc<dyn SessionStore> = fresh_process_probe.clone();
        let checkpoint_replay =
            project_finalized_operation(&delivery_store, &fresh_process_store, &checkpointed).await;
        let history = session_store
            .get_session_events(&session_id)
            .await
            .expect("read multi-event projection history");
        log.record(format!(
            "first_projection={first_projection:?}\npublished_first={published_first:?}\n\
             published_second={published_second:?}\nreplay_projection={replay_projection:?}\n\
             replay_publication={replay_publication:?}\ncheckpoint_replay={checkpoint_replay:?}\n\
             fresh_process_projection_calls={}\nhistory={history:?}",
            fresh_process_probe.projection_calls()
        ));

        first_projection.expect("project both finalized events");
        assert_eq!(
            published_first.expect("first publication deadline").expect("first publication"),
            first
        );
        assert_eq!(
            published_second
                .expect("second publication deadline")
                .expect("second publication"),
            second
        );
        replay_projection.expect("idempotently replay projection");
        assert!(
            replay_publication.is_err(),
            "projection replay must not republish an event"
        );
        checkpoint_replay.expect("durably checkpointed projection is an idempotent success");
        assert_eq!(
            fresh_process_probe.projection_calls(),
            0,
            "a fresh process must honor the durable checkpoint before cache/AHR/broadcast projection"
        );
        assert_eq!(history.iter().filter(|event| **event == first).count(), 1);
        assert_eq!(history.iter().filter(|event| **event == second).count(), 1);
    }

    /// A dormant session whose stored sandbox hides or overlays a place its
    /// relaunch would not apply is not resumed: the refusal names the setting,
    /// and the session keeps its status. Control: without the list the same
    /// session is resumed.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_resume_whose_launch_would_not_apply_a_path_list_is_refused() {
        for key in ["blacklist-paths", "overlay-paths", ""] {
            let db = Arc::new(Database::open_in_memory().await.expect("open database"));
            let store: Arc<dyn SessionStore> = Arc::new(DatabaseSessionStore::new(db));
            let session_id = store
                .create_session(&resume_test_request())
                .await
                .expect("create session")
                .pop()
                .expect("session id");
            let mut sandbox = serde_json::json!({ "mode": "dynamic" });
            if !key.is_empty() {
                sandbox[key] = serde_json::json!(["/srv/place"]);
            }
            let mut session = store.get_session(&session_id).await.unwrap().unwrap();
            session.session.status = SessionStatus::Stopped;
            session.session.sandbox = Some(serde_json::from_value(sandbox).expect("a sandbox"));
            store.update_session(&session_id, &session).await.unwrap();

            let resumed = resume_session_continuation(
                store.clone(),
                Some(Arc::new(DeliveryRecordingController::default()) as Arc<dyn TaskController>),
                &session_id,
                SessionStatus::Stopped,
            )
            .await;
            if key.is_empty() {
                assert!(matches!(resumed, Ok(true)), "the control: {resumed:?}");
                continue;
            }
            assert!(
                matches!(&resumed, Err(ServerError::BadRequest(why))
                    if why.contains(&format!("sandbox.{key} names \"/srv/place\""))),
                "{key}: the resume was not refused: {resumed:?}"
            );
            let after = store.get_session(&session_id).await.unwrap().unwrap();
            assert_eq!(after.session.status, SessionStatus::Stopped, "{key}");
        }
    }

    /// A session stored with a sandbox profile the server does not support is
    /// not resumed: the refusal names the profile, and the session keeps its
    /// status. Control: under `local` the same session is resumed.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_resume_under_an_unsupported_sandbox_profile_is_refused() {
        for (name, supported) in [("default-tight", false), ("local", true)] {
            let db = Arc::new(Database::open_in_memory().await.expect("open database"));
            let store: Arc<dyn SessionStore> = Arc::new(DatabaseSessionStore::new(db));
            let session_id = store
                .create_session(&resume_test_request())
                .await
                .expect("create session")
                .pop()
                .expect("session id");
            let mut session = store.get_session(&session_id).await.unwrap().unwrap();
            session.session.status = SessionStatus::Stopped;
            session.session.sandbox = Some(
                serde_json::from_value(serde_json::json!({ "profile": name })).expect("a sandbox"),
            );
            store.update_session(&session_id, &session).await.unwrap();

            let resumed = resume_session_continuation(
                store.clone(),
                Some(Arc::new(DeliveryRecordingController::default()) as Arc<dyn TaskController>),
                &session_id,
                SessionStatus::Stopped,
            )
            .await;
            if supported {
                assert!(matches!(resumed, Ok(true)), "the control: {resumed:?}");
                continue;
            }
            assert!(
                matches!(&resumed, Err(ServerError::BadRequest(why))
                    if why.contains(&format!("sandbox.profile {name:?} is not supported"))),
                "the resume under the profile {name} was not refused: {resumed:?}"
            );
            let after = store.get_session(&session_id).await.unwrap().unwrap();
            assert_eq!(after.session.status, SessionStatus::Stopped);
        }
    }

    /// NI-OD5 review: a REST resume (`resume_session_continuation`) of a
    /// session its recorder stopped must not be settled back to that earlier
    /// execution's `stopped` by the next daemon's start-up reconciliation when
    /// the resumed recorder never connects. Activation already appends
    /// `running`; the reservation must leave a start in the log too
    /// (`resuming`), so a daemon stopping between activation's row write and
    /// its event cannot settle the row either. Covers a warm store and a store
    /// opened fresh after a restart (the cache-miss path, where
    /// `update_session` appends no status event). Real SQLite store, no mocks
    /// beyond the recording controller that stands in for a runtime.
    ///
    /// @tag session-lifecycle
    /// @spec specs/Session-Activity-States.md#a-stop-or-a-lost-execution-does-not-end-a-session
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_ni_od5_a_resume_reservation_is_a_start_in_the_log() {
        for cold_store in [false, true] {
            let log = FailureLog::new("resumed-session-not-settled-from-previous-execution");
            let db = Arc::new(Database::open_in_memory().await.expect("open database"));
            let store: Arc<dyn SessionStore> = Arc::new(DatabaseSessionStore::new(db.clone()));
            let session_id = store
                .create_session(&resume_test_request())
                .await
                .expect("create session")
                .pop()
                .expect("session id");
            let mut session = store.get_session(&session_id).await.unwrap().unwrap();
            session.session.status = SessionStatus::Running;
            store.update_session(&session_id, &session).await.unwrap();
            // The recorder's own `stopped`, then the row's.
            let stopped_at = chrono::Utc::now().timestamp_millis() as u64;
            store
                .add_session_event(
                    &session_id,
                    SessionEvent::status(SessionStatus::Stopped, stopped_at),
                )
                .await
                .unwrap();
            session.session.status = SessionStatus::Stopped;
            store.update_session(&session_id, &session).await.unwrap();

            let store: Arc<dyn SessionStore> = if cold_store {
                Arc::new(DatabaseSessionStore::new(db.clone()))
            } else {
                store
            };
            let controller = Arc::new(DeliveryRecordingController::default());
            let resumed = resume_session_continuation(
                store.clone(),
                Some(controller.clone() as Arc<dyn TaskController>),
                &session_id,
                SessionStatus::Stopped,
            )
            .await;
            let tenant = TenantContext::default();
            let rows = ah_local_db::SessionStore::new(db.pool(), &tenant);
            let after_resume = rows.get(&session_id).await.unwrap().unwrap();
            let history = store.get_session_events(&session_id).await.unwrap();
            // The resumed recorder never connects; the daemon restarts.
            let settled =
                crate::startup_reconciliation::settle_running_sessions_whose_events_ended(
                    db.pool(),
                    &tenant,
                )
                .await
                .unwrap();
            let after_restart = rows.get(&session_id).await.unwrap().unwrap();
            log.record(format!(
                "cold_store={cold_store}\nresumed={resumed:?}\nafter_resume={after_resume:?}\n\
                 history={history:?}\nsettled={settled}\nafter_restart={after_restart:?}"
            ));
            assert!(resumed.expect("resume succeeds"));
            assert_eq!(after_resume.status, "running");
            // The reservation itself is a start in the log, so a daemon that
            // stops before the resumed execution's `running` lands cannot
            // settle the row from the previous execution's `stopped`.
            let statuses: Vec<SessionStatus> = history
                .iter()
                .filter_map(|event| match event {
                    SessionEvent::Status(status) => Some(status.status.clone()),
                    _ => None,
                })
                .collect();
            let last_stop = statuses
                .iter()
                .rposition(|status| *status == SessionStatus::Stopped)
                .expect("the stop is in the log");
            assert!(
                statuses[last_stop..].contains(&SessionStatus::Resuming),
                "cold_store={cold_store}: the resume reservation must append `resuming` after the stop: {statuses:?}"
            );
            assert_eq!(
                (settled, after_restart.status.as_str()),
                (0, "running"),
                "cold_store={cold_store}: the previous execution's `stopped` must not settle the resumed row"
            );
        }
    }

    /// NI-OD5 (§ A question outlives its agent): an open question is
    /// dismissed only by `cancelled` or `reclaimed`. A session that stopped,
    /// lost its execution, or whose process ended with an outcome
    /// (`completed`, `failed`, `finished`) still takes the answer, and the
    /// answer resumes it: the request reaches `answered`. Real SQLite store;
    /// the recording controller stands in for the runtime that resumes.
    ///
    /// @tag session-lifecycle
    /// @spec specs/Session-Activity-States.md#a-question-outlives-its-agent
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_ni_od5_a_question_on_a_dormant_or_finished_session_is_answered_and_resumes_it() {
        for status in [
            SessionStatus::Completed,
            SessionStatus::Failed,
            SessionStatus::Finished,
            SessionStatus::Stopped,
            SessionStatus::Interrupted,
        ] {
            let log = FailureLog::new("ni-od5-question-answered-after-process-end");
            let (session_store, session_id) = delivery_test_session(status.clone()).await;
            let pool = session_store.session_delivery_pool().expect("durable test pool");
            let tenant = TenantContext::default();
            let task_id = format!("ni-od5-answer-task-{}", uuid::Uuid::new_v4());
            TaskStore::new(&pool, &tenant)
                .create(&CreateTaskParams {
                    id: Some(TaskId(task_id.clone())),
                    prompt: "answer after the agent exited".to_string(),
                    workspace_path: None,
                    created_by_user_id: None,
                })
                .await
                .expect("create feedback task");
            let feedback = FeedbackRequestStore::new(&pool, &tenant)
                .create(&CreateFeedbackRequestParams {
                    questions: None,
                    task_id,
                    feedback_type: FeedbackType::Question,
                    question: "Proceed?".to_string(),
                    options: None,
                    attachments: None,
                    context: None,
                    session_id: Some(session_id.clone()),
                    content_dir: None,
                    timeout: None,
                    expires_at: None,
                    origin: None,
                })
                .await
                .expect("create pending feedback");
            let controller = Arc::new(DeliveryRecordingController::default());
            let delivered = deliver_feedback_response(
                session_store.clone(),
                Some(controller.clone()),
                FeedbackResponseRequest {
                    session_id: &session_id,
                    liveness_status: status.clone(),
                    message: "yes",
                    response_event: SessionEvent::log(
                        SessionLogLevel::Info,
                        "feedback_responded".to_string(),
                        None,
                        100,
                    ),
                    feedback_id: feedback.id.0,
                    response_json: r#"{"text":"yes"}"#.to_string(),
                    response_comment: None,
                    responder_user_id: Some("user-42".to_string()),
                    deliverer: SessionDeliverer::Human,
                },
            )
            .await;
            let finalized = FeedbackRequestStore::new(&pool, &tenant)
                .get(FeedbackRequestId(feedback.id.0))
                .await
                .expect("read feedback")
                .expect("feedback present");
            let resumed = controller.resumed.lock().expect("resume records").clone();
            log.record(format!(
                "status={status} delivered={delivered:?} finalized={finalized:?} resumed={resumed:?}"
            ));
            assert!(
                matches!(delivered, Ok(SessionDeliveryOutcome::ResumedAndConsumed)),
                "status={status}: the answer must resume the session, got {delivered:?}"
            );
            assert_eq!(
                finalized.status,
                FeedbackStatus::Answered,
                "status={status}"
            );
            assert_eq!(resumed, vec![session_id.clone()], "status={status}");
        }
    }
}
