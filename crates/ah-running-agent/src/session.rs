// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The [`Session`] abstraction and a [`SessionRegistry`] that resolves a
//! session — live or dormant — by id.
//!
//! Where [`RunningAgent`](crate::RunningAgent) is purely a handle to a *live
//! agent process*, a [`Session`] is the **durable identity of a unit of agent
//! work** that is aware of whether a live agent process currently backs it.
//! See `specs/Session-Lifecycle.md` for the design.
//!
//! A `Session` wraps:
//!
//! 1. **Durable identity & history** — the session id plus its persisted state
//!    (the AHR recording and the agent's native session file). This survives
//!    process death and is modelled here by [`SessionIdentity`]; the concrete
//!    persistence machinery (`AgentSessionWriter`, the AHR recording) is reused,
//!    not redefined, here.
//! 2. **An optional live handle** — [`Option<SharedRunningAgent>`]. Present iff
//!    an agent process is currently backing the session.
//! 3. **A liveness / restore state** — [`SessionLiveness`] (`Live` / `Dormant`
//!    / `Resuming`), reported by [`Session::liveness`].
//!
//! The resume *recipe* (snapshot restore + session-file regeneration + agent
//! launch) and the unified `deliver(message)` entry point are layered on top of
//! this state model in later Session-Lifecycle milestones (M1/M2); this module
//! provides the authoritative state and the registry they build on.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use ah_domain_types::SessionLiveness;
use ah_rest_api_contract::{
    ContextInjectionTag, MULTI_PARTICIPANT_PREAMBLE, PARTICIPANT_BLOCK_RULE_NOTE, Participant,
    ParticipantTransition, SessionAgentQuestionKind, SessionAgentQuestionOption, SessionDeliverer,
    SessionEndOutcome, SessionEvent, SessionStatus, attribution_framing_marker,
    render_attributed_message, render_join_announcement, render_leave_announcement,
};
use async_trait::async_trait;
use tokio::sync::Mutex as AsyncMutex;

use crate::{AgentInput, RunningAgentError, RunningAgentResult, SharedRunningAgent};

/// Sink that receives the canonical session-lifecycle transition events emitted
/// by a [`Session`] as it changes state.
///
/// Per `specs/Session-Lifecycle.md` the `Session` emits timestamped
/// `SessionStarted` / `SessionAwaitingInput` / `SessionResumed` / `SessionEnded`
/// events into the recorded session-event stream. This trait is the seam
/// through which those events are persisted: `ah-running-agent` stays free of
/// any storage dependency, while the daemon / REST layer supplies a sink that
/// writes to the recorded [`SessionEvent`] stream.
///
/// # Liveness reconciliation
///
/// M0 left two derivations of liveness — the in-memory [`Session::liveness`]
/// (which probes the backing process) and the REST projection from the
/// persisted `status` column — which can diverge if a process exits without
/// the persisted status being updated. To keep them in agreement on the
/// transitions M3 owns, every emitting transition reports, via
/// [`SessionLifecycleSink::persist_status`], the persisted [`SessionStatus`]
/// whose [`SessionStatus::liveness`] matches the new in-memory liveness. In
/// particular, [`Session::end`] persists a `Dormant`-mapped status alongside
/// the `SessionEnded` event so a process-exit / park transition never leaves
/// the REST projection reporting `Live`.
pub trait SessionLifecycleSink: Send + Sync {
    /// Record a lifecycle event into the durable recorded session-event stream.
    fn record_event(&self, session_id: &str, event: SessionEvent);

    /// Persist the session's execution status so the REST projection's
    /// liveness derivation agrees with the in-memory runtime liveness. Called
    /// by every emitting transition with a status whose
    /// [`SessionStatus::liveness`] equals the new [`SessionLiveness`].
    fn persist_status(&self, session_id: &str, status: SessionStatus);
}

/// The durable per-session inbox seam (`specs/Session-Lifecycle.md`
/// §Unified Delivery).
///
/// Every message handed to [`Session::deliver`] is committed here before
/// routing. A live push therefore survives server death, a dormant resumer
/// consumes the committed input while materializing, and an already-running
/// materializer observes inputs appended during `Resuming`.
///
/// `ah-running-agent` stays free of any storage dependency; the daemon / REST
/// layer supplies the concrete durable journal. Inbox durability does not mean
/// transport success: adapters expose delivered history only after a structured
/// consumer acknowledges the operation, preserving honest history on rejection.
#[async_trait]
pub trait SessionInbox: Send + Sync {
    /// Commit `message` durably before the selected live/resume delivery.
    ///
    /// Implementations must preserve per-session order and return only after the
    /// write is durable. They must not expose an unacknowledged attempt as
    /// delivered user history.
    async fn enqueue(
        &self,
        session_id: &str,
        message: &str,
    ) -> RunningAgentResult<Option<SessionLiveness>>;
}

/// The **resume recipe** seam (`specs/Session-Lifecycle.md` §Resume /
/// Continuation).
///
/// Materializes a fresh live [`RunningAgent`](crate::RunningAgent) for a dormant
/// session from its durable state and **consumes the queued inbox messages** so
/// the resumed process picks up where the session left off. The returned handle
/// is adopted by the same [`Session`] (same session id, continuous history).
///
/// # M1 / M2 boundary
///
/// For Session-Lifecycle **M1** this is the "trigger resume" hook: a resumer
/// really materializes a process and really drains the inbox into it (tests
/// supply a mock/test process; the contract — a resumed process that consumes
/// the queued message — is exercised end-to-end). The *production* recipe —
/// wiring `SessionForker` + `AgentExecutor::import_session` + the per-agent
/// `--resume` / `--session` flags + the snapshot-restore / session-file
/// regeneration continuity guarantee — is **M2**. M1 deliberately leaves that
/// production forker/import wiring to M2; this trait is the seam M2 fills.
#[async_trait]
pub trait SessionResumer: Send + Sync {
    /// Materialize a fresh live handle for `session_id` from durable state and
    /// consume the queued inbox messages on startup. Returns the adopted
    /// `RunningAgent` (which must share `session_id`).
    async fn resume(&self, session_id: &str) -> RunningAgentResult<SharedRunningAgent>;
}

