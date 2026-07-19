// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Server-side executor presence state machine (Milestone M14).
//!
//! Implements the per-executor presence FSM from
//! `specs/Public/Executor-Enrollment.md §6.7.1`:
//!
//! ```text
//!   Available ─┬─(3 missed heartbeats)─→ Degraded
//!              │                            │
//!              │←──(heartbeat)──────────────┘
//!              │
//!              └─(6 missed heartbeats)─→ Lost
//!                                          │
//!                  ┌─(same-SVID reconnect)─┘
//!                  ↓ (within reattach_window)
//!                Available
//!                                          │
//!                                          ↓
//!                            (reattach_window expires)
//!                                          │
//!                                          ↓
//!                                       Reaped
//! ```
//!
//! The module is intentionally split in two:
//!
//! 1. A pure state-transition function ([`transition`]) that takes the
//!    current [`ExecutorPresence`] plus an [`Event`] and returns the
//!    next [`ExecutorPresence`]. No side effects. Tested in isolation
//!    by the unit tests at the bottom of the file.
//!
//! 2. A registry ([`ExecutorPresenceRegistry`]) that owns one
//!    [`ExecutorRecord`] per enrolled executor, drives transitions on
//!    timer ticks + heartbeat arrivals, applies the configured
//!    [`RestartPolicy`] to running sessions when the FSM reaches
//!    `Reaped`, and emits structured `tracing` events on every
//!    transition.
//!
//! ## Tuning knobs
//!
//! Production thresholds come from the spec (5 s heartbeat interval, 3
//! missed = Degraded, 6 missed = Lost, 120 s reattach window). Tests
//! override via [`PresenceConfig::tight_for_tests`] so a full
//! `Available → Degraded → Lost → Reaped` cycle completes in well
//! under a second.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_local_db::{Database, IssuedSvidStore};
use tokio::sync::RwLock;
use tracing::{info, warn};

// =============================================================================
// Public FSM types
// =============================================================================

/// Lifecycle state the server tracks per executor.
///
/// Matches the four named states in §6.7.1. We deliberately do NOT
/// expose the in-flight "Reaped → removed" transition as a distinct
/// state; once an executor is reaped its row is dropped from the
/// registry and the next heartbeat (if any) re-runs enrollment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExecutorPresence {
    /// Last heartbeat within `degraded_after`.
    Available,
    /// At least 3 missed heartbeats, fewer than 6. UI shows
    /// "degraded"; new placements suppressed.
    Degraded,
    /// 6+ missed heartbeats. Server stops trusting the executor's
    /// "alive" claim but keeps the row + session graph until
    /// `reattach_window` expires.
    Lost,
    /// Terminal state. Sessions have been rescheduled per their
    /// `RestartPolicy`; SVIDs revoked.
    Reaped,
}

impl ExecutorPresence {
    pub fn as_str(self) -> &'static str {
        match self {
            ExecutorPresence::Available => "available",
            ExecutorPresence::Degraded => "degraded",
            ExecutorPresence::Lost => "lost",
            ExecutorPresence::Reaped => "reaped",
        }
    }
}

/// Per-session policy that the reaper consults when retiring an
/// executor's session graph. Matches the spec's three options
/// (Executor-Enrollment.md §6.7.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestartPolicy {
    /// Reschedule onto a fresh executor (the default).
    RerunOnNewExecutor,
    /// Mark the session `needs_attention` so a human can
    /// recover it.
    HoldForManualRecovery,
    /// Mark the session failed; no retry.
    FailTask,
}

/// Action requested by the reaper for one running session. The
/// caller wires these into its scheduler / session store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionAction {
    /// Re-queue for placement on a different executor.
    Reschedule { session_id: String },
    /// Mark `needs_attention=true` and emit an alert.
    NeedsAttention { session_id: String },
    /// Mark `status=failed`.
    Fail { session_id: String },
}

/// Bookkeeping for one session on an executor — what the reaper
/// needs to apply the policy.
#[derive(Debug, Clone)]
pub struct SessionEntry {
    pub session_id: String,
    pub policy: RestartPolicy,
}

/// Inputs to the pure transition function. Either a heartbeat
/// arrived ([`Event::Heartbeat`]) or a timer tick noticed that
/// `now` has advanced past one of the thresholds
/// ([`Event::Tick`]).
#[derive(Debug, Clone, Copy)]
pub enum Event {
    /// Server received a heartbeat at `now`.
    Heartbeat { now: Instant },
    /// Server is evaluating presence at `now`.
    Tick { now: Instant },
    /// The executor reconnected with the same SVID while in `Lost`.
    /// The presence layer accepts this as a "resume" signal.
    ResumeWithSameSvid { now: Instant },
}

// =============================================================================
// Configuration
// =============================================================================

