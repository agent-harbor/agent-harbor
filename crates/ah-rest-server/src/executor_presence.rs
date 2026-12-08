// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Server-side executor presence state machine (Milestone M14).
//!
//! Implements the per-executor presence FSM from
//! `specs/Executor-Enrollment.md §6.7.1`:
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
//!    [`ExecutorRecord`] per enrolled executor, keyed by
//!    `(executor_id, org_id)` (an attested executor id is not unique across
//!    organizations), drives transitions on timer ticks + heartbeat
//!    arrivals, applies the configured [`RestartPolicy`] to running sessions
//!    when the FSM reaches `Reaped`, and emits structured `tracing` events on
//!    every transition.
//!
//! ## Tuning knobs
//!
//! Production thresholds come from the spec (5 s heartbeat interval, 3
//! missed = Degraded, 6 missed = Lost, 120 s reattach window). Tests
//! override via [`PresenceConfig::tight_for_tests`] so a full
//! `Available → Degraded → Lost → Reaped` cycle completes in well
//! under a second.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_local_db::{Database, IssuedSvidStore, OwnedExecutor};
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

/// Is an executor in this presence state eligible for **new** placements?
///
/// Executor-Enrollment.md §6.7.1 gives exactly one answer, and it does not
/// depend on how the executor was enrolled: `Available` is "eligible for new
/// `LaunchSession` placement", `Degraded` is "no new placements", and `Lost` /
/// `Reaped` are past that. Fleet Connect M3's deliverable is the same sentence
/// from the other side — "placement stops immediately on `Degraded` regardless
/// of source; only the alerting differs" — so this function takes a presence and
/// nothing else, which is what makes "regardless of source" true by
/// construction rather than by review.
pub fn accepts_new_placements(presence: ExecutorPresence) -> bool {
    matches!(presence, ExecutorPresence::Available)
}

/// How an executor came to be in the fleet (Executor-Enrollment.md §2.4.4).
///
/// The server never takes this from anything the executor claims. It is derived
/// from the issuance row behind the SVID the executor presented
/// ([`Self::from_issuance`]): apart from a managed host's token, only the
/// self-enroll mint binds an `owner_user_id` onto a bootstrap token, so on a
/// standard issuance a bound owner *is* the durable record that a user's own
/// daemon enrolled this device. A managed host bound to a single principal
/// (Executor-Enrollment §3.1.1, K2, decision D6) also records its principal
/// as the owner, but the platform provisioned it: it is never `Auto`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum EnrollmentProvenance {
    /// `source = "auto"`: the per-user daemon enrolled this machine because its
    /// owner is signed in. Its disappearance is a closed laptop lid.
    Auto,
    /// `source = "operator"`: a human asserted this host belongs to the fleet.
    /// Its disappearance is an incident.
    Operator,
    /// No issuance row could be read. Treated as `Operator` for alerting,
    /// because failing toward "tell somebody" is the safe direction when the
    /// evidence for "this is a laptop" is missing.
    #[default]
    Unknown,
}

impl EnrollmentProvenance {
    /// Derive provenance from an issued-SVID row's owner binding.
    ///
    /// One function, two callers — the fleet view (`GET /api/v1/executors`) and
    /// the presence registry — so the field a user reads and the field an alert
    /// hangs off cannot develop two answers.
    pub fn from_owner_user_id(owner_user_id: Option<&str>) -> Self {
        match owner_user_id {
            Some(owner) if !owner.is_empty() => Self::Auto,
            _ => Self::Operator,
        }
    }

    /// Derive provenance from an issued-SVID row: a managed-class issuance
    /// (a platform-provisioned host, Executor-Enrollment §3.1.1, K2, decision
    /// D4) is `Operator` whatever principal it is bound to, because its
    /// disappearance is an incident, not a closed laptop lid; any other row is
    /// [`Self::from_owner_user_id`] of its owner binding.
    pub fn from_issuance(row: &ah_local_db::IssuedSvidRow) -> Self {
        if row.managed.is_some() {
            return Self::Operator;
        }
        Self::from_owner_user_id(row.owner_user_id.as_deref())
    }

    /// The wire spelling used by `Executor.source` in the REST fleet view.
    /// `Unknown` renders as `None` — §2.4.4 hangs an alerting decision off this
    /// field and a guessed provenance is worse than an absent one.
    pub fn as_wire_str(self) -> Option<&'static str> {
        match self {
            Self::Auto => Some("auto"),
            Self::Operator => Some("operator"),
            Self::Unknown => None,
        }
    }

    fn as_log_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Operator => "operator",
            Self::Unknown => "unknown",
        }
    }
}

/// Does this executor's arrival in `to` warrant the **operator alert** that a
/// fleet host vanishing raises?
///
/// Executor-Enrollment.md §6.7.1: "for an executor whose enrollment row is
/// `source = "auto"` (§2.4.4), the whole `Degraded → Lost → Reaped` walk is the
/// normal consequence of a closed laptop lid or a daemon idle-shutdown, and the
/// server MUST NOT raise the operator alert it raises for an
/// `operator`-enrolled host vanishing. The transitions still happen — new
/// placements stop immediately, running sessions are handled per their
/// `RestartPolicy` — but the UI phrases it as 'this machine is offline' rather
/// than as a fleet incident."
///
/// So: the alert is a function of provenance *and* the state reached, and
/// nothing else. `Unknown` provenance alerts, because the failure this is
/// protecting against — a real fleet host going dark unnoticed — is worse than
/// a spurious page about a laptop.
pub fn raises_operator_alert(source: EnrollmentProvenance, to: ExecutorPresence) -> bool {
    if !matches!(to, ExecutorPresence::Lost | ExecutorPresence::Reaped) {
        return false;
    }
    !matches!(source, EnrollmentProvenance::Auto)
}

/// What the UI says about an `auto` executor that has gone away: not a fleet
/// incident, just a machine that is not here right now (§6.7.1).
pub const MACHINE_OFFLINE_PHRASING: &str = "this machine is offline";