/// Current wall-clock time in Unix milliseconds, the timestamp encoding used by
/// the recorded [`SessionEvent`] stream.
fn now_millis() -> u64 {
    chrono::Utc::now().timestamp_millis().max(0) as u64
}

/// The durable identity of a session.
///
/// For M0 this is the stable session id; the session's persisted history (the
/// AHR recording and the agent's native session file) is addressed by this id
/// through the existing recording / [`AgentSessionWriter`] machinery and
/// survives the death of any backing process.
///
/// [`AgentSessionWriter`]: ../../ah_core/index.html
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionIdentity {
    session_id: String,
}

impl SessionIdentity {
    /// Construct a durable identity for `session_id`.
    pub fn new(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
        }
    }

    /// The stable session id. Matches the id used in REST URLs, in
    /// `SessionEvent` payloads, and as the registry key.
    pub fn session_id(&self) -> &str {
        &self.session_id
    }
}

/// The durable identity of a unit of agent work, aware of whether a live agent
/// process currently backs it.
///
/// A `Session` couples a [`SessionIdentity`] (which survives process death)
/// with an optional live [`RunningAgent`](crate::RunningAgent) handle and the
/// authoritative [`SessionLiveness`] state. Liveness is *authoritative*, not a
/// blind probe: an explicit `Resuming` marker takes precedence (a process is
/// being materialized from durable state), otherwise it is derived from whether
/// a backing process is present and still running.
pub struct Session {
    identity: SessionIdentity,
    /// The live process backing this session, if any.
    agent: Option<SharedRunningAgent>,
    /// `true` while a live process is being materialized from durable state.
    /// This is the explicit transient marker for the `Resuming` state; it is
    /// cleared once a fresh handle is adopted via [`Session::adopt`].
    resuming: bool,
    /// Optional sink that receives lifecycle transition events. When absent,
    /// the emitting transition methods perform the state change only (no
    /// events are recorded). The daemon / REST layer attaches a sink via
    /// [`Session::set_lifecycle_sink`].
    lifecycle: Option<Arc<dyn SessionLifecycleSink>>,
    /// Optional durable delivery inbox. When attached, every message handed to
    /// [`Session::deliver`] is enqueued here before being routed so the same
    /// payload is available to a dormant resumer.
    inbox: Option<Arc<dyn SessionInbox>>,
    /// Optional resume recipe. When attached, delivering to a `Dormant` session
    /// materializes a fresh live handle (which drains the inbox) and adopts it.
    resumer: Option<Arc<dyn SessionResumer>>,
    /// `true` while the session is **awaiting user action to continue** — either
    /// it parked on a feedback request ([`Session::await_input`], which also goes
    /// `Dormant`) or it ended its turn with a report while its process is still
    /// alive ([`Session::set_awaiting_input`]). A delivery that resolves this
    /// wait is a *continuation* the Prevented-Halts metric counts, so
    /// [`Session::deliver`] emits `SessionResumed{deliverer}` even on the live
    /// push path when this flag is set. Cleared by every resume/deliver that
    /// resolves it.
    awaiting_input: bool,
    /// What the wait [`Self::awaiting_input`] marks is: a question the session
    /// is blocked on (`QuestionPending`), the agent's turn end (`TurnEnded`),
    /// or not known (`Unknown`). A Manager delivery that resolves the wait
    /// records it after its `SessionResumed` (`SessionResumedKind`, Session-
    /// Analytics M7 D2), which is what tells the prevented-halts metric's
    /// `manager.answer` from `manager.continue`.
    awaiting_kind: ah_rest_api_contract::AwaitingInputKind,
    /// In-memory set of participant ids that have already joined the roster in
    /// this process, so [`Session::deliver_as`] emits a `Joined` transition on a
    /// participant's first delivery and `Active` thereafter. The *durable*
    /// roster is reconstructed from the recorded event stream
    /// ([`ah_rest_api_contract::SessionRoster::from_events`]); this set only
    /// avoids emitting a duplicate join within a single live process.
    roster_seen: std::collections::HashSet<String>,
    /// `true` once the multi-participant preamble has been injected in this
    /// process. Injected lazily by [`Session::deliver_as`] the first time a
    /// *second* distinct participant, or an untrusted one, is about to appear,
    /// so a solo owner session with no sharing / bound channel never pays for it
    /// and the agent reads the nonce rule before any untrusted envelope
    /// (Multi-Participant M1, static-framing-first per
    /// `specs/Prompt-Engineering.md`).
    preamble_injected: bool,
    /// `true` once this [`Session`] value has itself delivered the rule that
    /// bounds an untrusted participant's block: in the preamble, or in
    /// [`PARTICIPANT_BLOCK_RULE_NOTE`]. Unlike `preamble_injected`,
    /// [`Session::restore_participant_context`] never sets it: a preamble
    /// restored from the durable history may predate the per-call nonce and
    /// so not state the rule, and the history does not say which.
    block_rule_stated: bool,
}