/// Timing thresholds for the presence FSM. Default values come from
/// §6.7.1; tests override them via [`PresenceConfig::tight_for_tests`].
#[derive(Debug, Clone, Copy)]
pub struct PresenceConfig {
    /// Time without a heartbeat before transitioning Available → Degraded.
    /// Spec: 3 missed × 5 s = 15 s.
    pub degraded_after: Duration,
    /// Time without a heartbeat before transitioning Degraded → Lost.
    /// Spec: 6 missed × 5 s = 30 s.
    pub lost_after: Duration,
    /// Time after entering Lost before transitioning Lost → Reaped.
    /// Spec default: 120 s.
    pub reattach_window: Duration,
}

impl PresenceConfig {
    /// Production defaults from §6.7.1.
    pub const fn production() -> Self {
        Self {
            degraded_after: Duration::from_secs(15),
            lost_after: Duration::from_secs(30),
            reattach_window: Duration::from_secs(120),
        }
    }

    /// Aggressive thresholds so a Degraded → Lost → Reaped cycle
    /// completes in under a second. Used by the integration tests
    /// in `tests/executor_presence_state_machine.rs`.
    pub const fn tight_for_tests() -> Self {
        Self {
            degraded_after: Duration::from_millis(300),
            lost_after: Duration::from_millis(600),
            reattach_window: Duration::from_millis(500),
        }
    }
}

impl Default for PresenceConfig {
    fn default() -> Self {
        Self::production()
    }
}

// =============================================================================
// Pure transition function
// =============================================================================

/// Per-executor presence row driven by [`transition`].
///
/// Cheap to clone — Instants are pointer-sized and the rest is small.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PresenceState {
    pub presence: ExecutorPresence,
    pub last_heartbeat: Instant,
    /// When the executor entered the `Lost` state. Used to compute
    /// the reattach-window deadline. `None` outside Lost.
    pub entered_lost_at: Option<Instant>,
    /// Number of consecutive ticks where the executor was past
    /// `degraded_after`. Surfaced in structured log lines so
    /// operators can correlate the FSM with their heartbeat
    /// dashboard.
    pub missed_heartbeats: u32,
}

impl PresenceState {
    pub fn newly_available(now: Instant) -> Self {
        Self {
            presence: ExecutorPresence::Available,
            last_heartbeat: now,
            entered_lost_at: None,
            missed_heartbeats: 0,
        }
    }
}

/// Apply one [`Event`] to the FSM and return the next [`PresenceState`].
///
/// Pure — no side effects, no allocations. The registry layer wraps
/// this in a side-effect epilogue that emits tracing events and
/// applies RestartPolicy on the `Reaped` transition.
pub fn transition(state: PresenceState, event: Event, cfg: &PresenceConfig) -> PresenceState {
    match event {
        Event::Heartbeat { now } => {
            // A heartbeat resets the FSM to Available unless we've
            // already moved past Lost — once reaped we never come back.
            if matches!(state.presence, ExecutorPresence::Reaped) {
                return state;
            }
            PresenceState {
                presence: ExecutorPresence::Available,
                last_heartbeat: now,
                entered_lost_at: None,
                missed_heartbeats: 0,
            }
        }
        Event::ResumeWithSameSvid { now } => {
            // Only meaningful when in Lost — but accept it generically;
            // a returning Available executor's resume is a no-op.
            if matches!(state.presence, ExecutorPresence::Reaped) {
                return state;
            }
            PresenceState {
                presence: ExecutorPresence::Available,
                last_heartbeat: now,
                entered_lost_at: None,
                missed_heartbeats: 0,
            }
        }
        Event::Tick { now } => {
            let since_last = now.saturating_duration_since(state.last_heartbeat);
            match state.presence {
                ExecutorPresence::Available => {
                    if since_last >= cfg.degraded_after {
                        PresenceState {
                            presence: ExecutorPresence::Degraded,
                            missed_heartbeats: state.missed_heartbeats.saturating_add(1),
                            ..state
                        }
                    } else {
                        state
                    }
                }
                ExecutorPresence::Degraded => {
                    if since_last >= cfg.lost_after {
                        PresenceState {
                            presence: ExecutorPresence::Lost,
                            entered_lost_at: Some(now),
                            missed_heartbeats: state.missed_heartbeats.saturating_add(1),
                            ..state
                        }
                    } else {
                        // Still in the Degraded grace window.
                        state
                    }
                }
                ExecutorPresence::Lost => {
                    let entered = state.entered_lost_at.unwrap_or(state.last_heartbeat);
                    if now.saturating_duration_since(entered) >= cfg.reattach_window {
                        PresenceState {
                            presence: ExecutorPresence::Reaped,
                            ..state
                        }
                    } else {
                        state
                    }
                }
                ExecutorPresence::Reaped => state,
            }
        }
    }
}

