// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The [`Session`] abstraction and a [`SessionRegistry`] that resolves a
//! session — live or dormant — by id.
//!
//! Where [`RunningAgent`](crate::RunningAgent) is purely a handle to a *live
//! agent process*, a [`Session`] is the **durable identity of a unit of agent
//! work** that is aware of whether a live agent process currently backs it.
//! See `specs/Public/Session-Lifecycle.md` for the design.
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
use ah_rest_api_contract::{SessionDeliverer, SessionEndOutcome, SessionEvent, SessionStatus};
use tokio::sync::Mutex as AsyncMutex;

use crate::SharedRunningAgent;

/// Sink that receives the canonical session-lifecycle transition events emitted
/// by a [`Session`] as it changes state.
///
/// Per `specs/Public/Session-Lifecycle.md` the `Session` emits timestamped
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
        }
    }

    /// Create a live session backed by an already-running agent handle.
    pub fn live(session_id: impl Into<String>, agent: SharedRunningAgent) -> Self {
        Self {
            identity: SessionIdentity::new(session_id),
            agent: Some(agent),
            resuming: false,
            lifecycle: None,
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
        self.persist_status(SessionStatus::Paused);
        self.emit(SessionEvent::session_awaiting_input(request, now_millis()));
    }

    /// Transition: a queued/delivered message **resumes the session from
    /// `Dormant`**. Marks the session `Resuming` and emits
    /// [`SessionEvent::SessionResumed`] carrying the `deliverer` (human /
    /// Manager / system) of the resuming message. The freshly materialized live
    /// handle is installed afterwards with [`Session::adopt`].
    ///
    /// The `deliverer` is what lets the Prevented-Halts metric
    /// (`specs/Public/Prevented-Halts-Metric.md`) count Manager-driven
    /// continuations (`deliverer = Manager`).
    pub fn resume(&mut self, deliverer: SessionDeliverer) {
        self.mark_resuming();
        self.persist_status(SessionStatus::Resuming);
        self.emit(SessionEvent::session_resumed(deliverer, now_millis()));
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