impl Session {
    /// Create a dormant session: durable identity exists, no live process
    /// backs it. This is how a session is represented when it is resolved from
    /// persisted state without (yet) materializing a process.
    pub fn dormant(session_id: impl Into<String>) -> Self {
        Self {
            identity: SessionIdentity::new(session_id),
            agent: None,
            resuming: false,
            lifecycle: None,
            inbox: None,
            resumer: None,
            awaiting_input: false,
            awaiting_kind: ah_rest_api_contract::AwaitingInputKind::Unknown,
            roster_seen: std::collections::HashSet::new(),
            preamble_injected: false,
            block_rule_stated: false,
        }
    }

    /// Create a live session backed by an already-running agent handle.
    pub fn live(session_id: impl Into<String>, agent: SharedRunningAgent) -> Self {
        Self {
            identity: SessionIdentity::new(session_id),
            agent: Some(agent),
            resuming: false,
            lifecycle: None,
            inbox: None,
            resumer: None,
            awaiting_input: false,
            awaiting_kind: ah_rest_api_contract::AwaitingInputKind::Unknown,
            roster_seen: std::collections::HashSet::new(),
            preamble_injected: false,
            block_rule_stated: false,
        }
    }

    /// The session's durable identity.
    pub fn identity(&self) -> &SessionIdentity {
        &self.identity
    }

    /// The stable session id.
    pub fn session_id(&self) -> &str {
        self.identity.session_id()
    }

    /// The live process handle backing this session, if one is currently
    /// attached. Note that a handle may be attached but no longer running; use
    /// [`Session::liveness`] for the authoritative state.
    pub fn running_agent(&self) -> Option<&SharedRunningAgent> {
        self.agent.as_ref()
    }

    /// Report the authoritative liveness / restore state.
    ///
    /// - `Resuming` while a process is being materialized (the explicit marker
    ///   set by [`Session::mark_resuming`]).
    /// - `Live` while a backing process is present **and** still running.
    /// - `Dormant` otherwise (no process was ever attached, or the attached
    ///   process has exited).
    pub async fn liveness(&self) -> SessionLiveness {
        if self.resuming {
            return SessionLiveness::Resuming;
        }
        match &self.agent {
            Some(agent) if agent.is_running().await => SessionLiveness::Live,
            _ => SessionLiveness::Dormant,
        }
    }

    /// Begin materializing a live process from durable state: transition into
    /// the transient `Resuming` state. The previous handle (if any) is dropped;
    /// the freshly materialized handle is installed later via
    /// [`Session::adopt`].
    pub fn mark_resuming(&mut self) {
        self.agent = None;
        self.resuming = true;
    }

    /// Adopt a freshly materialized (or initial) live handle under this same
    /// session id, transitioning to `Live`. Per the spec, the resumed process
    /// is a new `RunningAgent` adopted by the *same* `Session` (continuous
    /// history), so this clears any in-flight `Resuming` marker.
    pub fn adopt(&mut self, agent: SharedRunningAgent) {
        debug_assert_eq!(
            agent.session_id(),
            self.session_id(),
            "adopted RunningAgent must share the session id"
        );
        self.agent = Some(agent);
        self.resuming = false;
    }

    /// Drop the backing process and return to `Dormant`. Used after the agent
    /// exits, after the session parks awaiting input, or after a controlled
    /// stop. History remains durable and addressable by id.
    pub fn mark_dormant(&mut self) {
        self.agent = None;
        self.resuming = false;
    }

    /// Attach the [`SessionLifecycleSink`] that receives this session's
    /// lifecycle transition events. Replaces any previously attached sink.
    pub fn set_lifecycle_sink(&mut self, sink: Arc<dyn SessionLifecycleSink>) {
        self.lifecycle = Some(sink);
    }

    /// `true` if a lifecycle sink is attached.
    pub fn has_lifecycle_sink(&self) -> bool {
        self.lifecycle.is_some()
    }

    /// Attach the durable [`SessionInbox`] this session commits inputs to.
    /// Replaces any previously attached inbox.
    pub fn set_inbox(&mut self, inbox: Arc<dyn SessionInbox>) {
        self.inbox = Some(inbox);
    }

    /// Attach the [`SessionResumer`] used to materialize a live handle when a
    /// message is delivered to a `Dormant` session. Replaces any previously
    /// attached resumer.
    pub fn set_resumer(&mut self, resumer: Arc<dyn SessionResumer>) {
        self.resumer = Some(resumer);
    }

    /// Mark whether the session is **awaiting user action to continue**.
    ///
    /// [`Session::await_input`] already sets this when a session parks on a
    /// feedback request (and goes `Dormant`). This explicit setter is for the
    /// other awaiting form the Prevented-Halts metric counts: an implementer
    /// that **ended its turn** with a report while its process is still *live*
    /// (a turn-end steer target). The delivery wiring sets it from the
    /// originating decision point so a live-but-awaiting continuation still emits
    /// `SessionResumed{deliverer}` — see [`Session::deliver`].
    ///
    /// It records no kind for the wait: a Manager delivery that resolves it
    /// records none, and the metric counts it as the continuation the resume
    /// proves (`manager.continue`). A caller that knows what the session waits
    /// for uses [`Session::set_awaiting`].
    pub fn set_awaiting_input(&mut self, awaiting: bool) {
        self.awaiting_input = awaiting;
        self.awaiting_kind = ah_rest_api_contract::AwaitingInputKind::Unknown;
    }