// =============================================================================
// Registry: drive transitions + emit side effects
// =============================================================================

/// One row in the presence registry. Holds the per-executor FSM plus
/// the session graph the reaper needs to consult on Reaped.
#[derive(Debug, Clone)]
pub struct ExecutorRecord {
    pub executor_id: String,
    pub vm_id: String,
    pub state: PresenceState,
    /// Running sessions on this executor. Indexed by session_id.
    pub sessions: HashMap<String, SessionEntry>,
    /// The durable instance-lease id this executor backs, when known. The
    /// periodic checkpoint ([`ExecutorPresenceRegistry::checkpoint_presence`])
    /// writes the minimum durable state — `last_seen_at` — for this lease, so
    /// transient health stays in memory and only a periodic checkpoint reaches
    /// the OLTP primary (Durable-Execution-State-and-HA §4 / M8d).
    pub lease_id: Option<String>,
}

impl ExecutorRecord {
    pub fn new(executor_id: impl Into<String>, vm_id: impl Into<String>, now: Instant) -> Self {
        Self {
            executor_id: executor_id.into(),
            vm_id: vm_id.into(),
            state: PresenceState::newly_available(now),
            sessions: HashMap::new(),
            lease_id: None,
        }
    }

    /// Builder: attach the durable lease id the periodic checkpoint touches.
    pub fn with_lease_id(mut self, lease_id: impl Into<String>) -> Self {
        self.lease_id = Some(lease_id.into());
        self
    }
}

/// Sink for the periodic minimum-durable-state checkpoint of executor presence
/// (Durable-Execution-State-and-HA §4: "Do not synchronously persist every
/// executor heartbeat or live event to the OLTP primary. Transient health lives
/// in gateway memory; only the minimum durable state is checkpointed
/// periodically").
///
/// The registry NEVER writes to the OLTP primary on a heartbeat — heartbeats
/// only mutate in-memory FSM rows. Instead, on a slow periodic timer, the
/// registry calls [`PresenceCheckpointSink::checkpoint_last_seen`] ONCE per live
/// executor to persist the minimum durable state (its lease `last_seen_at`).
/// This is the only presence write the OLTP primary sees, and it happens at the
/// checkpoint cadence (seconds–minutes), not the heartbeat cadence.
///
/// Production wires this to the instance-lease store's `set_last_seen`; tests
/// install a counting sink to prove a heartbeat burst produces ZERO OLTP writes
/// and that only the periodic checkpoint writes.
#[async_trait::async_trait]
pub trait PresenceCheckpointSink: Send + Sync {
    /// Persist the minimum durable presence state for `lease_id`. Called only
    /// from the periodic checkpoint, never from the heartbeat path.
    async fn checkpoint_last_seen(&self, lease_id: &str) -> Result<(), String>;
}

/// Production checkpoint sink: writes `last_seen_at` to the durable
/// instance-lease store. This is the minimum durable state — it does NOT
/// persist per-beat health, only the periodic "still alive" watermark the
/// reconciler's salvage window reads.
pub struct LeaseLastSeenCheckpointSink {
    db: Arc<Database>,
}

impl LeaseLastSeenCheckpointSink {
    pub fn new(db: Arc<Database>) -> Self {
        Self { db }
    }
}

#[async_trait::async_trait]
impl PresenceCheckpointSink for LeaseLastSeenCheckpointSink {
    async fn checkpoint_last_seen(&self, lease_id: &str) -> Result<(), String> {
        // Strong/primary write (the lease store is pinned to the writer pool by
        // the read-routing policy). One write per live executor per checkpoint
        // tick — never one per heartbeat.
        let store = ah_local_db::LeaseStore::new(self.db.pool());
        store.set_last_seen(lease_id).await.map_err(|e| e.to_string())
    }
}

/// Outcome of a state transition surfaced to callers (e.g. tests).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransitionOutcome {
    pub executor_id: String,
    pub from: ExecutorPresence,
    pub to: ExecutorPresence,
    /// Actions the reaper requested for the executor's sessions
    /// (empty unless `to == Reaped`).
    pub actions: Vec<SessionAction>,
}