/// Resolve an executor's enrollment provenance from the SVID serial its
/// connection presented.
///
/// Free-standing rather than a registry method because the caller that holds
/// the evidence is the access point — it has the verified peer certificate and
/// the gateway's `Database` handle — while the registry is constructed long
/// before either exists. An unreadable or absent issuance row yields
/// [`EnrollmentProvenance::Unknown`], which alerts: guessing "laptop" for a host
/// whose evidence could not be read would silence a real incident.
pub async fn resolve_enrollment_provenance(
    database: Option<&Database>,
    executor_id: &str,
    svid_serial: &str,
) -> EnrollmentProvenance {
    let Some(database) = database else {
        return EnrollmentProvenance::Unknown;
    };
    match IssuedSvidStore::new(database.pool()).get_by_serial(svid_serial).await {
        Ok(Some(row)) => EnrollmentProvenance::from_issuance(&row),
        Ok(None) => EnrollmentProvenance::Unknown,
        Err(error) => {
            warn!(
                component = "executor-presence",
                executor_id = %executor_id,
                error = %error,
                "could not read the issued SVID behind this connection; treating the \
                 executor's enrollment provenance as unknown"
            );
            EnrollmentProvenance::Unknown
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
    /// The organization the executor's validated SVID authorizes, which is
    /// half of the row's identity (see [`ExecutorPresenceRegistry`]). `None`
    /// is an untenanted local or development row.
    pub org_id: Option<String>,
    pub vm_id: String,
    pub state: PresenceState,
    /// Running sessions on this executor. Indexed by session_id.
    pub sessions: HashMap<String, SessionEntry>,
    /// Fleet Connect M3 / §2.4.4: how this executor joined the fleet. Decides
    /// whether its disappearance is an operator alert or a closed laptop lid.
    /// Defaults to [`EnrollmentProvenance::Unknown`], which alerts.
    pub source: EnrollmentProvenance,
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
            org_id: None,
            vm_id: vm_id.into(),
            state: PresenceState::newly_available(now),
            sessions: HashMap::new(),
            lease_id: None,
            source: EnrollmentProvenance::Unknown,
        }
    }

    /// Builder: bind the row to the organization its SVID authorizes.
    pub fn in_org(mut self, org_id: impl Into<String>) -> Self {
        self.org_id = Some(org_id.into());
        self
    }

    /// Builder: attach the durable lease id the periodic checkpoint touches.
    pub fn with_lease_id(mut self, lease_id: impl Into<String>) -> Self {
        self.lease_id = Some(lease_id.into());
        self
    }

    /// Builder: record how this executor joined the fleet (§2.4.4).
    pub fn with_source(mut self, source: EnrollmentProvenance) -> Self {
        self.source = source;
        self
    }

    /// The `(executor_id, org_id)` identity this row is registered under.
    pub fn binding(&self) -> OwnedExecutor {
        OwnedExecutor {
            executor_id: self.executor_id.clone(),
            org_id: self.org_id.clone(),
        }
    }
}

/// Which of an executor id's presence bindings a lookup may answer with.
///
/// An executor id alone does not name one executor: an attested id is the
/// cloud instance id, which is not unique across organizations, so two
/// organizations can each have a live executor under one id on one gateway
/// (Durable-Execution-State-and-HA.md §4). The registry therefore keys every
/// row and connection by `(executor_id, org_id)`, and a lookup states whose
/// executor it wants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PresenceScope {
    /// A caller acting for one organization: every hosted request, placement
    /// and command. It answers with that organization's binding, or else an
    /// untenanted local binding, and never another organization's.
    Org(String),
    /// A caller with no organization of its own: a single-user deployment,
    /// whose one organization's request tenant need not match the label the
    /// local gateway stamps, and the local daemon's own loops. It answers with
    /// the executor id's only binding, and with nothing when several
    /// organizations hold the id, so it can never pick one of them at random.
    Unscoped,
}

impl PresenceScope {
    /// The scope of a caller acting for `org_id`.
    pub fn org(org_id: impl Into<String>) -> Self {
        Self::Org(org_id.into())
    }

    /// The scope of a REST request authenticated for `org_id` in
    /// `deployment_mode`. A multi-tenant request acts for its organization. A
    /// single-user deployment has one organization, and every request resolves
    /// to tenant zero whatever label the local gateway stamped on its
    /// connections, so its requests are [`Self::Unscoped`].
    pub fn for_request(deployment_mode: crate::config::DeploymentMode, org_id: &str) -> Self {
        match deployment_mode {
            crate::config::DeploymentMode::MultiTenant => Self::org(org_id),
            crate::config::DeploymentMode::SingleUser => Self::Unscoped,
        }
    }
}

/// Values of one kind (presence rows or live connections) keyed by
/// `(executor_id, org_id)`.
///
/// An untenanted binding (`org_id` `None`) and tenanted bindings never coexist
/// for one executor id. An untenanted binding means the publisher has no
/// tenant model at all (a local, test or development path), so publishing a
/// tenanted binding replaces an untenanted one, and publishing an untenanted
/// binding replaces the tenanted ones. Tenanted bindings of different
/// organizations under one id coexist independently.
struct Bindings<V> {
    by_executor: HashMap<String, BTreeMap<Option<String>, V>>,
}

impl<V> Bindings<V> {
    fn new() -> Self {
        Self {
            by_executor: HashMap::new(),
        }
    }

    /// Publish `value` under `binding`, returning the value it replaces.
    fn insert(&mut self, binding: &OwnedExecutor, value: V) -> Option<V> {
        let orgs = self.by_executor.entry(binding.executor_id.clone()).or_default();
        match binding.org_id {
            Some(_) => {
                orgs.remove(&None);
            }
            None => orgs.retain(|org, _| org.is_none()),
        }
        orgs.insert(binding.org_id.clone(), value)
    }

    fn get_mut(&mut self, binding: &OwnedExecutor) -> Option<&mut V> {
        self.by_executor.get_mut(&binding.executor_id)?.get_mut(&binding.org_id)
    }

    fn get(&self, binding: &OwnedExecutor) -> Option<&V> {
        self.by_executor.get(&binding.executor_id)?.get(&binding.org_id)
    }

    fn remove(&mut self, binding: &OwnedExecutor) -> Option<V> {
        let orgs = self.by_executor.get_mut(&binding.executor_id)?;
        let removed = orgs.remove(&binding.org_id);
        if orgs.is_empty() {
            self.by_executor.remove(&binding.executor_id);
        }
        removed
    }