    /// Mark the session **awaiting user action to continue**, as
    /// [`Session::set_awaiting_input`]`(true)` does, and say what it waits
    /// for: a question it is blocked on (`QuestionPending`) or the direction
    /// it asked for when it ended its turn (`TurnEnded`). A Manager delivery
    /// that resolves the wait records this kind after its `SessionResumed`
    /// (`SessionResumedKind`), so the prevented-halts metric counts it as
    /// `manager.answer` or `manager.continue` (Session-Analytics M7 D2).
    pub fn set_awaiting(&mut self, kind: ah_rest_api_contract::AwaitingInputKind) {
        self.awaiting_input = true;
        self.awaiting_kind = kind;
    }

    /// What the session's current wait is for (`Unknown` when it is not
    /// awaiting input, or when the wait was marked without a kind).
    pub fn awaiting_kind(&self) -> ah_rest_api_contract::AwaitingInputKind {
        if self.awaiting_input {
            self.awaiting_kind
        } else {
            ah_rest_api_contract::AwaitingInputKind::Unknown
        }
    }

    /// Restore participant-framing state from the durable session history.
    ///
    /// REST delivery constructs a short-lived [`Session`] for each request.
    /// Supplying the currently present participant ids prevents repeat senders
    /// from being re-announced as new joins, while `preamble_injected` prevents
    /// the multi-participant preamble from being injected again after resume.
    /// Callers must derive both values from trusted recorded events, never from
    /// sender-controlled request fields.
    ///
    /// A restored preamble may predate the per-call nonce and so not state the
    /// rule that bounds an untrusted participant's block, so the first untrusted
    /// message this value delivers is still preceded by
    /// [`PARTICIPANT_BLOCK_RULE_NOTE`] (see `deliver_as`).
    pub fn restore_participant_context<I>(&mut self, participant_ids: I, preamble_injected: bool)
    where
        I: IntoIterator<Item = String>,
    {
        self.roster_seen.extend(participant_ids);
        self.preamble_injected = preamble_injected;
    }

    /// `true` while the session is awaiting user action to continue (parked on a
    /// feedback request or having ended its turn awaiting direction).
    pub fn is_awaiting_input(&self) -> bool {
        self.awaiting_input
    }

    /// `true` if a durable delivery inbox is attached.
    pub fn has_inbox(&self) -> bool {
        self.inbox.is_some()
    }

    /// `true` if a resumer is attached.
    pub fn has_resumer(&self) -> bool {
        self.resumer.is_some()
    }

    async fn stage_in_inbox(&self, message: &str) -> RunningAgentResult<Option<SessionLiveness>> {
        if let Some(inbox) = self.inbox.as_ref() {
            return inbox.enqueue(self.session_id(), message).await;
        }
        Ok(None)
    }

    fn emit(&self, event: SessionEvent) {
        if let Some(sink) = self.lifecycle.as_ref() {
            sink.record_event(self.session_id(), event);
        }
    }

    fn persist_status(&self, status: SessionStatus) {
        if let Some(sink) = self.lifecycle.as_ref() {
            sink.persist_status(self.session_id(), status);
        }
    }

    /// Transition: the session's **first live process starts**. Adopts `agent`,
    /// transitions to `Live`, and emits [`SessionEvent::SessionStarted`].
    ///
    /// This is the start-of-life transition; a process materialized while
    /// *resuming* a dormant session is installed with [`Session::adopt`]
    /// instead (the `SessionResumed` event having been emitted at
    /// [`Session::resume`]), so `SessionStarted` is emitted exactly once.
    pub fn start(&mut self, agent: SharedRunningAgent) {
        self.adopt(agent);
        self.persist_status(SessionStatus::Running);
        self.emit(SessionEvent::session_started(now_millis()));
    }

    /// Transition: the session **requests input and parks**, going `Dormant`
    /// waiting on a human/Manager reply. Drops the live handle and emits
    /// [`SessionEvent::SessionAwaitingInput`] carrying the `request` that opened
    /// the wait (e.g. a feedback-request id).
    ///
    /// Persists a `Dormant`-mapped status (`Paused`) so the REST projection
    /// agrees with the in-memory liveness while the session is parked.
    pub fn await_input(&mut self, request: impl Into<String>) {
        self.mark_dormant();
        self.set_awaiting(ah_rest_api_contract::AwaitingInputKind::QuestionPending);
        self.persist_status(SessionStatus::Paused);
        for event in SessionEvent::awaiting_input_pair(
            request,
            ah_rest_api_contract::AwaitingInputKind::QuestionPending,
            now_millis(),
        ) {
            self.emit(event);
        }
    }

    /// Transition: the session parks on a **synchronous blocking question** the
    /// native/third-party agent asked (Agent-Question-Automation M4).
    ///
    /// This is the production park/release seam for the first-class blocking
    /// `agentQuestion` category. It reuses the exact same awaiting-input
    /// machinery as [`Session::await_input`] — drop the live handle, set
    /// `awaiting_input`, persist a `Dormant`-mapped status (`Paused`) — but emits
    /// **both** [`SessionEvent::SessionAwaitingInput`] (the generic park signal
    /// consumers already key off) **and** the first-class
    /// [`SessionEvent::AgentQuestion`] (carrying the question `kind`, `prompt`,
    /// and `options`), both correlated by the same `request` id.
    ///
    /// Release is the **existing** [`Session::deliver`] path: delivering an
    /// answer clears `awaiting_input` and emits `SessionResumed{deliverer}`
    /// (Live push or Dormant restore+resume). This method adds **no** parallel
    /// release primitive — a blocking question is released only by `deliver`.
    ///
    /// See `specs/Agent-Question-Automation.md` §"Synchronous Blocking
    /// Questions vs. Async Feedback Requests".
    pub fn await_question(
        &mut self,
        request: impl Into<String>,
        kind: SessionAgentQuestionKind,
        prompt: impl Into<String>,
        options: &[SessionAgentQuestionOption],
    ) {
        let request = request.into();
        self.mark_dormant();
        self.set_awaiting(ah_rest_api_contract::AwaitingInputKind::QuestionPending);
        self.persist_status(SessionStatus::Paused);
        // Emit the generic park signal first (so consumers that only key off
        // SessionAwaitingInput still see the park), then the first-class
        // question event carrying the kind/prompt/options.
        for event in SessionEvent::awaiting_input_pair(
            request.clone(),
            ah_rest_api_contract::AwaitingInputKind::QuestionPending,
            now_millis(),
        ) {
            self.emit(event);
        }
        self.emit(SessionEvent::agent_question(
            request,
            kind,
            prompt,
            options,
            now_millis(),
        ));
    }