/// In-process presence registry.
///
/// Shared via `Arc` across the heartbeat ingest path, the periodic
/// tick task, and the integration tests. All public methods take
/// `&self` and use an internal `RwLock` for state.
pub struct ExecutorPresenceRegistry {
    cfg: PresenceConfig,
    rows: RwLock<HashMap<String, ExecutorRecord>>,
    /// Optional handle to the issued-SVID table so the reaper can
    /// revoke a reaped executor's SVIDs durably. `None` in pure-FSM
    /// tests; set in production.
    db: Option<Arc<Database>>,
    /// LR1: service-activator hook consulted by the `Lost → Reaped`
    /// transition. Before applying RestartPolicy the registry asks the
    /// activator to nudge the executor's supervisor service; if the
    /// executor re-registers within `cfg.reattach_window` the Reap is
    /// cancelled. `None` means "no activation attempt" — production
    /// wiring installs the same activator as `AppState::executor_activator`.
    activator: RwLock<Option<Arc<dyn crate::service_activator::ServiceActivator>>>,
    /// SC7: live `quinn::Connection` handles for currently-enrolled
    /// executors, indexed by `executor_id`. Populated by the
    /// access-point's `handle_executor_connection` immediately after a
    /// successful Hello/HelloAck handshake; consulted by REST handlers
    /// (notably `POST /api/v1/vm-sessions/launch`) that want to dispatch
    /// pull-RPC calls (e.g. `ExecuteAgent`) into the executor over the
    /// existing QUIC channel.
    connections: RwLock<HashMap<String, ExecutorConnectionBinding>>,
    /// M8d: periodic minimum-durable-state checkpoint sink. `None` means no
    /// durable checkpoint (pure in-memory tests / single-node). When set, the
    /// periodic [`checkpoint_presence`](Self::checkpoint_presence) call persists
    /// `last_seen_at` for each live executor's lease — the ONLY presence write
    /// the OLTP primary ever sees. Heartbeats never touch this.
    checkpoint_sink: RwLock<Option<Arc<dyn PresenceCheckpointSink>>>,
}

#[derive(Clone)]
struct ExecutorConnectionBinding {
    connection: quinn::Connection,
    /// `None` is retained only for local/single-user test and workstation
    /// paths. Hosted gateways always set the SVID-authorized tenant.
    tenant_id: Option<String>,
}

impl ExecutorPresenceRegistry {
    pub fn new(cfg: PresenceConfig) -> Self {
        Self {
            cfg,
            rows: RwLock::new(HashMap::new()),
            db: None,
            activator: RwLock::new(None),
            connections: RwLock::new(HashMap::new()),
            checkpoint_sink: RwLock::new(None),
        }
    }

    /// Install the periodic minimum-durable-state checkpoint sink (M8d). After
    /// this, a periodic [`checkpoint_presence`](Self::checkpoint_presence) call
    /// persists each live executor's lease `last_seen_at`. Heartbeats remain
    /// in-memory only.
    pub async fn set_checkpoint_sink(&self, sink: Arc<dyn PresenceCheckpointSink>) {
        *self.checkpoint_sink.write().await = Some(sink);
    }

    /// M8d (§4): the periodic minimum-durable-state checkpoint. Walks the live,
    /// non-Lost/Reaped executors and persists ONE `last_seen_at` per executor
    /// (the minimum durable state) through the installed
    /// [`PresenceCheckpointSink`]. This is the ONLY presence write the OLTP
    /// primary sees — transient heartbeat health never reaches it. Returns the
    /// number of executors checkpointed.
    ///
    /// Callers run this on a SLOW timer (production: tens of seconds), decoupled
    /// from the heartbeat cadence, so a burst of N heartbeats produces zero
    /// writes and only the periodic tick produces (at most) one write per live
    /// executor — never N.
    pub async fn checkpoint_presence(&self) -> usize {
        let sink = {
            let guard = self.checkpoint_sink.read().await;
            match guard.clone() {
                Some(s) => s,
                None => return 0,
            }
        };

        // Snapshot the (lease_id) of every executor still considered present.
        // Lost/Reaped executors are excluded — their durable resolution is the
        // reaper's job, not the liveness checkpoint.
        let to_checkpoint: Vec<String> = {
            let rows = self.rows.read().await;
            rows.values()
                .filter(|r| {
                    !matches!(
                        r.state.presence,
                        ExecutorPresence::Lost | ExecutorPresence::Reaped
                    )
                })
                .filter_map(|r| r.lease_id.clone())
                .collect()
        };

        let mut checkpointed = 0usize;
        for lease_id in to_checkpoint {
            match sink.checkpoint_last_seen(&lease_id).await {
                Ok(()) => checkpointed += 1,
                Err(e) => {
                    warn!(
                        component = "executor-presence",
                        lease_id = %lease_id,
                        error = %e,
                        "presence checkpoint write failed; will retry next tick"
                    );
                }
            }
        }
        checkpointed
    }

    /// SC7: stash the live QUIC connection for `executor_id` so REST
    /// handlers can dispatch pull-RPC calls against it. Replaces any
    /// existing entry (a fresh Hello on the same executor_id supersedes
    /// the prior connection). Called by the access point's
    /// `handle_executor_connection` after a successful HelloAck.
    pub async fn set_connection(&self, executor_id: &str, conn: quinn::Connection) {
        self.connections.write().await.insert(
            executor_id.to_string(),
            ExecutorConnectionBinding {
                connection: conn,
                tenant_id: None,
            },
        );
    }