    /// The binding a lookup of `executor_id` in `scope` answers with (see
    /// [`PresenceScope`]).
    fn resolve(&self, executor_id: &str, scope: &PresenceScope) -> Option<OwnedExecutor> {
        let orgs = self.by_executor.get(executor_id)?;
        let org_id = match scope {
            PresenceScope::Org(org_id) => orgs
                .keys()
                .find(|bound| bound.as_deref() == Some(org_id.as_str()))
                .or_else(|| orgs.keys().find(|bound| bound.is_none()))?
                .clone(),
            PresenceScope::Unscoped => {
                let mut bound = orgs.keys();
                match (bound.next(), bound.next()) {
                    (Some(only), None) => only.clone(),
                    (Some(_), Some(_)) => {
                        warn!(
                            component = "executor-presence",
                            executor_id = %executor_id,
                            organizations = orgs.len(),
                            "an unscoped presence lookup matched several organizations' \
                             executors under one executor id; answering with none"
                        );
                        return None;
                    }
                    (None, _) => return None,
                }
            }
        };
        Some(OwnedExecutor {
            executor_id: executor_id.to_string(),
            org_id,
        })
    }

    fn resolve_value(
        &self,
        executor_id: &str,
        scope: &PresenceScope,
    ) -> Option<(OwnedExecutor, &V)> {
        let binding = self.resolve(executor_id, scope)?;
        let value = self.get(&binding)?;
        Some((binding, value))
    }

    /// The organizations bound under `executor_id` (`None`: untenanted).
    fn orgs_of(&self, executor_id: &str) -> Vec<Option<String>> {
        self.by_executor
            .get(executor_id)
            .map(|orgs| orgs.keys().cloned().collect())
            .unwrap_or_default()
    }

    fn bindings(&self) -> Vec<OwnedExecutor> {
        self.by_executor
            .iter()
            .flat_map(|(executor_id, orgs)| {
                orgs.keys().map(move |org_id| OwnedExecutor {
                    executor_id: executor_id.clone(),
                    org_id: org_id.clone(),
                })
            })
            .collect()
    }