    /// Transition: the session parks because it needs an **interactive provider
    /// login** to continue (Interactive-Login-Requests M1).
    ///
    /// This is the production park/release seam for a durable `LoginRequest`. It
    /// reuses the exact same awaiting-input machinery as [`Session::await_input`]
    /// and [`Session::await_question`] — drop the live handle, set
    /// `awaiting_input`, persist a `Dormant`-mapped status (`Paused`) — but emits
    /// **both** [`SessionEvent::SessionAwaitingInput`] (the generic park signal
    /// consumers already key off) **and** the first-class
    /// [`SessionEvent::LoginRequired`] (carrying the target `provider` and an
    /// opaque `surface` handle), both correlated by the same `request_id` (the
    /// `LoginRequest` id).
    ///
    /// Release is the **existing** [`Session::deliver`] path: delivering a
    /// synthetic "authenticated" message clears `awaiting_input` and emits
    /// `SessionResumed{deliverer}` (in production, `deliverer = system`). This
    /// method adds **no** parallel release primitive — a login park is released
    /// only by `deliver`, exactly like a blocking question.
    ///
    /// See `specs/Interactive-Login-Requests.md` §"The requester parks and
    /// resumes".
    pub fn await_login(
        &mut self,
        request_id: impl Into<String>,
        provider: impl Into<String>,
        surface: impl Into<String>,
    ) {
        let request_id = request_id.into();
        self.mark_dormant();
        self.set_awaiting(ah_rest_api_contract::AwaitingInputKind::QuestionPending);
        self.persist_status(SessionStatus::Paused);
        // Emit the generic park signal first (so consumers that only key off
        // SessionAwaitingInput still see the park), then the first-class
        // login-required event carrying the provider/surface.
        for event in SessionEvent::awaiting_input_pair(
            request_id.clone(),
            ah_rest_api_contract::AwaitingInputKind::QuestionPending,
            now_millis(),
        ) {
            self.emit(event);
        }
        self.emit(SessionEvent::login_required(
            request_id,
            provider,
            surface,
            now_millis(),
        ));
    }

    /// Transition: the session parks because an **irreversible outward step**
    /// it prepared waits on a person's approval (APR-AREQ1,
    /// `specs/Interactive-Login-Requests.md` § Approval requests).
    ///
    /// The approval sibling of [`Session::await_login`], on the same seam: it
    /// drops the live handle, sets `awaiting_input` and persists a
    /// `Dormant`-mapped status (`Paused`), and emits **both**
    /// [`SessionEvent::SessionAwaitingInput`] (the generic park signal) **and**
    /// the first-class [`SessionEvent::ApprovalRequired`] (the category a
    /// decider must hold and a one-line summary of the step), correlated by
    /// `request_id` (the approval request id).
    ///
    /// Release is the **existing** [`Session::deliver`] path: delivering the
    /// decision (the approved or edited text, or the rejection and its reason)
    /// clears `awaiting_input` and emits `SessionResumed{deliverer}`. No
    /// parallel release primitive exists.
    pub fn await_approval(
        &mut self,
        request_id: impl Into<String>,
        category: impl Into<String>,
        summary: impl Into<String>,
    ) {
        let request_id = request_id.into();
        self.mark_dormant();
        self.set_awaiting(ah_rest_api_contract::AwaitingInputKind::QuestionPending);
        self.persist_status(SessionStatus::Paused);
        for event in SessionEvent::awaiting_input_pair(
            request_id.clone(),
            ah_rest_api_contract::AwaitingInputKind::QuestionPending,
            now_millis(),
        ) {
            self.emit(event);
        }
        self.emit(SessionEvent::approval_required(
            request_id,
            category,
            summary,
            now_millis(),
        ));
    }

    /// Transition: a queued/delivered message **resumes the session from
    /// `Dormant`**. Marks the session `Resuming` and emits
    /// [`SessionEvent::SessionResumed`] carrying the `deliverer` (human /
    /// Manager / system) of the resuming message. The freshly materialized live
    /// handle is installed afterwards with [`Session::adopt`].
    ///
    /// The `deliverer` is what lets the Prevented-Halts metric
    /// (`specs/Prevented-Halts-Metric.md`) count Manager-driven
    /// continuations (`deliverer = Manager`).
    pub fn resume(&mut self, deliverer: SessionDeliverer) {
        self.mark_resuming();
        self.persist_status(SessionStatus::Resuming);
        self.emit_resumed(SessionEvent::session_resumed(deliverer, now_millis()));
    }