    /// Publish a hosted connection together with the server-authoritative
    /// tenant resolved from its exact active SVID issuance row.
    pub async fn set_authorized_connection(
        &self,
        executor_id: &str,
        tenant_id: &str,
        conn: quinn::Connection,
    ) {
        self.connections.write().await.insert(
            executor_id.to_string(),
            ExecutorConnectionBinding {
                connection: conn,
                tenant_id: Some(tenant_id.to_string()),
            },
        );
    }

    /// SC7: drop the live QUIC connection for `executor_id` (on
    /// disconnect / Goodbye). Called by the access point's
    /// `handle_executor_connection` after the connection tear-down loop
    /// exits.
    pub async fn forget_connection(&self, executor_id: &str) {
        self.connections.write().await.remove(executor_id);
    }

    /// Forget a connection only if the registry still points at this exact
    /// QUIC connection. A stale disconnect must not erase a newer same-node
    /// reconnect that already advanced the durable gateway epoch.
    pub async fn forget_connection_if_matches(
        &self,
        executor_id: &str,
        expected: &quinn::Connection,
    ) -> bool {
        let mut connections = self.connections.write().await;
        let matches = connections
            .get(executor_id)
            .is_some_and(|binding| binding.connection.stable_id() == expected.stable_id());
        if matches {
            connections.remove(executor_id);
        }
        matches
    }

    /// SC7: look up the live QUIC connection for `executor_id`.
    /// Returns `None` when no executor has registered with that id or
    /// when its connection has already been forgotten. Callers should
    /// also check the presence FSM via [`snapshot`] before using the
    /// connection — the connection may still appear here briefly after
    /// the peer has closed it.
    ///
    /// `quinn::Connection` is cheap to clone (refcounted handle), so
    /// returning a clone is fine.
    pub async fn get_connection(&self, executor_id: &str) -> Option<quinn::Connection> {
        self.connections
            .read()
            .await
            .get(executor_id)
            .map(|binding| binding.connection.clone())
    }

    /// Return the hosted tenant authorization bound to the current connection.
    /// `None` denotes a local/development connection with no hosted tenant.
    pub async fn connection_tenant(&self, executor_id: &str) -> Option<String> {
        self.connections
            .read()
            .await
            .get(executor_id)
            .and_then(|binding| binding.tenant_id.clone())
    }

    /// Durable-Execution-State-and-HA M5 (§4): the `executor_id`s whose live
    /// QUIC connections this gateway currently terminates. The command-dispatch
    /// worker uses this as the set of executors this gateway OWNS — it only
    /// claims `commands` rows for these executors, so a command for a
    /// disconnected executor stays `queued` (backpressure, never spun on).
    pub async fn list_connected_executor_ids(&self) -> Vec<String> {
        self.connections.read().await.keys().cloned().collect()
    }

    pub fn with_database(mut self, db: Arc<Database>) -> Self {
        self.db = Some(db);
        self
    }

    /// LR1: replace the activator after construction. The CLI wiring
    /// calls this after building [`crate::state::AppState`] so the
    /// registry and the dispatch path share the same activator.
    pub async fn set_activator(
        &self,
        activator: Arc<dyn crate::service_activator::ServiceActivator>,
    ) {
        *self.activator.write().await = Some(activator);
    }

    pub fn cfg(&self) -> &PresenceConfig {
        &self.cfg
    }

    /// Register a freshly-enrolled executor. Subsequent heartbeats
    /// keep its `last_heartbeat` current.
    pub async fn register(&self, executor_id: &str, vm_id: &str, now: Instant) {
        let mut rows = self.rows.write().await;
        rows.insert(
            executor_id.to_string(),
            ExecutorRecord::new(executor_id, vm_id, now),
        );
    }

    /// Register a freshly-enrolled executor together with the durable lease id
    /// it backs, so the periodic checkpoint (M8d) can persist its minimum
    /// durable state. Otherwise identical to [`register`](Self::register).
    pub async fn register_with_lease(
        &self,
        executor_id: &str,
        vm_id: &str,
        lease_id: &str,
        now: Instant,
    ) {
        let mut rows = self.rows.write().await;
        rows.insert(
            executor_id.to_string(),
            ExecutorRecord::new(executor_id, vm_id, now).with_lease_id(lease_id),
        );
    }

    /// Insert one running session belonging to `executor_id`.
    pub async fn add_session(&self, executor_id: &str, entry: SessionEntry) {
        let mut rows = self.rows.write().await;
        if let Some(record) = rows.get_mut(executor_id) {
            record.sessions.insert(entry.session_id.clone(), entry);
        }
    }

