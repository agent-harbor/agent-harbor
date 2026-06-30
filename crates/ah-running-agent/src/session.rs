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
use tokio::sync::Mutex as AsyncMutex;

use crate::SharedRunningAgent;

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
        }
    }

    /// Create a live session backed by an already-running agent handle.
    pub fn live(session_id: impl Into<String>, agent: SharedRunningAgent) -> Self {
        Self {
            identity: SessionIdentity::new(session_id),
            agent: Some(agent),
            resuming: false,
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