    /// Emit `resumed` (a `SessionResumed`) for the delivery that resolves the
    /// current wait, and clear the wait. A Manager continuation is followed by
    /// the `SessionResumedKind` of the wait it ended when that is known
    /// ([`Session::set_awaiting`]), so the prevented-halts metric tells a
    /// question it answered (`manager.answer`) from a turn end it followed
    /// (`manager.continue`); without a known kind the resume is emitted alone
    /// and counts as `manager.continue`, the continuation it proves
    /// (Session-Analytics M7 D2). Other deliverers' resumes are emitted alone:
    /// they are no prevented halt, so their kind decides nothing.
    fn emit_resumed(&mut self, resumed: SessionEvent) {
        let kind = self.awaiting_kind();
        self.awaiting_input = false;
        self.awaiting_kind = ah_rest_api_contract::AwaitingInputKind::Unknown;
        let manager = matches!(
            &resumed,
            SessionEvent::SessionResumed(event) if event.deliverer == SessionDeliverer::Manager
        );
        if manager && kind != ah_rest_api_contract::AwaitingInputKind::Unknown {
            for event in SessionEvent::session_resumed_pair(resumed, kind) {
                self.emit(event);
            }
        } else {
            self.emit(resumed);
        }
    }

    /// Participant-aware variant of [`Session::resume`]: emits a
    /// `SessionResumed` event that records the delivering [`Participant`]'s
    /// `participant_id` (the coarse `deliverer` remains the `kind` projection).
    /// See `specs/Multi-Participant-Sessions.md` (M0).
    fn resume_from(&mut self, participant: &Participant) {
        self.mark_resuming();
        self.persist_status(SessionStatus::Resuming);
        self.emit_resumed(SessionEvent::session_resumed_from(
            participant,
            now_millis(),
        ));
    }

    /// Emit the roster transition for a participant that is delivering a
    /// message: `Joined` on its first appearance in this process, `Active`
    /// thereafter. Idempotent within a process; the durable roster is folded
    /// from these recorded events.
    fn touch_roster(&mut self, participant: &Participant) {
        let transition = if self.roster_seen.insert(participant.participant_id.clone()) {
            ParticipantTransition::Joined
        } else {
            ParticipantTransition::Active
        };
        self.emit(SessionEvent::participant(
            participant,
            transition,
            now_millis(),
        ));
    }

    /// Record that a participant has gone **idle** (crossed the inactivity
    /// window) — a roster transition, emitted into the recorded stream so the
    /// durable roster reflects it. See Multi-Participant-Sessions.md §"Roster
    /// lifecycle".
    pub fn mark_participant_idle(&mut self, participant: &Participant) {
        self.emit(SessionEvent::participant(
            participant,
            ParticipantTransition::Idle,
            now_millis(),
        ));
    }

    /// Record that a participant has **left** the roster (drive grant revoked /
    /// expired, or the co-driver closed the session). Emits a `Left` roster
    /// transition and forgets the in-memory join marker so a later return
    /// re-announces a join.
    pub fn mark_participant_left(&mut self, participant: &Participant) {
        self.roster_seen.remove(&participant.participant_id);
        let now = now_millis();
        self.emit(SessionEvent::participant(
            participant,
            ParticipantTransition::Left,
            now,
        ));
        // System-authored departure note, recorded into the session timeline so
        // the agent's context reflects the participant leaving
        // (Multi-Participant-Sessions M1 §"Join and leave announcements").
        self.emit(SessionEvent::context_injection(
            ContextInjectionTag::ParticipantLeft,
            Some(&participant.participant_id),
            render_leave_announcement(participant),
            now,
        ));
    }

    /// Transition: the session **terminates** (completed / failed / cancelled).
    /// Drops the backing process (returning to `Dormant`) and emits
    /// [`SessionEvent::SessionEnded`] carrying the terminal `outcome`.
    ///
    /// Reconciliation: this also persists the `Dormant`-mapped status for the
    /// outcome (via [`SessionEndOutcome::to_status`]) so the process-exit / park
    /// transition can never leave the REST projection reporting `Live` while
    /// the in-memory runtime liveness is `Dormant`.
    pub fn end(&mut self, outcome: SessionEndOutcome) {
        self.mark_dormant();
        self.persist_status(outcome.to_status());
        self.emit(SessionEvent::session_ended(outcome, now_millis()));
    }

    /// **Unified delivery** (`specs/Session-Lifecycle.md` §Unified
    /// Delivery): the single entry point any producer (a human via the
    /// WebUI/TUI, the Manager Agent, a channel adapter) uses to send a message
    /// into a session, **liveness-agnostic to the caller**.
    ///
    /// The message is first committed to the attached durable inbox, then routed on the
    /// authoritative [`Session::liveness`]. The surrounding adapter commits
    /// durable user history only after this method reports success:
    ///
    /// - **`Live`** — pushed to the running agent via
    ///   [`RunningAgent::send_input`](crate::RunningAgent::send_input)
    ///   (`AgentInput::Prompt`). If the live
    ///   session was **awaiting user action to continue** (parked on a feedback
    ///   request or having ended its turn awaiting direction — see
    ///   [`Session::set_awaiting_input`]), a `SessionResumed{deliverer}` event is
    ///   emitted *before* the push so a continuation that keeps an
    ///   otherwise-halted live session going is still counted by the
    ///   Prevented-Halts metric.
    /// - **`Dormant`** — the inbox now holds the message; the session
    ///   transitions to `Resuming` (emitting [`SessionEvent::SessionResumed`]
    ///   with `deliverer`), the attached [`SessionResumer`] materializes a fresh
    ///   live handle that drains the inbox on startup, and that handle is
    ///   adopted (transitioning back to `Live`). Returns
    ///   [`RunningAgentError::NotSupported`] when no resumer is attached (the
    ///   durable input remains available to the caller for retry policy).
    /// - **`Resuming`** — queued only; the in-flight materializing process
    ///   consumes it from the inbox on startup.
    ///
    /// `deliverer` records who sent the resuming message (human / Manager /
    /// system); it is the field the Prevented-Halts metric
    /// (`specs/Prevented-Halts-Metric.md`) reads to count Manager-driven
    /// continuations on the `Dormant` path.
    pub async fn deliver(
        &mut self,
        message: &str,
        deliverer: SessionDeliverer,
    ) -> RunningAgentResult<SessionDeliveryOutcome> {
        // Back-compatible path: no explicit participant. Routes exactly as
        // before, emitting the legacy `SessionResumed{deliverer}` (no
        // participant_id, no roster transition).
        self.route_delivery(message, deliverer, None).await
    }