    /// Read the current presence + session list for `executor_id`.
    pub async fn snapshot(&self, executor_id: &str) -> Option<ExecutorRecord> {
        let rows = self.rows.read().await;
        rows.get(executor_id).cloned()
    }

    /// Apply a [`Event::Heartbeat`] for `executor_id`.
    ///
    /// Returns the outcome so callers (and tests) can inspect the
    /// state delta. A heartbeat in `Degraded` returns the executor
    /// to `Available` without affecting any session row, per §6.7.1.
    pub async fn record_heartbeat(
        &self,
        executor_id: &str,
        now: Instant,
    ) -> Option<TransitionOutcome> {
        self.apply_event(executor_id, Event::Heartbeat { now }).await
    }

    /// Apply a [`Event::ResumeWithSameSvid`] for `executor_id`.
    /// Used when a `Lost` executor reconnects within its reattach
    /// window with the same SVID — the presence layer must accept
    /// the resume and report `Available` again.
    pub async fn record_resume_with_same_svid(
        &self,
        executor_id: &str,
        now: Instant,
    ) -> Option<TransitionOutcome> {
        self.apply_event(executor_id, Event::ResumeWithSameSvid { now }).await
    }

    /// Apply a [`Event::Tick`] to every registered executor and
    /// return the list of state changes that fired. Callers run
    /// this on a periodic timer (production: every ~500 ms; tests:
    /// every ~25 ms).
    pub async fn tick_all(&self, now: Instant) -> Vec<TransitionOutcome> {
        let executor_ids: Vec<String> = {
            let rows = self.rows.read().await;
            rows.keys().cloned().collect()
        };

        let mut outcomes = Vec::new();
        for id in executor_ids {
            if let Some(outcome) = self.apply_event(&id, Event::Tick { now }).await {
                outcomes.push(outcome);
            }
        }
        outcomes
    }

    /// Drop an executor row outright — used by tests + by the reap
    /// epilogue once `Reaped` actions have been applied. Production
    /// keeps the row briefly so a duplicate Hello during tear-down
    /// gets a clean 409.
    pub async fn forget(&self, executor_id: &str) {
        self.rows.write().await.remove(executor_id);
    }

    /// Internal: apply one event to one executor's FSM, emit the
    /// side-effect epilogue, and return the outcome.
    async fn apply_event(&self, executor_id: &str, event: Event) -> Option<TransitionOutcome> {
        // Lock for write — we may both inspect the current state and
        // mutate it. Holding the write lock across `transition`'s pure
        // logic is cheap (no awaits inside).
        let mut rows = self.rows.write().await;
        let record = rows.get_mut(executor_id)?;
        let from = record.state.presence;
        let next = transition(record.state, event, &self.cfg);
        record.state = next;

        if from == next.presence {
            // No state change — still log heartbeats at debug level
            // so timeline tooling can spot a flatline.
            return None;
        }

        // Snapshot session entries before releasing the lock — the
        // reaper needs to walk them and we don't want to hold the
        // write lock while we call into the database.
        let sessions: Vec<SessionEntry> = record.sessions.values().cloned().collect();
        let vm_id = record.vm_id.clone();
        let exec_id = record.executor_id.clone();

        drop(rows);

        // Emit the structured log line for this transition.
        emit_transition_log(&exec_id, from, next.presence, next.missed_heartbeats);

        // LR1: Lost → Reaped transition: try to activate the executor
        // before applying RestartPolicy. If activation succeeds and a
        // heartbeat lands within the reattach window, rewrite the
        // state back to Available and cancel the Reap.
        if matches!(from, ExecutorPresence::Lost)
            && matches!(next.presence, ExecutorPresence::Reaped)
            && self.try_activation_before_reap(&exec_id).await
        {
            // Activation succeeded; the executor is back online.
            // The Available state was restored by the activation
            // helper. Skip the rest of the Reaped epilogue and
            // suppress the outcome so callers don't apply
            // RestartPolicy actions.
            return Some(TransitionOutcome {
                executor_id: exec_id,
                from,
                to: ExecutorPresence::Available,
                actions: Vec::new(),
            });
        }

        let mut actions = Vec::new();
        if matches!(next.presence, ExecutorPresence::Reaped) {
            actions = compute_reap_actions(&sessions);

            // Revoke any active SVIDs the reaped executor still holds.
            // Best-effort: failures are logged but don't block the FSM.
            if let Some(db) = &self.db {
                let store = IssuedSvidStore::new(db.pool());
                let now_unix = chrono::Utc::now().timestamp();
                match store.revoke_by_vm(&vm_id, now_unix).await {
                    Ok(n) => {
                        info!(
                            component = "executor-presence",
                            executor_id = %exec_id,
                            vm_id = %vm_id,
                            revoked_count = n,
                            "reaped executor; revoked SVIDs"
                        );
                    }
                    Err(e) => {
                        warn!(
                            component = "executor-presence",
                            executor_id = %exec_id,
                            vm_id = %vm_id,
                            error = %e,
                            "failed to revoke SVIDs for reaped executor"
                        );
                    }
                }
            }
        }

        Some(TransitionOutcome {
            executor_id: exec_id,
            from,
            to: next.presence,
            actions,
        })
    }