    fn values(&self) -> impl Iterator<Item = &V> {
        self.by_executor.values().flat_map(BTreeMap::values)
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
    /// The organization of the executor that transitioned (`None`:
    /// untenanted); with `executor_id` it names exactly one executor.
    pub org_id: Option<String>,
    pub from: ExecutorPresence,
    pub to: ExecutorPresence,
    /// Actions the reaper requested for the executor's sessions
    /// (empty unless `to == Reaped`).
    pub actions: Vec<SessionAction>,
    /// Fleet Connect M3: whether this transition raised the operator alert an
    /// `operator`-enrolled host vanishing raises (§6.7.1). Reported on the
    /// outcome rather than left implicit in a log level so the decision is a
    /// value callers — the UI, the alert sink, and the tests — can read.
    pub operator_alert: bool,
    /// How the executor joined the fleet, carried alongside the alert decision
    /// so a caller rendering the transition can phrase an `auto` executor's
    /// disappearance as [`MACHINE_OFFLINE_PHRASING`].
    pub source: EnrollmentProvenance,
}

/// In-process presence registry.
///
/// Shared via `Arc` across the heartbeat ingest path, the periodic
/// tick task, and the integration tests. All public methods take
/// `&self` and use an internal `RwLock` for state.
///
/// ## Identity: `(executor_id, org_id)`
///
/// Every presence row and every live connection is keyed by the executor id
/// **and** the organization its validated SVID authorizes (an
/// [`OwnedExecutor`]). An attested executor id is the cloud instance id, which
/// is not unique across organizations, so two organizations' executors can be
/// connected to one gateway under the same id. Each keeps its own binding: its
/// own presence FSM, heartbeats, reap, checkpoint and connection, and the
/// command worker delivers each organization's commands over that
/// organization's connection only (Durable-Execution-State-and-HA.md §4,
/// "Command-delivery contract"). A binding with no organization is an
/// untenanted local or development one; the access point always binds the
/// organization.
///
/// Writers name the exact binding (`*_for`, [`Self::register_in_org`],
/// [`Self::set_authorized_connection`]). Readers name a [`PresenceScope`]
/// (`*_in`). The executor-id-only methods (`snapshot`, `get_connection`,
/// `record_heartbeat`, `forget`, …) are the [`PresenceScope::Unscoped`]
/// forms for callers with no organization; they answer only when the id is
/// held by one binding, and register untenanted rows.
pub struct ExecutorPresenceRegistry {
    cfg: PresenceConfig,
    rows: RwLock<Bindings<ExecutorRecord>>,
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
    /// executors, keyed by `(executor_id, org_id)`. Populated by the
    /// access-point's `handle_executor_connection` immediately after a
    /// successful Hello/HelloAck handshake; consulted by REST handlers
    /// (notably `POST /api/v1/vm-sessions/launch`) that want to dispatch
    /// pull-RPC calls (e.g. `ExecuteAgent`) into the executor over the
    /// existing QUIC channel, and by the command worker.
    connections: RwLock<Bindings<quinn::Connection>>,
    /// M8d: periodic minimum-durable-state checkpoint sink. `None` means no
    /// durable checkpoint (pure in-memory tests / single-node). When set, the
    /// periodic [`checkpoint_presence`](Self::checkpoint_presence) call persists
    /// `last_seen_at` for each live executor's lease — the ONLY presence write
    /// the OLTP primary ever sees. Heartbeats never touch this.
    checkpoint_sink: RwLock<Option<Arc<dyn PresenceCheckpointSink>>>,
}

impl ExecutorPresenceRegistry {
    pub fn new(cfg: PresenceConfig) -> Self {
        Self {
            cfg,
            rows: RwLock::new(Bindings::new()),
            db: None,
            activator: RwLock::new(None),
            connections: RwLock::new(Bindings::new()),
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
    /// Every organization's executor is its own row, so two organizations'
    /// executors under one id checkpoint their own leases.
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

    /// SC7: stash the live QUIC connection for `executor_id` as an
    /// **untenanted** binding (local, test and development paths) so REST
    /// handlers can dispatch pull-RPC calls against it. Replaces any existing
    /// binding of that executor id (a fresh Hello supersedes the prior
    /// connection). A hosted gateway publishes through
    /// [`Self::set_authorized_connection`] instead.
    pub async fn set_connection(&self, executor_id: &str, conn: quinn::Connection) {
        self.connections
            .write()
            .await
            .insert(&OwnedExecutor::untenanted(executor_id), conn);
    }

    /// Publish a connection together with the server-authoritative tenant
    /// resolved from its exact active SVID issuance row. The connection is
    /// bound to `(executor_id, org_id)`: it supersedes only this
    /// organization's previous connection under the id (and an untenanted
    /// one), never another organization's.
    pub async fn set_authorized_connection(
        &self,
        executor_id: &str,
        org_id: &str,
        conn: quinn::Connection,
    ) {
        self.connections
            .write()
            .await
            .insert(&OwnedExecutor::in_org(executor_id, org_id), conn);
    }

    /// SC7: drop the live QUIC connection the unscoped lookup of
    /// `executor_id` resolves to (see [`PresenceScope::Unscoped`]).
    pub async fn forget_connection(&self, executor_id: &str) {
        let mut connections = self.connections.write().await;
        if let Some(binding) = connections.resolve(executor_id, &PresenceScope::Unscoped) {
            connections.remove(&binding);
        }
    }

    /// Forget `binding`'s connection only if the registry still points at this
    /// exact QUIC connection. A stale disconnect must not erase a newer
    /// same-node reconnect that already advanced the durable gateway epoch, and
    /// it never touches another organization's connection under the same
    /// executor id.
    pub async fn forget_connection_if_matches(
        &self,
        binding: &OwnedExecutor,
        expected: &quinn::Connection,
    ) -> bool {
        let mut connections = self.connections.write().await;
        let matches = connections
            .get(binding)
            .is_some_and(|connection| connection.stable_id() == expected.stable_id());
        if matches {
            connections.remove(binding);
        }
        matches
    }

    /// SC7: look up the live QUIC connection the unscoped lookup of
    /// `executor_id` resolves to. Returns `None` when no executor has
    /// registered with that id, when its connection has already been
    /// forgotten, or when several organizations hold the id (a caller acting
    /// for one of them uses [`Self::connection_in`]). Callers should also
    /// check the presence FSM via [`Self::snapshot`] before using the
    /// connection — the connection may still appear here briefly after the
    /// peer has closed it.
    ///
    /// `quinn::Connection` is cheap to clone (refcounted handle), so
    /// returning a clone is fine.
    pub async fn get_connection(&self, executor_id: &str) -> Option<quinn::Connection> {
        self.connection_in(executor_id, &PresenceScope::Unscoped)
            .await
            .map(|(conn, _)| conn)
    }

    /// Return the live connection `scope` resolves `executor_id` to, together
    /// with the hosted tenant bound to it, read under a **single** lock
    /// acquisition.
    ///
    /// Reattach (`Executor-Enrollment.md` §6.7.1) and command dispatch need
    /// both facts to be about the *same* binding. In [`PresenceScope::Org`]
    /// the connection is that organization's (or an untenanted one), never
    /// another organization's under the same id.
    pub async fn connection_in(
        &self,
        executor_id: &str,
        scope: &PresenceScope,
    ) -> Option<(quinn::Connection, Option<String>)> {
        let connections = self.connections.read().await;
        connections
            .resolve_value(executor_id, scope)
            .map(|(binding, conn)| (conn.clone(), binding.org_id))
    }

    /// [`Self::connection_in`] for the unscoped lookup of `executor_id`.
    pub async fn connection_with_tenant(
        &self,
        executor_id: &str,
    ) -> Option<(quinn::Connection, Option<String>)> {
        self.connection_in(executor_id, &PresenceScope::Unscoped).await
    }

    /// Return the hosted tenant bound to the connection the unscoped lookup of
    /// `executor_id` resolves to. `None` denotes a local/development connection
    /// with no hosted tenant, or no single connection.
    pub async fn connection_tenant(&self, executor_id: &str) -> Option<String> {
        self.connection_with_tenant(executor_id).await.and_then(|(_, org_id)| org_id)
    }

    /// The organizations with a live connection under `executor_id` (`None`:
    /// untenanted). The command worker reports a command that waits for its
    /// own organization's connection while another organization's is live.
    pub async fn connection_orgs(&self, executor_id: &str) -> Vec<Option<String>> {
        self.connections.read().await.orgs_of(executor_id)
    }

    /// Durable-Execution-State-and-HA M5 (§4): the live QUIC connections this
    /// gateway currently terminates, each with the tenant its validated SVID
    /// authorizes. The command-dispatch worker uses this as the set of
    /// executors this gateway OWNS — it only claims `commands` rows matching
    /// one of these `(executor_id, org_id)` pairs, so a command for a
    /// disconnected executor stays `queued` (backpressure, never spun on), and
    /// so does another organization's command under the same executor id (an
    /// attested executor id is not unique across organizations). Two
    /// organizations connected under one id are two entries.
    pub async fn owned_executors(&self) -> Vec<OwnedExecutor> {
        self.connections.read().await.bindings()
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

    /// Insert `record` under its own binding, replacing that binding's row.
    async fn insert_row(&self, record: ExecutorRecord) {
        let binding = record.binding();
        self.rows.write().await.insert(&binding, record);
    }

    /// Register a freshly-enrolled **untenanted** executor (local, test and
    /// development paths). Subsequent heartbeats keep its `last_heartbeat`
    /// current.
    ///
    /// Provenance is left [`EnrollmentProvenance::Unknown`], which alerts on
    /// loss. The access point registers through [`Self::register_in_org`].
    pub async fn register(&self, executor_id: &str, vm_id: &str, now: Instant) {
        self.insert_row(ExecutorRecord::new(executor_id, vm_id, now)).await;
    }

    /// Register a freshly-enrolled untenanted executor together with how it
    /// joined the fleet (§2.4.4), so its `Degraded → Lost → Reaped` walk is
    /// alerted on correctly.
    pub async fn register_with_source(
        &self,
        executor_id: &str,
        vm_id: &str,
        source: EnrollmentProvenance,
        now: Instant,
    ) {
        self.insert_row(ExecutorRecord::new(executor_id, vm_id, now).with_source(source))
            .await;
    }

    /// Register a freshly-enrolled executor of `org_id`, the organization its
    /// validated SVID authorizes, together with how it joined the fleet
    /// (§2.4.4). This is what the access point calls: the row is
    /// `(executor_id, org_id)`'s own, so another organization's executor under
    /// the same id keeps its row, its FSM and its heartbeats.
    pub async fn register_in_org(
        &self,
        executor_id: &str,
        org_id: &str,
        vm_id: &str,
        source: EnrollmentProvenance,
        now: Instant,
    ) {
        self.insert_row(
            ExecutorRecord::new(executor_id, vm_id, now).in_org(org_id).with_source(source),
        )
        .await;
    }

    /// Fleet Connect M3: may new work be placed on `executor_id` right now?
    /// The unscoped form of [`Self::accepts_new_placements_in`].
    pub async fn accepts_new_placements(&self, executor_id: &str) -> Option<bool> {
        self.accepts_new_placements_in(executor_id, &PresenceScope::Unscoped).await
    }

    /// Fleet Connect M3: may new work be placed on the executor `scope`
    /// resolves `executor_id` to right now?
    ///
    /// `Some(false)` is a tracked executor that is not `Available`
    /// ([`accepts_new_placements`]); `None` is an executor this registry has no
    /// row for at all, which callers must treat as "no opinion" rather than as
    /// a refusal — most deployments place work on executors that never enter
    /// this registry. In [`PresenceScope::Org`] another organization's
    /// executor under the same id never answers.
    pub async fn accepts_new_placements_in(
        &self,
        executor_id: &str,
        scope: &PresenceScope,
    ) -> Option<bool> {
        let rows = self.rows.read().await;
        rows.resolve_value(executor_id, scope)
            .map(|(_, record)| accepts_new_placements(record.state.presence))
    }

    /// Register a freshly-enrolled untenanted executor together with the
    /// durable lease id it backs, so the periodic checkpoint (M8d) can persist
    /// its minimum durable state. Otherwise identical to
    /// [`register`](Self::register).
    pub async fn register_with_lease(
        &self,
        executor_id: &str,
        vm_id: &str,
        lease_id: &str,
        now: Instant,
    ) {
        self.insert_row(ExecutorRecord::new(executor_id, vm_id, now).with_lease_id(lease_id))
            .await;
    }

    /// Insert one running session belonging to the executor the unscoped
    /// lookup of `executor_id` resolves to.
    pub async fn add_session(&self, executor_id: &str, entry: SessionEntry) {
        let mut rows = self.rows.write().await;
        if let Some(binding) = rows.resolve(executor_id, &PresenceScope::Unscoped) {
            if let Some(record) = rows.get_mut(&binding) {
                record.sessions.insert(entry.session_id.clone(), entry);
            }
        }
    }

    /// Read the current presence + session list the unscoped lookup of
    /// `executor_id` resolves to (see [`PresenceScope::Unscoped`]).
    pub async fn snapshot(&self, executor_id: &str) -> Option<ExecutorRecord> {
        self.snapshot_in(executor_id, &PresenceScope::Unscoped).await
    }

    /// Read the current presence + session list of the executor `scope`
    /// resolves `executor_id` to.
    pub async fn snapshot_in(
        &self,
        executor_id: &str,
        scope: &PresenceScope,
    ) -> Option<ExecutorRecord> {
        let rows = self.rows.read().await;
        rows.resolve_value(executor_id, scope).map(|(_, record)| record.clone())
    }

    /// Every presence row, of every organization: for a reader that
    /// enumerates the fleet rather than looking one executor up (the fleet
    /// balance's aggregator, `crate::fleet_balance`), which then keeps the
    /// rows of the organization it computes for.
    pub async fn records(&self) -> Vec<ExecutorRecord> {
        self.rows.read().await.values().cloned().collect()
    }

    /// Every organization's row under `executor_id`. For a caller that asks
    /// about the physical host behind an id rather than about one
    /// organization's executor (the reconciler's lease liveness).
    pub async fn snapshots_of_executor(&self, executor_id: &str) -> Vec<ExecutorRecord> {
        let rows = self.rows.read().await;
        rows.orgs_of(executor_id)
            .into_iter()
            .filter_map(|org_id| {
                rows.get(&OwnedExecutor {
                    executor_id: executor_id.to_string(),
                    org_id,
                })
                .cloned()
            })
            .collect()
    }

    /// Apply a [`Event::Heartbeat`] for the executor the unscoped lookup of
    /// `executor_id` resolves to.
    ///
    /// Returns the outcome so callers (and tests) can inspect the
    /// state delta. A heartbeat in `Degraded` returns the executor
    /// to `Available` without affecting any session row, per §6.7.1.
    pub async fn record_heartbeat(
        &self,
        executor_id: &str,
        now: Instant,
    ) -> Option<TransitionOutcome> {
        self.record_heartbeat_in(executor_id, &PresenceScope::Unscoped, now).await
    }

    /// Apply a [`Event::Heartbeat`] for the executor `scope` resolves
    /// `executor_id` to.
    pub async fn record_heartbeat_in(
        &self,
        executor_id: &str,
        scope: &PresenceScope,
        now: Instant,
    ) -> Option<TransitionOutcome> {
        let binding = self.rows.read().await.resolve(executor_id, scope)?;
        self.apply_event(&binding, Event::Heartbeat { now }).await
    }

    /// Apply a [`Event::Heartbeat`] to exactly `binding`'s row. The access
    /// point feeds each connection's heartbeats here, so one organization's
    /// heartbeats never keep another organization's same-id executor alive.
    pub async fn record_heartbeat_for(
        &self,
        binding: &OwnedExecutor,
        now: Instant,
    ) -> Option<TransitionOutcome> {
        self.apply_event(binding, Event::Heartbeat { now }).await
    }

    /// Apply a [`Event::ResumeWithSameSvid`] for the executor the unscoped
    /// lookup of `executor_id` resolves to. Used when a `Lost` executor
    /// reconnects within its reattach window with the same SVID — the
    /// presence layer must accept the resume and report `Available` again.
    pub async fn record_resume_with_same_svid(
        &self,
        executor_id: &str,
        now: Instant,
    ) -> Option<TransitionOutcome> {
        let binding = self.rows.read().await.resolve(executor_id, &PresenceScope::Unscoped)?;
        self.apply_event(&binding, Event::ResumeWithSameSvid { now }).await
    }

    /// Apply a [`Event::Tick`] to every registered executor and
    /// return the list of state changes that fired. Callers run
    /// this on a periodic timer (production: every ~500 ms; tests:
    /// every ~25 ms).
    pub async fn tick_all(&self, now: Instant) -> Vec<TransitionOutcome> {
        let bindings = self.rows.read().await.bindings();

        let mut outcomes = Vec::new();
        for binding in bindings {
            if let Some(outcome) = self.apply_event(&binding, Event::Tick { now }).await {
                outcomes.push(outcome);
            }
        }
        outcomes
    }

    /// Whether any executor this registry tracks is still short of `Reaped`:
    /// connected (`Available`, `Degraded`), or `Lost` and inside its reattach
    /// window.
    ///
    /// The per-user daemon started with `--fleet-listen` (the VM-session path)
    /// does not idle out while this holds: its work arrives over the fleet
    /// transport, which no idle timer observes, and an executor inside its
    /// reattach window may still come back to its sessions
    /// (Auto-Daemonization.md §_Activity and idle shutdown_). A live connection
    /// counts even before its row is registered.
    pub async fn has_unreaped_executor(&self) -> bool {
        if !self.connections.read().await.by_executor.is_empty() {
            return true;
        }
        self.rows
            .read()
            .await
            .by_executor
            .values()
            .flat_map(|orgs| orgs.values())
            .any(|record| record.state.presence != ExecutorPresence::Reaped)
    }

    /// Drop the executor row the unscoped lookup of `executor_id` resolves to
    /// — used by tests + by the reap epilogue once `Reaped` actions have been
    /// applied. Production keeps the row briefly so a duplicate Hello during
    /// tear-down gets a clean 409.
    pub async fn forget(&self, executor_id: &str) {
        let mut rows = self.rows.write().await;
        if let Some(binding) = rows.resolve(executor_id, &PresenceScope::Unscoped) {
            rows.remove(&binding);
        }
    }

    /// Drop exactly `binding`'s row. The access point's disconnect epilogue
    /// uses this, so tearing down one organization's connection never drops
    /// another organization's same-id executor.
    pub async fn forget_binding(&self, binding: &OwnedExecutor) {
        self.rows.write().await.remove(binding);
    }

    /// Internal: apply one event to one executor's FSM, emit the
    /// side-effect epilogue, and return the outcome.
    async fn apply_event(
        &self,
        binding: &OwnedExecutor,
        event: Event,
    ) -> Option<TransitionOutcome> {
        // Lock for write — we may both inspect the current state and
        // mutate it. Holding the write lock across `transition`'s pure
        // logic is cheap (no awaits inside).
        let mut rows = self.rows.write().await;
        let record = rows.get_mut(binding)?;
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
        let org_id = record.org_id.clone();
        let source = record.source;

        drop(rows);

        // Fleet Connect M3 / §6.7.1: the transitions are identical for both
        // provenances — this is only about who gets told.
        let operator_alert = raises_operator_alert(source, next.presence);

        // Emit the structured log line for this transition.
        emit_transition_log(
            &exec_id,
            org_id.as_deref(),
            from,
            next.presence,
            next.missed_heartbeats,
            source,
            operator_alert,
        );

        // LR1: Lost → Reaped transition: try to activate the executor
        // before applying RestartPolicy. If activation succeeds and a
        // heartbeat lands within the reattach window, rewrite the
        // state back to Available and cancel the Reap.
        if matches!(from, ExecutorPresence::Lost)
            && matches!(next.presence, ExecutorPresence::Reaped)
            && self.try_activation_before_reap(binding).await
        {
            // Activation succeeded; the executor is back online.
            // The Available state was restored by the activation
            // helper. Skip the rest of the Reaped epilogue and
            // suppress the outcome so callers don't apply
            // RestartPolicy actions.
            return Some(TransitionOutcome {
                executor_id: exec_id,
                org_id,
                from,
                to: ExecutorPresence::Available,
                actions: Vec::new(),
                // The executor came back; nothing to alert about.
                operator_alert: false,
                source,
            });
        }

        let mut actions = Vec::new();
        if matches!(next.presence, ExecutorPresence::Reaped) {
            actions = compute_reap_actions(&sessions);

            // Revoke any active SVIDs the reaped executor still holds.
            // Best-effort: failures are logged but don't block the FSM.
            if let Some(db) = &self.db {
                match revoke_reaped_executor_svids(db, org_id.as_deref(), &vm_id).await {
                    Ok(n) => {
                        info!(
                            component = "executor-presence",
                            executor_id = %exec_id,
                            org_id = org_id.as_deref().unwrap_or("<untenanted>"),
                            vm_id = %vm_id,
                            revoked_count = n,
                            "reaped executor; revoked SVIDs"
                        );
                    }
                    Err(e) => {
                        warn!(
                            component = "executor-presence",
                            executor_id = %exec_id,
                            org_id = org_id.as_deref().unwrap_or("<untenanted>"),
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
            org_id,
            from,
            to: next.presence,
            actions,
            operator_alert,
            source,
        })
    }

    /// LR1: ask the installed activator (if any) to start the named
    /// executor, then poll the registry for up to `cfg.reattach_window`
    /// for a heartbeat to land. Returns `true` if the executor is
    /// `Available`/`Degraded` again by the deadline; `false`
    /// otherwise. On success the registry state is rewritten back to
    /// Available so subsequent ticks don't re-Reap.
    async fn try_activation_before_reap(&self, binding: &OwnedExecutor) -> bool {
        let activator = {
            let guard = self.activator.read().await;
            guard.clone()
        };
        let Some(activator) = activator else {
            return false;
        };
        let executor_id = binding.executor_id.as_str();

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
                rows.get(binding).map(|r| r.state.presence)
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

/// Revoke the SVIDs a reaped executor still holds: only those of the
/// organization its row is bound to, in that organization's signed
/// transaction ([`Database::begin_tenant_tx`]), so reaping one organization's
/// executor never revokes another organization's identity under the same
/// `vm_id`. An untenanted local row revokes the `vm_id`'s identities of the
/// one local fleet.
async fn revoke_reaped_executor_svids(
    db: &Database,
    org_id: Option<&str>,
    vm_id: &str,
) -> ah_local_db::Result<u64> {
    let now_unix = chrono::Utc::now().timestamp();
    match org_id {
        Some(org_id) => {
            let mut tx = db.begin_tenant_tx(org_id).await?;
            let revoked =
                IssuedSvidStore::revoke_by_tenant_and_vm_on(&mut tx, org_id, vm_id, now_unix)
                    .await?;
            tx.commit().await?;
            Ok(revoked)
        }
        None => IssuedSvidStore::new(db.pool()).revoke_by_vm(vm_id, now_unix).await,
    }
}

fn emit_transition_log(
    executor_id: &str,
    org_id: Option<&str>,
    from: ExecutorPresence,
    to: ExecutorPresence,
    missed_heartbeats: u32,
    source: EnrollmentProvenance,
    operator_alert: bool,
) {
    let org_id = org_id.unwrap_or("<untenanted>");
    // Losing an operator-enrolled host is operator-actionable, and warns. Losing
    // an auto-enrolled desktop is a closed laptop lid (§6.7.1) — the transition
    // is identical, the telling is not: it stays at info, carries
    // `operator_alert = false`, and says what the UI says.
    if operator_alert {
        warn!(
            component = "executor-presence",
            executor_id = %executor_id,
            org_id,
            from_state = from.as_str(),
            to_state = to.as_str(),
            missed_heartbeats,
            source = source.as_log_str(),
            operator_alert = true,
            "executor presence transitioned"
        );
        return;
    }
    if matches!(to, ExecutorPresence::Lost | ExecutorPresence::Reaped) {
        info!(
            component = "executor-presence",
            executor_id = %executor_id,
            org_id,
            from_state = from.as_str(),
            to_state = to.as_str(),
            missed_heartbeats,
            source = source.as_log_str(),
            operator_alert = false,
            phrasing = MACHINE_OFFLINE_PHRASING,
            "executor presence transitioned"
        );
        return;
    }
    info!(
        component = "executor-presence",
        executor_id = %executor_id,
        org_id,
        from_state = from.as_str(),
        to_state = to.as_str(),
        missed_heartbeats,
        source = source.as_log_str(),
        operator_alert = false,
        "executor presence transitioned"
    );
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

/// Test seam: one of the registry's tables held write-locked, so a test can
/// stop a reader exactly where it waits for that table and change the table
/// before letting it continue. Dropping it releases the lock.
#[cfg(test)]
pub(crate) struct TableLockForTest<'a, V> {
    table: tokio::sync::RwLockWriteGuard<'a, Bindings<V>>,
}

#[cfg(test)]
impl<V> TableLockForTest<'_, V> {
    /// Drop the entry the unscoped lookup of `executor_id` resolves to, as
    /// [`ExecutorPresenceRegistry::forget`] /
    /// [`ExecutorPresenceRegistry::forget_connection`] would.
    pub(crate) fn forget(&mut self, executor_id: &str) {
        if let Some(binding) = self.table.resolve(executor_id, &PresenceScope::Unscoped) {
            self.table.remove(&binding);
        }
    }
}

#[cfg(test)]
impl ExecutorPresenceRegistry {
    /// Hold the presence-row table write-locked (see [`TableLockForTest`]).
    pub(crate) async fn lock_rows_for_test(&self) -> TableLockForTest<'_, ExecutorRecord> {
        TableLockForTest {
            table: self.rows.write().await,
        }
    }

    /// Hold the connection table write-locked (see [`TableLockForTest`]).
    pub(crate) async fn lock_connections_for_test(
        &self,
    ) -> TableLockForTest<'_, quinn::Connection> {
        TableLockForTest {
            table: self.connections.write().await,
        }
    }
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

    /// The per-user daemon's idle hold for its fleet listener: an executor
    /// holds while it is tracked short of `Reaped` (connected, or lost but
    /// inside its reattach window), and stops holding once it is reaped or
    /// forgotten.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_tracked_executor_holds_until_it_is_reaped() {
        let registry = ExecutorPresenceRegistry::new(cfg_tests());
        assert!(
            !registry.has_unreaped_executor().await,
            "nothing is tracked"
        );

        let start = Instant::now();
        registry.register("exec-hold", "vm-hold", start).await;
        assert!(
            registry.has_unreaped_executor().await,
            "a connected executor holds"
        );

        // Walk it past `lost_after` but not past the reattach window: still held.
        // The state machine moves one state per tick (Available, Degraded,
        // Lost), so tick a few times at the same instant.
        let cfg = cfg_tests();
        let lost_at = start + cfg.lost_after + Duration::from_millis(1);
        for _ in 0..3 {
            registry.tick_all(lost_at).await;
        }
        let lost = registry.snapshot("exec-hold").await.expect("row").state.presence;
        assert_eq!(lost, ExecutorPresence::Lost);
        assert!(
            registry.has_unreaped_executor().await,
            "a lost executor inside its reattach window may still come back"
        );

        // Past the reattach window it is reaped and no longer holds.
        let reap_at = lost_at + cfg.reattach_window + Duration::from_secs(1);
        for _ in 0..3 {
            registry.tick_all(reap_at).await;
        }
        assert!(
            !registry.has_unreaped_executor().await,
            "a reaped executor does not hold the daemon up"
        );

        registry.register("exec-forget", "vm-forget", reap_at).await;
        registry.forget("exec-forget").await;
        assert!(
            !registry.has_unreaped_executor().await,
            "a forgotten one neither"
        );
    }

    /// K2b review (Executor-Enrollment §2.4.4, §3.1.1 D4 and D6): a managed
    /// host bound to a single principal carries that principal as its
    /// `owner_user_id`, like a self-enrolled laptop, but the platform
    /// provisioned it, so its provenance is `operator` (its disappearance
    /// alerts), on the connection path as in the fleet view. A self-enrolled
    /// device stays `auto` and an unowned standard executor `operator`.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_bound_managed_host_is_never_read_as_a_self_enrolled_device() {
        let db = Database::open_in_memory().await.expect("in-memory db");
        let store = IssuedSvidStore::new(db.pool());
        let row = |serial: &str, owner: Option<&str>, managed: bool| ah_local_db::IssuedSvidRow {
            serial_hex: serial.to_string(),
            tenant: "org-k2b".to_string(),
            team_id: None,
            owner_user_id: owner.map(str::to_string),
            project: None,
            vm_id: format!("vm-{serial}"),
            spiffe_id: format!("spiffe://example.test/ah/executor/vm-{serial}"),
            issued_at: 1,
            expires_at: 4_000_000_000,
            revoked_at: None,
            session: None,
            managed: managed.then_some(ah_local_db::ManagedExecutorClass {
                os: ah_local_db::ManagedHostOs::Linux,
                single_principal: true,
            }),
        };
        for (serial, owner, managed, expected) in [
            (
                "bound-managed",
                Some("user-alice"),
                true,
                EnrollmentProvenance::Operator,
            ),
            (
                "self-enrolled",
                Some("user-alice"),
                false,
                EnrollmentProvenance::Auto,
            ),
            ("operator", None, false, EnrollmentProvenance::Operator),
        ] {
            let row = row(serial, owner, managed);
            store.record_issued(&row).await.expect("record the issuance");
            assert_eq!(
                EnrollmentProvenance::from_issuance(&row),
                expected,
                "{serial}"
            );
            assert_eq!(
                resolve_enrollment_provenance(Some(&db), &row.vm_id, serial).await,
                expected,
                "{serial} on the connection path"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn fresh_state_is_available() {
        let now = Instant::now();
        let s = PresenceState::newly_available(now);
        assert_eq!(s.presence, ExecutorPresence::Available);
        assert_eq!(s.last_heartbeat, now);
        assert!(s.entered_lost_at.is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn heartbeat_keeps_available() {
        let now = Instant::now();
        let s = PresenceState::newly_available(now);
        let later = now + Duration::from_millis(50);
        let next = transition(s, Event::Heartbeat { now: later }, &cfg_tests());
        assert_eq!(next.presence, ExecutorPresence::Available);
        assert_eq!(next.last_heartbeat, later);
    }

    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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

    // =========================================================================
    // Registry identity: (executor_id, org_id)
    // =========================================================================

    fn org_a() -> PresenceScope {
        PresenceScope::org("org-a")
    }

    fn org_b() -> PresenceScope {
        PresenceScope::org("org-b")
    }

    /// Hosted-Tenant-Isolation M6 (Batch 11c): two organizations' executors
    /// under one attested instance id, registered on one gateway, are two
    /// independent presence rows. Each has its own FSM and heartbeats, each
    /// is forgotten on its own, and a lookup for one organization never
    /// answers with the other's. When the rows were keyed by the executor id
    /// alone, the second registration replaced the first, org B's heartbeats
    /// kept org A's row alive, and org B's disconnect dropped org A's row.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn two_orgs_under_one_executor_id_keep_independent_presence_rows() {
        let cfg = cfg_tests();
        let registry = ExecutorPresenceRegistry::new(cfg);
        let start = Instant::now();
        registry
            .register_in_org(
                "i-0shared",
                "org-a",
                "i-0shared",
                EnrollmentProvenance::Operator,
                start,
            )
            .await;
        registry
            .register_in_org(
                "i-0shared",
                "org-b",
                "i-0shared",
                EnrollmentProvenance::Auto,
                start,
            )
            .await;

        let presence = |scope: PresenceScope| {
            let registry = &registry;
            async move {
                registry
                    .snapshot_in("i-0shared", &scope)
                    .await
                    .map(|record| (record.org_id, record.source, record.state.presence))
            }
        };
        assert_eq!(
            presence(org_a()).await,
            Some((
                Some("org-a".to_string()),
                EnrollmentProvenance::Operator,
                ExecutorPresence::Available
            )),
            "org A's row survives org B's registration under the same id"
        );
        assert_eq!(
            presence(org_b()).await,
            Some((
                Some("org-b".to_string()),
                EnrollmentProvenance::Auto,
                ExecutorPresence::Available
            ))
        );
        assert_eq!(
            registry.snapshot("i-0shared").await.map(|record| record.org_id),
            None,
            "an unscoped lookup never picks one of two organizations' executors"
        );
        assert_eq!(
            presence(PresenceScope::org("org-c")).await,
            None,
            "a third organization sees neither"
        );

        // Only org B's executor keeps heartbeating. Org A's degrades on its own.
        let later = start + cfg.degraded_after + Duration::from_millis(10);
        registry
            .record_heartbeat_for(&OwnedExecutor::in_org("i-0shared", "org-b"), later)
            .await;
        let outcomes = registry.tick_all(later).await;
        assert_eq!(
            outcomes
                .iter()
                .map(|outcome| (outcome.org_id.clone(), outcome.to))
                .collect::<Vec<_>>(),
            vec![(Some("org-a".to_string()), ExecutorPresence::Degraded)],
            "org B's heartbeat never keeps org A's executor alive"
        );
        assert_eq!(
            registry.accepts_new_placements_in("i-0shared", &org_a()).await,
            Some(false)
        );
        assert_eq!(
            registry.accepts_new_placements_in("i-0shared", &org_b()).await,
            Some(true),
            "org A's degraded executor does not stop placement on org B's"
        );

        // Org B's executor disconnects; org A's row stays.
        registry.forget_binding(&OwnedExecutor::in_org("i-0shared", "org-b")).await;
        assert_eq!(presence(org_b()).await, None);
        assert_eq!(
            presence(org_a()).await.map(|(org, _, presence)| (org, presence)),
            Some((Some("org-a".to_string()), ExecutorPresence::Degraded)),
            "org B's disconnect does not drop org A's executor"
        );
        assert_eq!(
            registry.snapshot("i-0shared").await.map(|record| record.org_id),
            Some(Some("org-a".to_string())),
            "with one organization left, the unscoped lookup answers with it"
        );
    }

    /// An untenanted (local, test or development) binding and tenanted
    /// bindings never coexist under one executor id, and an organization's
    /// lookup falls back to an untenanted binding but never to another
    /// organization's.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_org_lookup_falls_back_to_an_untenanted_binding_only() {
        let registry = ExecutorPresenceRegistry::new(cfg_tests());
        let now = Instant::now();
        registry.register("exec-local", "vm-local", now).await;
        assert_eq!(
            registry.snapshot_in("exec-local", &org_a()).await.map(|record| record.org_id),
            Some(None),
            "an untenanted local row answers any organization's lookup"
        );

        // A tenanted registration replaces the untenanted row.
        registry
            .register_in_org(
                "exec-local",
                "org-a",
                "vm-local",
                EnrollmentProvenance::Unknown,
                now,
            )
            .await;
        assert_eq!(
            registry.snapshot_in("exec-local", &org_a()).await.map(|record| record.org_id),
            Some(Some("org-a".to_string()))
        );
        assert_eq!(
            registry.snapshot_in("exec-local", &org_b()).await.map(|record| record.org_id),
            None,
            "org A's row never answers org B's lookup"
        );

        // An untenanted registration replaces the tenanted rows.
        registry.register("exec-local", "vm-local", now).await;
        assert_eq!(
            registry.snapshots_of_executor("exec-local").await.len(),
            1,
            "one untenanted row, and no tenanted one beside it"
        );
    }
}