    /// **Attributed unified delivery** (`Multi-Participant-Sessions.md` §"The
    /// Participant Model", M0): the same push/resume routing as
    /// [`Session::deliver`], but the message carries a [`Participant`] sender.
    ///
    /// The sender rides along the *existing* delivery path — no new delivery
    /// mechanism. In addition to routing, this:
    ///
    /// - emits a roster transition for the sender (`Joined` on first delivery,
    ///   `Active` thereafter), so the durable roster reconstructs from the
    ///   recorded stream; and
    /// - records the sender's `participant_id` on any `SessionResumed` event it
    ///   emits (the coarse `deliverer` tag stays the `kind` projection).
    ///
    /// Omitting the participant (calling [`Session::deliver`]) preserves today's
    /// behavior exactly.
    pub async fn deliver_as(
        &mut self,
        message: &str,
        from: Participant,
    ) -> RunningAgentResult<SessionDeliveryOutcome> {
        let now = now_millis();
        let is_first_appearance = !self.roster_seen.contains(&from.participant_id);

        // Static framing first (cache-stable, per Prompt-Engineering.md §7): the
        // multi-participant preamble is injected once, as a mid-session system
        // note, the first time a *second* distinct participant is about to appear,
        // or an untrusted one. An untrusted sender's message arrives in a
        // `<participant_message>` block bounded by a per-delivery nonce, and the
        // preamble states the rule the nonce relies on (a block ends only at the
        // closing tag carrying its own nonce), so the agent reads it before the
        // first such block, even when that sender is the session's first (a
        // session bound to a chat) or was seen before the preamble existed. A solo
        // owner session (roster empty until this first sender) never pays for it.
        //
        // A preamble restored from the durable history
        // (`restore_participant_context`, which the REST path calls on every
        // request) may be one injected before the nonce existed, which never
        // stated the rule. So, until this `Session` value has stated the rule
        // itself, an untrusted envelope is preceded by the short rule note
        // instead.
        let mut prefix = String::new();
        let untrusted = from.trust == ah_rest_api_contract::ParticipantTrust::Untrusted;
        if !self.preamble_injected
            && ((is_first_appearance && !self.roster_seen.is_empty()) || untrusted)
        {
            self.preamble_injected = true;
            self.block_rule_stated = true;
            prefix.push_str(MULTI_PARTICIPANT_PREAMBLE);
            prefix.push_str("\n\n");
            self.emit(SessionEvent::context_injection(
                ContextInjectionTag::Preamble,
                None,
                MULTI_PARTICIPANT_PREAMBLE,
                now,
            ));
        } else if untrusted && !self.block_rule_stated {
            self.block_rule_stated = true;
            prefix.push_str(PARTICIPANT_BLOCK_RULE_NOTE);
            prefix.push_str("\n\n");
            self.emit(SessionEvent::context_injection(
                ContextInjectionTag::Preamble,
                None,
                PARTICIPANT_BLOCK_RULE_NOTE,
                now,
            ));
        }

        // System-authored join announcement, delivered before the joiner's first
        // message so the agent's context reflects the change. Emitted for a
        // participant's first appearance once the session is multi-participant
        // aware (i.e. the preamble has been injected); the lone trusted session
        // opener gets no self-announcement, while an untrusted first sender, which
        // brings the preamble, is announced with it.
        if is_first_appearance && self.preamble_injected {
            let announcement = render_join_announcement(&from);
            prefix.push_str(&announcement);
            prefix.push_str("\n\n");
            self.emit(SessionEvent::context_injection(
                ContextInjectionTag::ParticipantJoined,
                Some(&from.participant_id),
                announcement,
                now,
            ));
        }

        // Announce the sender on the roster before routing so the agent's
        // recorded context reflects who is delivering.
        self.touch_roster(&from);

        // Per-message attribution framing (host-generated, sender-immutable): a
        // `[from: …]` header for trusted senders, or the untrusted
        // `<participant_message>` envelope, bounded by a nonce drawn for this
        // delivery. Render it once, record its first line (the header, or the
        // opening tag with that nonce) as the framing marker for audit, then
        // deliver the framed body so the agent actually receives it.
        let rendered = render_attributed_message(&from, message);
        self.emit(SessionEvent::context_injection(
            ContextInjectionTag::Attribution,
            Some(&from.participant_id),
            attribution_framing_marker(&rendered),
            now,
        ));
        let mut framed = format!("{prefix}{rendered}");
        // Another agent's message opens with its tag line whatever context
        // the host adds ahead of it, so a turn it starts is never read as the
        // operator's own (ANC-AREQ7, "The fallback mimics the fleet tooling").
        // The tag also stays right above the words, where
        // `attributed_message_body` finds them.
        if !prefix.is_empty()
            && from.kind == ah_rest_api_contract::ParticipantKind::PeerAgent
            && from.trust == ah_rest_api_contract::ParticipantTrust::Trusted
        {
            framed = format!("{}\n{framed}", from.attribution_header());
        }

        let deliverer = from.deliverer();
        self.route_delivery(&framed, deliverer, Some(&from)).await
    }