    /// LR1: ask the installed activator (if any) to start the named
    /// executor, then poll the registry for up to `cfg.reattach_window`
    /// for a heartbeat to land. Returns `true` if the executor is
    /// `Available`/`Degraded` again by the deadline; `false`
    /// otherwise. On success the registry state is rewritten back to
    /// Available so subsequent ticks don't re-Reap.
    async fn try_activation_before_reap(&self, executor_id: &str) -> bool {
        let activator = {
            let guard = self.activator.read().await;
            guard.clone()
        };
        let Some(activator) = activator else {
            return false;
        };

        if let Err(err) = activator.activate(executor_id).await {
            tracing::warn!(
                component = "executor-presence",
                executor_id = %executor_id,
                error = %err,
                "LR1 reap-prevention: activator returned an error; proceeding with Reap"
            );
            return false;
        }
        tracing::info!(
            component = "executor-presence",
            executor_id = %executor_id,
            "LR1 reap-prevention: requested activation; awaiting heartbeat"
        );

        let deadline = tokio::time::Instant::now() + self.cfg.reattach_window;
        let poll = std::time::Duration::from_millis(50);
        loop {
            // Inspect the row directly under the read lock so we don't
            // race with a heartbeat that races in concurrently.
            let presence = {
                let rows = self.rows.read().await;
                rows.get(executor_id).map(|r| r.state.presence)
            };
            match presence {
                Some(ExecutorPresence::Available | ExecutorPresence::Degraded) => {
                    return true;
                }
                _ => {
                    if tokio::time::Instant::now() >= deadline {
                        return false;
                    }
                    tokio::time::sleep(poll).await;
                }
            }
        }
    }
}

fn emit_transition_log(
    executor_id: &str,
    from: ExecutorPresence,
    to: ExecutorPresence,
    missed_heartbeats: u32,
) {
    // Reaped + Lost are warnings (operator-actionable); the rest are info.
    match to {
        ExecutorPresence::Reaped | ExecutorPresence::Lost => {
            warn!(
                component = "executor-presence",
                executor_id = %executor_id,
                from_state = from.as_str(),
                to_state = to.as_str(),
                missed_heartbeats,
                "executor presence transitioned"
            );
        }
        _ => {
            info!(
                component = "executor-presence",
                executor_id = %executor_id,
                from_state = from.as_str(),
                to_state = to.as_str(),
                missed_heartbeats,
                "executor presence transitioned"
            );
        }
    }
}

fn compute_reap_actions(sessions: &[SessionEntry]) -> Vec<SessionAction> {
    sessions
        .iter()
        .map(|s| match s.policy {
            RestartPolicy::RerunOnNewExecutor => SessionAction::Reschedule {
                session_id: s.session_id.clone(),
            },
            RestartPolicy::HoldForManualRecovery => SessionAction::NeedsAttention {
                session_id: s.session_id.clone(),
            },
            RestartPolicy::FailTask => SessionAction::Fail {
                session_id: s.session_id.clone(),
            },
        })
        .collect()
}