    /// Shared routing for [`Session::deliver`] and [`Session::deliver_as`].
    ///
    /// When `participant` is `Some`, `SessionResumed` records the full
    /// `participant_id`; when `None`, the legacy coarse-tag event is emitted.
    async fn route_delivery(
        &mut self,
        message: &str,
        deliverer: SessionDeliverer,
        participant: Option<&Participant>,
    ) -> RunningAgentResult<SessionDeliveryOutcome> {
        // Commit before selecting the route. The durable row survives process
        // death and is shared with whichever materializer owns this session.
        // Delivered history remains a post-acknowledgement projection.
        let durable_liveness = self.stage_in_inbox(message).await?;

        match match durable_liveness {
            Some(liveness) => liveness,
            None => self.liveness().await,
        } {
            SessionLiveness::Live => {
                // A live session that ended its turn awaiting direction (a
                // turn-end steer target) or that parked-then-was-kept-live is
                // *awaiting user action to continue*. Delivering into it is a
                // continuation the Prevented-Halts metric counts, so emit
                // `SessionResumed` even though the process never went Dormant —
                // this is the M4 crux: a Manager steer of a live-awaiting
                // session must still be counted. A routine message to a live
                // session that was NOT awaiting (mid-turn) emits nothing, so it
                // is correctly not counted.
                if self.awaiting_input {
                    self.emit_resumed(match participant {
                        Some(p) => SessionEvent::session_resumed_from(p, now_millis()),
                        None => SessionEvent::session_resumed(deliverer, now_millis()),
                    });
                }
                let agent = self.agent.as_ref().expect("Live implies a backing handle");
                agent.send_input(AgentInput::Prompt(message.to_string())).await?;
                Ok(SessionDeliveryOutcome::PushedToLive)
            }
            SessionLiveness::Resuming => {
                // A process is already being materialized; it drains the inbox
                // on startup. Nothing more to do — the message is queued.
                Ok(SessionDeliveryOutcome::Queued)
            }
            SessionLiveness::Dormant => {
                let resumer = self.resumer.clone().ok_or_else(|| {
                    RunningAgentError::not_supported(
                        "deliver to Dormant session without a resumer (message committed to inbox)",
                    )
                })?;
                // Transition Dormant -> Resuming and emit SessionResumed.
                match participant {
                    Some(p) => self.resume_from(p),
                    None => self.resume(deliverer),
                }
                // Materialize a fresh live handle that drains the queued inbox
                // messages on startup, then adopt it (Resuming -> Live).
                let agent = resumer.resume(self.session_id()).await?;
                self.adopt(agent);
                Ok(SessionDeliveryOutcome::ResumedAndConsumed)
            }
        }
    }
}

/// What [`Session::deliver`] did with a message, so callers can surface the
/// right user-facing affordance without re-probing liveness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionDeliveryOutcome {
    /// The session was `Live`: the message was pushed to the running agent
    /// (after committing it to the durable inbox).
    PushedToLive,
    /// The session was `Dormant`: it was resumed into a fresh live handle that
    /// consumed the queued message on startup.
    ResumedAndConsumed,
    /// The session was already `Resuming`: the message was queued for the
    /// in-flight materializing process to consume on startup.
    Queued,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("session_id", &self.session_id())
            .field("has_live_handle", &self.agent.is_some())
            .field("resuming", &self.resuming)
            .finish()
    }
}

/// A registry that resolves a [`Session`] — live or dormant — by id.
///
/// The registry is the lookup surface the daemon uses to find the `Session`
/// for an incoming request regardless of whether a process currently backs it.
/// Entries are shared (`Arc`) and individually guarded by an async mutex so a
/// caller can hold a session across the `.await` points of
/// [`Session::liveness`] and (in later milestones) delivery / resume.
#[derive(Clone, Default)]
pub struct SessionRegistry {
    sessions: Arc<Mutex<HashMap<String, Arc<AsyncMutex<Session>>>>>,
}

impl SessionRegistry {
    /// Create an empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert (or replace) a session, returning the shared handle stored under
    /// its id.
    pub fn register(&self, session: Session) -> Arc<AsyncMutex<Session>> {
        let id = session.session_id().to_string();
        let entry = Arc::new(AsyncMutex::new(session));
        self.sessions
            .lock()
            .expect("session registry mutex poisoned")
            .insert(id, entry.clone());
        entry
    }

    /// Resolve a session by id. Returns the shared handle whether the session
    /// is live or dormant; `None` if no session with that id is registered.
    pub fn get(&self, session_id: &str) -> Option<Arc<AsyncMutex<Session>>> {
        self.sessions
            .lock()
            .expect("session registry mutex poisoned")
            .get(session_id)
            .cloned()
    }

    /// Remove a session from the registry, returning its handle if present.
    pub fn remove(&self, session_id: &str) -> Option<Arc<AsyncMutex<Session>>> {
        self.sessions
            .lock()
            .expect("session registry mutex poisoned")
            .remove(session_id)
    }

    /// `true` if a session with this id is registered.
    pub fn contains(&self, session_id: &str) -> bool {
        self.sessions
            .lock()
            .expect("session registry mutex poisoned")
            .contains_key(session_id)
    }

    /// Snapshot of all registered session ids.
    pub fn ids(&self) -> Vec<String> {
        self.sessions
            .lock()
            .expect("session registry mutex poisoned")
            .keys()
            .cloned()
            .collect()
    }

    /// Number of registered sessions.
    pub fn len(&self) -> usize {
        self.sessions.lock().expect("session registry mutex poisoned").len()
    }

    /// `true` if no sessions are registered.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}