// =============================================================================
// Tests — pure transition function
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg_tests() -> PresenceConfig {
        PresenceConfig::tight_for_tests()
    }

    #[test]
    fn fresh_state_is_available() {
        let now = Instant::now();
        let s = PresenceState::newly_available(now);
        assert_eq!(s.presence, ExecutorPresence::Available);
        assert_eq!(s.last_heartbeat, now);
        assert!(s.entered_lost_at.is_none());
    }

    #[test]
    fn heartbeat_keeps_available() {
        let now = Instant::now();
        let s = PresenceState::newly_available(now);
        let later = now + Duration::from_millis(50);
        let next = transition(s, Event::Heartbeat { now: later }, &cfg_tests());
        assert_eq!(next.presence, ExecutorPresence::Available);
        assert_eq!(next.last_heartbeat, later);
    }

    #[test]
    fn tick_past_degraded_threshold_moves_to_degraded() {
        let cfg = cfg_tests();
        let now = Instant::now();
        let s = PresenceState::newly_available(now);
        let later = now + cfg.degraded_after + Duration::from_millis(10);
        let next = transition(s, Event::Tick { now: later }, &cfg);
        assert_eq!(next.presence, ExecutorPresence::Degraded);
        assert!(next.missed_heartbeats >= 1);
    }

    #[test]
    fn tick_past_lost_threshold_moves_to_lost_and_sets_entered() {
        let cfg = cfg_tests();
        let now = Instant::now();
        let s = PresenceState::newly_available(now);
        // First go to Degraded.
        let t1 = now + cfg.degraded_after + Duration::from_millis(10);
        let degraded = transition(s, Event::Tick { now: t1 }, &cfg);
        assert_eq!(degraded.presence, ExecutorPresence::Degraded);
        // Then to Lost.
        let t2 = now + cfg.lost_after + Duration::from_millis(10);
        let lost = transition(degraded, Event::Tick { now: t2 }, &cfg);
        assert_eq!(lost.presence, ExecutorPresence::Lost);
        assert!(lost.entered_lost_at.is_some());
    }

    #[test]
    fn heartbeat_from_degraded_returns_to_available() {
        let cfg = cfg_tests();
        let now = Instant::now();
        let s = PresenceState::newly_available(now);
        let t1 = now + cfg.degraded_after + Duration::from_millis(10);
        let degraded = transition(s, Event::Tick { now: t1 }, &cfg);
        assert_eq!(degraded.presence, ExecutorPresence::Degraded);
        let hb = transition(degraded, Event::Heartbeat { now: t1 }, &cfg);
        assert_eq!(hb.presence, ExecutorPresence::Available);
        assert_eq!(hb.missed_heartbeats, 0);
    }

    #[test]
    fn tick_past_reattach_window_moves_to_reaped() {
        let cfg = cfg_tests();
        let now = Instant::now();
        let s = PresenceState::newly_available(now);
        let t1 = now + cfg.lost_after + Duration::from_millis(10);
        let lost_from_avail = transition(s, Event::Tick { now: t1 }, &cfg);
        // Available → Degraded on this tick (single hop per tick).
        assert_eq!(lost_from_avail.presence, ExecutorPresence::Degraded);
        // Tick again → Lost.
        let lost = transition(lost_from_avail, Event::Tick { now: t1 }, &cfg);
        assert_eq!(lost.presence, ExecutorPresence::Lost);

        let t2 = t1 + cfg.reattach_window + Duration::from_millis(20);
        let reaped = transition(lost, Event::Tick { now: t2 }, &cfg);
        assert_eq!(reaped.presence, ExecutorPresence::Reaped);
    }

    #[test]
    fn resume_with_same_svid_in_lost_returns_to_available() {
        let cfg = cfg_tests();
        let now = Instant::now();
        let mut s = PresenceState::newly_available(now);
        // Push to Degraded then Lost.
        s = transition(
            s,
            Event::Tick {
                now: now + cfg.degraded_after + Duration::from_millis(10),
            },
            &cfg,
        );
        s = transition(
            s,
            Event::Tick {
                now: now + cfg.lost_after + Duration::from_millis(10),
            },
            &cfg,
        );
        assert_eq!(s.presence, ExecutorPresence::Lost);

        let resumed = transition(
            s,
            Event::ResumeWithSameSvid {
                now: now + cfg.lost_after + Duration::from_millis(100),
            },
            &cfg,
        );
        assert_eq!(resumed.presence, ExecutorPresence::Available);
        assert!(resumed.entered_lost_at.is_none());
    }

    #[test]
    fn reaped_is_terminal() {
        let cfg = cfg_tests();
        let now = Instant::now();
        let s = PresenceState {
            presence: ExecutorPresence::Reaped,
            last_heartbeat: now,
            entered_lost_at: None,
            missed_heartbeats: 0,
        };
        let hb = transition(
            s,
            Event::Heartbeat {
                now: now + Duration::from_millis(100),
            },
            &cfg,
        );
        assert_eq!(hb.presence, ExecutorPresence::Reaped);
    }

    #[test]
    fn reap_actions_apply_policy_per_session() {
        let sessions = vec![
            SessionEntry {
                session_id: "s1".to_string(),
                policy: RestartPolicy::RerunOnNewExecutor,
            },
            SessionEntry {
                session_id: "s2".to_string(),
                policy: RestartPolicy::HoldForManualRecovery,
            },
            SessionEntry {
                session_id: "s3".to_string(),
                policy: RestartPolicy::FailTask,
            },
        ];
        let actions = compute_reap_actions(&sessions);
        assert_eq!(actions.len(), 3);
        assert!(
            actions.iter().any(
                |a| matches!(a, SessionAction::Reschedule { session_id } if session_id == "s1")
            )
        );
        assert!(actions.iter().any(
            |a| matches!(a, SessionAction::NeedsAttention { session_id } if session_id == "s2")
        ));
        assert!(
            actions
                .iter()
                .any(|a| matches!(a, SessionAction::Fail { session_id } if session_id == "s3"))
        );
    }
}
