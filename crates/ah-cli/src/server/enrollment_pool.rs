// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M10: per-enrollment QUIC connection pool.
//!
//! Each enrollment row in `enrollments.toml` is owned by exactly one
//! tokio task spawned under the pool's [`tokio::task::JoinSet`]. The
//! task drives one [`ConnectionContext`]: identity-provider load →
//! QUIC connect → `Hello` → heartbeat loop. Failures (disconnect,
//! identity error, panic) are isolated to the affected task and
//! surfaced via the shared [`Status`] map so `ah login status` shows
//! per-enrollment health asymmetrically.
//!
//! ## Connector indirection
//!
//! Production wiring (load SVID from `$STATE/agent-harbor/.../identity.crt`,
//! open `quinn::Endpoint::connect`, parse trust bundle, send `Hello`)
//! is encapsulated behind the [`Connector`] trait. The default
//! production implementation lives in [`production_connector`]; tests
//! inject an in-process connector that already holds a TLS-configured
//! `quinn::Endpoint` so they can exercise the pool's lifecycle without
//! talking to a real access point or SPIRE.
//!
//! ## Hot-reload diffing
//!
//! [`EnrollmentPool::reload`] receives a new [`EnrollmentRegistry`]
//! snapshot and:
//! - tears down tasks whose name no longer appears,
//! - spawns tasks for new names,
//! - leaves unchanged entries' QUIC connections untouched (the
//!   `stable_id()` invariant that
//!   `pool_hot_reload_diff_minimizes_churn` asserts).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use async_trait::async_trait;
use tokio::sync::{Mutex, Notify, RwLock, mpsc};
use tokio::task::{AbortHandle, JoinSet};
use tracing::{info, warn};

use crate::enroll::bootstrap_token::{
    BootstrapTokenIdentity, compatible_org_id, decode_bootstrap_token_identity,
};
use crate::enroll::control_protocol::{
    EnrollmentConnection, EnrollmentStatus, EnrollmentStatusState,
};
use ah_connectivity::control_messages::ControlMessage;
use ah_enroll_config::{EnrollmentEntry, EnrollmentRegistry, EnrollmentState};

/// Per-enrollment runtime telemetry surfaced via `ah login status`
/// and the four M10 integration tests. Cheap to clone (everything
/// is small POD).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnrollmentRuntimeStatus {
    /// Lifecycle state. See [`RuntimeState`].
    pub state: RuntimeState,
    /// Stable QUIC connection id from `quinn::Connection::stable_id()`.
    /// `None` while disconnected or in the connect/backoff loop.
    pub stable_id: Option<usize>,
    /// Last connect attempt result; populated after the first attempt.
    pub last_error: Option<String>,
    /// Server-side heartbeat counter exposed for tests. Incremented
    /// every time the per-enrollment task sends a heartbeat (or, in
    /// the test connector, every time it loops past the heartbeat
    /// stub). Always monotonically increases.
    pub heartbeats: u64,
    /// Number of consecutive failed connect attempts since the last
    /// successful `connect`. Reset to 0 on a successful connection.
    /// M14: surfaced so the reconnect integration test can assert
    /// the `1 s → 2 s → 5 s → 10 s → 30 s → 60 s` schedule from
    /// §6.7.1 is honored.
    pub reconnect_attempts: u32,
    /// Trace of delays the backoff scheduler applied since the last
    /// successful connect. Capped at the schedule length so the
    /// vector never grows unboundedly.
    pub backoff_trace: Vec<Duration>,
    /// Set true when the daemon detected a revoked SVID and decided
    /// to shut down gracefully. The supervisor loop exits as soon as
    /// it sees this flag.
    pub svid_revoked: bool,
    /// Fleet Connect M3: how many times this enrollment has asked the
    /// self-enroll mint for replacement identity material after the
    /// server refused the one it held (§2.4.1 "long absence"). Reset
    /// to 0 only when the access point has actually **accepted** this
    /// identity, so it measures the *current* recovery episode rather
    /// than the enrollment's whole life — and so a failed handshake
    /// between two refusals cannot restart the schedule at zero.
    ///
    /// It is also the rate limiter's counter, and it is carried out
    /// through [`crate::enroll::control_protocol::EnrollmentStatus`]
    /// to `ah login status`, so a user looking at a machine that is
    /// not connecting can tell a re-mint that is being backed off from
    /// one that has not been attempted at all.
    pub remint_attempts: u32,
    /// Fleet Connect M3: re-mints that actually produced a fresh
    /// capability. Monotonic for the life of the task, and likewise
    /// reported by `ah login status`: `attempts` without `succeeded`
    /// is a mint the server keeps refusing.
    pub remints_succeeded: u64,
    /// Login-First-Onboarding M6: when the current connecting episode began
    /// — the loop's start, or the end of its last connection — and `None`
    /// while a connection is up. Reported by `ah login status` as
    /// `connecting_since` (Fleet-Observability.md §4.2).
    pub connecting_since: Option<chrono::DateTime<chrono::Utc>>,
    /// Login-First-Onboarding M6: the number of the connect attempt in
    /// progress, or last made, in the current connecting episode (1 for the
    /// first; 0 before any). Unlike [`Self::reconnect_attempts`] it is not
    /// reset by a successful connect, so a connected row still says which
    /// attempt got it there.
    pub attempt: u32,
}

impl EnrollmentRuntimeStatus {
    /// Record why the last attempt failed. The text often comes from the
    /// hub (a refusal) and may quote the credential it was sent, so it is
    /// scrubbed before it reaches `ah login status` and the daemon's status
    /// (specs/Fleet-Observability.md FOBS-AREQ4); the explanation is kept.
    fn record_error(&mut self, text: impl AsRef<str>) {
        self.last_error = Some(ah_rest_api_contract::redaction::redact_secrets(
            text.as_ref(),
        ));
    }
}

/// Lifecycle state of a per-enrollment task. Maps loosely to
/// Executor-Enrollment.md §6.7.1 (`Available` / `Degraded` / `Lost`)
/// with one M10-specific addition (`Paused`) so the status surface
/// can distinguish "operator stopped this" from "we can't reach the
/// remote".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeState {
    /// Task started but has not yet completed its first connect.
    Connecting,
    /// The connector returned a live QUIC connection for this
    /// enrollment.
    ///
    /// Note what this does **not** claim: the state is published the
    /// moment `connect` returns, which is strictly before
    /// `drive_connection` sends the `Hello`, so a task reporting
    /// `Available` may not yet have been authorized by the access
    /// point — an identity refusal moves it straight to `Lost`. A
    /// caller that needs "the server has answered" must observe the
    /// server, not this field.
    Available,
    /// QUIC connection is up but heartbeats / streams are failing; we
    /// stay in this state during the reconnect backoff.
    Degraded,
    /// We have given up on the current backoff round; will retry on
    /// the next attempt boundary.
    Lost,
    /// Operator paused this enrollment via `ah login pause`.
    Paused,
}

/// Handle held inside the routing table. Tests reach in to read
/// `status` so they can wait for a task to reach `Available`. The
/// `notify_reload` is signalled by [`EnrollmentPool::reload`] so a
/// task can notice config changes that don't require a teardown
/// (M10 ships only teardown-on-config-change, but the wiring is here
/// for M14 / M15 to extend).
pub struct EnrollmentHandle {
    pub entry: EnrollmentEntry,
    pub status: Arc<RwLock<EnrollmentRuntimeStatus>>,
    pub notify_reload: Arc<Notify>,
    /// Fleet Connect M2: the live QUIC connection and the identity its `Hello`
    /// claimed, published by [`drive_connection`] once the `HelloAck` lands and
    /// cleared the moment that connection ends.
    ///
    /// This exists so [`broadcast_goodbye`] can put a real `Goodbye` frame on
    /// the wire at shutdown. Before M2 the connection was private to
    /// `drive_connection` and the "Goodbye" was a log line only, which meant the
    /// server learned an executor was gone by waiting out its heartbeat —
    /// exactly the delay Auto-Daemonization.md §_Automatic fleet enrollment_
    /// step 4 exists to remove.
    pub live: Arc<RwLock<Option<LiveConnection>>>,
    abort: AbortHandle,
    spawned_at: Instant,
}

/// A connected enrollment: the QUIC connection plus the authorization context
/// the `Goodbye` must echo back (the access point validates the tenant on
/// every control message).
#[derive(Clone)]
pub struct LiveConnection {
    pub conn: quinn::Connection,
    pub executor_id: String,
    pub org_id: String,
    pub project_id: Option<String>,
}

/// The shared per-enrollment handles one task owns, created together in
/// [`EnrollmentPool::spawn_task`] and threaded through the task body.
///
/// Bundled rather than passed one by one because the supervisor and the
/// connection driver each need all four, and a seven- or eight-parameter
/// signature is where a mis-ordered `Arc` stops being a compile error.
pub struct TaskChannels {
    /// Runtime telemetry surfaced by `ah login status`.
    pub status: Arc<RwLock<EnrollmentRuntimeStatus>>,
    /// Poked by [`EnrollmentPool::reload`] and [`EnrollmentPool::set_state`].
    pub notify_reload: Arc<Notify>,
    /// LR1 idle-shutdown counters for this enrollment.
    pub activity: Arc<Mutex<EnrollmentActivity>>,
    /// Fleet Connect M2: the live connection the shutdown Goodbye is sent on.
    pub live: Arc<RwLock<Option<LiveConnection>>>,
    /// Executor-Enrollment §6.7.1: buffered terminal `ExecuteAgent` results.
    ///
    /// Owned **per enrollment, not per connection** — that is the entire point.
    /// A reattaching server fetches the result on a *different* QUIC connection
    /// than the one that carried the request, so the store has to outlive the
    /// connection that died.
    pub agent_results: Arc<crate::server::agent_result_retention::AgentResultRetention>,
}

impl EnrollmentHandle {
    /// Time elapsed since the task was first spawned. Used by the
    /// control-socket `status` verb for the `spawned-secs` column.
    pub fn spawned_secs(&self) -> u64 {
        self.spawned_at.elapsed().as_secs()
    }

    /// Currently-observed runtime state. Cheap clone.
    pub async fn current_status(&self) -> EnrollmentRuntimeStatus {
        self.status.read().await.clone()
    }

    /// The live connection, if this enrollment currently has one.
    pub async fn live_connection(&self) -> Option<LiveConnection> {
        self.live.read().await.clone()
    }
}

/// Pluggable connection factory. Production wiring (file/SPIFFE
/// identity provider + real QUIC dial) lives in
/// [`production_connector::ProductionConnector`]; tests inject a
/// lightweight in-process connector that already has a
/// `quinn::Endpoint` configured.
#[async_trait]
pub trait Connector: Send + Sync + 'static {
    /// Attempt one connection for `entry`. Returns the live QUIC
    /// connection (after a successful `Hello`) or an error describing
    /// why the attempt failed. The pool turns errors into a backoff
    /// wait and retries.
    ///
    /// An implementation need not bound itself: the pool abandons a call that
    /// overruns [`PoolConfig::connect_timeout`] and treats it as a failed
    /// attempt. The call is therefore cancelled at an await point, so anything
    /// an implementation persists before the dial (an SVID redeemed from a
    /// bootstrap JWT, say) must be safe to find already there on the retry.
    async fn connect(&self, entry: &EnrollmentEntry) -> Result<quinn::Connection>;

    /// Returns `true` if the most recent connect failure was a
    /// terminal SVID-revoked error. The supervisor uses this to
    /// short-circuit the retry loop and signal a graceful shutdown
    /// rather than spinning forever against a revoked identity. The
    /// default implementation returns `false` (legacy connectors and
    /// the stub never produce revoked errors).
    fn last_error_is_revoked(&self) -> bool {
        false
    }
}

/// Fleet Connect M3: how one enrollment recovers when the server refuses the
/// identity it holds.
///
/// Executor-Enrollment.md §2.4.1 "long absence": the executor was `Reaped`, so
/// §6.7.1 revoked its SVID; the daemon "notices the revocation on reconnect,
/// transparently re-runs the §2.4.2 self-enroll mint, and gets a fresh SVID.
/// Because the mint is keyed by the stable `device_id`, the server binds the new
/// SVID to the **same executor row**."
///
/// It is a trait rather than a direct call into `crate::fleet` for two reasons.
/// The pool is the §2.2 multiplexer and has no business knowing about platform
/// sessions, the login store, or `enrollments.toml`; and the authority to
/// re-mint is **provenance-scoped** — only the per-user daemon may re-mint, and
/// only its own `auto` rows (§2.4.4) — so "can this enrollment re-mint?" is
/// exactly "did whoever built this pool install a recovery?". A pool built with
/// none (the operator-installed `ah server enrollment-agent`, and every existing
/// test fixture) keeps §6.7.1's original behaviour verbatim: mark **that**
/// enrollment terminal and stop its reconnect loop.
#[async_trait]
pub trait RevocationRecovery: Send + Sync + 'static {
    /// Obtain replacement identity material for `entry` and return the row as
    /// it now stands.
    ///
    /// Implementations must leave the enrollment ready to redeem on the next
    /// connect attempt — stale SVID removed, fresh capability staged — and must
    /// persist whatever the registry needs to survive a daemon restart.
    ///
    /// The two failure shapes are [`RemintRefusal`]'s, and the distinction is
    /// the whole of §2.4.5's "fails closed with a diagnostic naming the policy".
    async fn remint(
        &self,
        entry: &EnrollmentEntry,
    ) -> std::result::Result<EnrollmentEntry, RemintRefusal>;
}

/// Why a re-mint did not produce replacement identity material.
///
/// Executor-Enrollment.md §2.4.5 ends with a requirement the backoff alone
/// cannot meet: "a tenant that does not want personal laptops in its fleet at
/// all revokes `executor.self_enroll` org-wide, and the daemon's self-enrollment
/// then **fails closed with a diagnostic naming the policy** — it does not
/// silently fall back to an unauthenticated local-only mode." A daemon that
/// answers an administrator's org-wide decision by retrying forever at the 60 s
/// cap is not failing closed; it is failing loudly and indefinitely, against an
/// endpoint whose answer cannot change until a human changes it.
///
/// So the two are separate answers rather than one error string. Everything a
/// later attempt might fix — offline, a 5xx, a 429, an expired login — is
/// [`RemintRefusal::Transient`] and keeps the existing rate-limited retry.
/// A `403 self_enroll_forbidden` is [`RemintRefusal::PolicyDenied`]: the episode
/// ends, the policy's name is recorded where `ah login status` will read it,
/// and the mint endpoint is left alone. A `409 enrollment_already_active` is
/// [`RemintRefusal::EnrollmentHeld`], terminal for the same reason: the hub
/// answers it for as long as another identity of this device is valid, which
/// no retry changes (Executor-Enrollment.md §2.4.2, "A device whose enrollment
/// is held elsewhere").
#[derive(Debug)]
pub enum RemintRefusal {
    /// A later attempt may succeed. Retried under
    /// [`PoolConfig::remint_backoff`].
    Transient(anyhow::Error),
    /// The tenant withholds the verb. Retrying cannot change the answer, so the
    /// recovery episode stops here.
    PolicyDenied {
        /// The organization policy that withheld `executor.self_enroll`, named
        /// so an administrator can look the thing up rather than guess.
        policy: String,
        /// The server's own words, carried verbatim into the diagnostic.
        detail: String,
    },
    /// The hub holds a live enrollment of this device under `executor_id`
    /// (`409 enrollment_already_active`): another daemon on this host has it,
    /// or this daemon lost the identity files. Retrying cannot change the
    /// answer until that daemon stops or an org owner revokes the executor, so
    /// the episode stops and the remedy is recorded.
    EnrollmentHeld {
        /// The executor the hub says holds this device's enrollment.
        executor_id: String,
    },
}

/// The sentence a recorded [`RemintRefusal::PolicyDenied`] starts with.
///
/// `ah server remote-tasks status` has to tell "the tenant withholds this verb"
/// apart from "the network was down" while reading a row that only carries the
/// rendered string. A shared constant is what keeps the writer and the reader
/// from drifting into two different sentences.
pub const POLICY_DENIED_MARKER: &str = "self-enrollment is withheld by organization policy";

/// The sentence a recorded [`RemintRefusal::EnrollmentHeld`] starts with.
pub const ENROLLMENT_HELD_MARKER: &str = "this device's enrollment is held by executor";

impl std::fmt::Display for RemintRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Transient(err) => write!(f, "{err:#}"),
            Self::PolicyDenied { policy, detail } => {
                write!(f, "{POLICY_DENIED_MARKER} `{policy}`: {detail}")
            }
            Self::EnrollmentHeld { executor_id } => write!(
                f,
                "{ENROLLMENT_HELD_MARKER} `{executor_id}`: another daemon on this host or a lost \
                 identity holds it. Stop that daemon, or have an org owner revoke \
                 `{executor_id}`; `ah login`, `ah enroll` or a daemon restart then tries again"
            ),
        }
    }
}

impl std::error::Error for RemintRefusal {}

impl From<anyhow::Error> for RemintRefusal {
    /// Anything an implementation reports with `?` is transient unless it says
    /// otherwise — the safe default, because treating an unclassified failure as
    /// terminal would strand a machine over a blip.
    fn from(err: anyhow::Error) -> Self {
        Self::Transient(err)
    }
}

/// Backoff schedule used by the per-enrollment task between reconnect
/// attempts.
///
/// Production uses the explicit step list from
/// `Executor-Enrollment.md §6.7.1`: 1 s, 2 s, 5 s, 10 s, 30 s, 60 s
/// (capped). Tests scale this down to a few milliseconds via
/// [`BackoffPolicy::tight_for_tests`].
///
/// The schedule is an explicit `Vec<Duration>` rather than the M10
/// exponential `(initial, max, factor)` triple because §6.7.1 prescribes
/// a non-geometric series — 5 s after the 2 s step, not 4 s.
#[derive(Debug, Clone)]
pub struct BackoffPolicy {
    /// Ordered list of sleep durations between reconnect attempts.
    /// Index `i` is the wait BEFORE attempt `i+1` (so `schedule[0]` is
    /// the wait after the first failed attempt).
    pub schedule: Vec<Duration>,
    /// Wait applied to every attempt after the schedule is exhausted.
    pub cap: Duration,
}

impl BackoffPolicy {
    /// Production schedule from §6.7.1: 1 s, 2 s, 5 s, 10 s, 30 s, 60 s
    /// (capped).
    pub fn production() -> Self {
        Self {
            schedule: vec![
                Duration::from_secs(1),
                Duration::from_secs(2),
                Duration::from_secs(5),
                Duration::from_secs(10),
                Duration::from_secs(30),
                Duration::from_secs(60),
            ],
            cap: Duration::from_secs(60),
        }
    }

    /// Aggressive backoff for integration tests so a `Degraded` →
    /// `Lost` cycle completes inside the test's deadline. Same shape
    /// as the production schedule (six steps) so the M14 reconnect
    /// test can assert "we saw all six steps" with the tiny millisecond
    /// values used here.
    pub fn tight_for_tests() -> Self {
        Self {
            schedule: vec![
                Duration::from_millis(10),
                Duration::from_millis(20),
                Duration::from_millis(50),
                Duration::from_millis(100),
                Duration::from_millis(150),
                Duration::from_millis(200),
            ],
            cap: Duration::from_millis(200),
        }
    }

    /// Sleep duration to apply BEFORE attempt #`attempt_index`
    /// (1-indexed: caller passes `1` after the first failure).
    pub fn delay_for_attempt(&self, attempt_index: usize) -> Duration {
        if attempt_index == 0 {
            return Duration::from_secs(0);
        }
        self.schedule.get(attempt_index - 1).copied().unwrap_or(self.cap)
    }

    /// **Full-jitter reconnect delay (Durable-Execution-State-and-HA M5 §4
    /// "Transport + drain requirements").** The base schedule (1,2,5,10,30,60s)
    /// is multiplied by a uniform random factor in `[0.5, 1.5)` so a gateway
    /// loss does NOT become a thundering herd: thousands of executors that all
    /// detected the loss at once spread their reconnects across the band instead
    /// of synchronising on the exact schedule values. Returns `0` for
    /// `attempt_index == 0`. The randomness is drawn from the OS RNG via
    /// `rand_core::OsRng` so it is independent per executor process.
    pub fn delay_for_attempt_jittered(&self, attempt_index: usize) -> Duration {
        let base = self.delay_for_attempt(attempt_index);
        if base.is_zero() {
            return base;
        }
        // Uniform factor in [0.5, 1.5).
        let factor = 0.5 + jitter_unit();
        Duration::from_secs_f64(base.as_secs_f64() * factor)
    }

    /// First entry in the schedule. Used by callers that want the
    /// initial wait without computing an index.
    pub fn first(&self) -> Duration {
        self.schedule.first().copied().unwrap_or(self.cap)
    }
}

/// A uniform random f64 in `[0.0, 1.0)` drawn from the OS RNG (used for the
/// full-jitter reconnect band). Falls back to `0.5` if the OS RNG is somehow
/// unavailable, so a jittered delay is always within the band.
fn jitter_unit() -> f64 {
    use rand_core::RngCore;
    let mut bytes = [0u8; 8];
    if rand_core::OsRng.try_fill_bytes(&mut bytes).is_err() {
        return 0.5;
    }
    let v = u64::from_le_bytes(bytes);
    // Map the top 53 bits to [0,1) for a clean f64 mantissa.
    (v >> 11) as f64 / (1u64 << 53) as f64
}

/// Heartbeat interval applied by the per-enrollment task. Production
/// uses 5 s; tests dial it down to make heartbeat-counter assertions
/// fast.
#[derive(Debug, Clone, Copy)]
pub struct HeartbeatPolicy {
    pub interval: Duration,
}

impl HeartbeatPolicy {
    pub const fn production() -> Self {
        Self {
            interval: Duration::from_secs(5),
        }
    }

    pub const fn tight_for_tests() -> Self {
        Self {
            interval: Duration::from_millis(25),
        }
    }
}

/// Configuration knobs the pool plumbs into every per-enrollment task.
#[derive(Clone)]
pub struct PoolConfig {
    pub connector: Arc<dyn Connector>,
    pub backoff: BackoffPolicy,
    pub heartbeat: HeartbeatPolicy,
    /// Fleet Connect M3: how this pool's enrollments recover from a
    /// server-side revocation. `None` — the default, and what the
    /// operator-installed enrollment daemon uses — keeps §6.7.1's original
    /// behaviour: the affected enrollment goes terminal and its siblings are
    /// untouched. See [`RevocationRecovery`].
    pub remint: Option<Arc<dyn RevocationRecovery>>,
    /// Fleet Connect M3: the rate limit on [`PoolConfig::remint`].
    ///
    /// Deliberately the same [`BackoffPolicy`] shape as the reconnect schedule
    /// rather than a second bespoke knob — the question is identical ("how long
    /// before the next attempt at something that just failed?") and one type
    /// means one place for the schedule, the cap and the jitter to be right.
    /// The **first** re-mint of an episode is not delayed: a laptop waking up
    /// after its identity was reaped should rejoin the fleet immediately. It is
    /// the *repeat* that is throttled, which is what keeps a persistently
    /// revoked device from hammering the mint endpoint.
    pub remint_backoff: BackoffPolicy,
    /// Account Limits AL17: report this host's limit observations to each
    /// enrollment's server while it is connected ([`AccountLimitsReporting`]).
    /// `None` (the default) reports nothing.
    pub account_limits: Option<AccountLimitsReporting>,
    /// How long a connection must stay up before the next outage's reconnect
    /// schedule starts over at its first step. A connection that ends sooner
    /// counts as part of the same outage and the schedule keeps climbing, so a
    /// hub that accepts every handshake and drops it again is retried every
    /// 60 s, not every second. Production uses the schedule's cap
    /// ([`DEFAULT_STABLE_CONNECTION`]).
    pub stable_connection: Duration,
    /// How long one [`Connector::connect`] may take before the supervisor
    /// abandons it and backs off ([`DEFAULT_CONNECT_TIMEOUT`]).
    ///
    /// Without this the dial is only as bounded as the connector it was given,
    /// and an unanswered QUIC handshake is not bounded at all: TLS 1.3 has no
    /// deadline of its own, so a server that receives the client's packets and
    /// never replies leaves the dial pending for as long as it is polled. The
    /// §6.7.1 reconnect schedule lives *after* that await, so a dial that
    /// never returns is not retried, is never reported as an error, and leaves
    /// the enrollment `Connecting` for good — observed on the M13 two-machine
    /// gate, where host B sat on `attempt=1` for 180 s. The supervisor owes its
    /// own loop that liveness and does not delegate it to the connector.
    pub connect_timeout: Duration,
}

/// A connection that lived this long is a healthy one: the §6.7.1 schedule
/// starts over after it.
pub const DEFAULT_STABLE_CONNECTION: Duration = Duration::from_secs(60);

/// How long one dial may take (see [`PoolConfig::connect_timeout`]).
///
/// 30 s, which is what `ah enroll --connect-timeout` has always defaulted to
/// for the same operation (`crate::agent::enroll`), so the two paths abandon
/// an unanswered handshake at the same point. It is comfortably under the
/// reconnect schedule's 60 s cap, so the retry cadence stays the schedule's
/// and not the timeout's, and comfortably over a real dial: loading the
/// identity, resolving the address and a WAN handshake take well under a
/// second (the `Hello` round trip comes after the dial, outside this bound).
/// The handshake itself is bounded separately, and the production pools
/// widen this bound to cover a longer configured handshake bound
/// (`production_connector::connect_timeout_covering`).
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

impl PoolConfig {
    pub fn new(connector: Arc<dyn Connector>) -> Self {
        Self {
            connector,
            backoff: BackoffPolicy::production(),
            heartbeat: HeartbeatPolicy::production(),
            remint: None,
            remint_backoff: BackoffPolicy::production(),
            account_limits: None,
            stable_connection: DEFAULT_STABLE_CONNECTION,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
        }
    }

    /// Override how long a connection must live before the reconnect schedule
    /// restarts (see [`PoolConfig::stable_connection`]).
    pub fn with_stable_connection(mut self, stable_connection: Duration) -> Self {
        self.stable_connection = stable_connection;
        self
    }

    pub fn with_backoff(mut self, backoff: BackoffPolicy) -> Self {
        self.backoff = backoff;
        self
    }

    pub fn with_heartbeat(mut self, heartbeat: HeartbeatPolicy) -> Self {
        self.heartbeat = heartbeat;
        self
    }

    /// Install the §2.4.1 revocation recovery for every enrollment in this pool.
    pub fn with_revocation_recovery(mut self, remint: Arc<dyn RevocationRecovery>) -> Self {
        self.remint = Some(remint);
        self
    }

    /// Report the limit observations `reporting` names over every
    /// enrollment's connection (Account Limits AL17).
    pub fn with_account_limits_reporting(mut self, reporting: AccountLimitsReporting) -> Self {
        self.account_limits = Some(reporting);
        self
    }

    /// Override the rate limit applied to [`PoolConfig::remint`].
    pub fn with_remint_backoff(mut self, remint_backoff: BackoffPolicy) -> Self {
        self.remint_backoff = remint_backoff;
        self
    }

    /// Override how long one dial may take before it is abandoned (see
    /// [`PoolConfig::connect_timeout`]).
    pub fn with_connect_timeout(mut self, connect_timeout: Duration) -> Self {
        self.connect_timeout = connect_timeout;
        self
    }
}

/// Type alias for the routing table the IPC router consults. Wrapped
/// in `Arc<RwLock<…>>` so [`EnrollmentPool::reload`] can swap entries
/// atomically while clients are mid-lookup.
pub type SharedHandleMap = Arc<RwLock<HashMap<String, Arc<EnrollmentHandle>>>>;

// =============================================================================
// LR1: per-enrollment activity tracking + idle-shutdown ticker
// =============================================================================

/// Per-enrollment activity counters surfaced by the LR1 idle-shutdown
/// trigger. Each counter is a "currently in-flight" gauge; transient
/// work (e.g. a pull-RPC start) bumps the counter, the corresponding
/// completion drops it. The pool considers an enrollment "active"
/// while ANY counter is non-zero OR `last_activity` is recent.
#[derive(Debug, Default)]
pub struct EnrollmentActivity {
    /// Number of open sessions multiplexed over this enrollment. Bumped
    /// when a session-launch dispatch begins; decremented on session
    /// teardown.
    pub open_sessions: u32,
    /// Number of in-flight AHR recording streams (uni QUIC streams
    /// carrying ahr events). Bumped at stream-open, decremented on
    /// stream-end.
    pub in_flight_recordings: u32,
    /// Number of outstanding pull-RPC requests for which the executor
    /// has not yet sent a response. Bumped on RPC dispatch, decremented
    /// on response or transport error.
    pub pending_pull_rpcs: u32,
    /// Last time any of the above counters transitioned from 0 → N,
    /// any heartbeat round-trip completed, or any session/recording
    /// counted as activity. Used as a quiescence proxy when the
    /// counters are all zero — see [`EnrollmentActivity::is_quiet`].
    pub last_activity: Option<Instant>,
}

impl EnrollmentActivity {
    /// Quiet iff every in-flight counter is zero AND no activity has
    /// been recorded inside the window. `last_activity = None` is
    /// treated as "never had any traffic" — the caller (the pool's
    /// `all_enrollments_idle`) compares against the pool start-time
    /// to decide whether the bootstrap window has elapsed.
    fn is_quiet(&self, now: Instant, idle_window: Duration, fallback_start: Instant) -> bool {
        if self.open_sessions != 0 || self.in_flight_recordings != 0 || self.pending_pull_rpcs != 0
        {
            return false;
        }
        let baseline = self.last_activity.unwrap_or(fallback_start);
        now.saturating_duration_since(baseline) >= idle_window
    }

    fn touch(&mut self, now: Instant) {
        self.last_activity = Some(now);
    }

    /// Mark one pull-RPC request as in flight. The idle-shutdown ticker
    /// treats any non-zero pending count as active executor work.
    pub fn begin_pull_rpc(&mut self, now: Instant) {
        self.pending_pull_rpcs = self.pending_pull_rpcs.saturating_add(1);
        self.touch(now);
    }

    /// Mark one pull-RPC request as complete and refresh activity so
    /// the idle window starts after the request fully drains.
    pub fn finish_pull_rpc(&mut self, now: Instant) {
        self.pending_pull_rpcs = self.pending_pull_rpcs.saturating_sub(1);
        self.touch(now);
    }
}

/// Idle-shutdown configuration. Production defaults follow the
/// architecture spec (5 min window, 30 s poll); LR1 tests override
/// via [`IdlePolicy::with_window`] / [`IdlePolicy::with_poll`].
#[derive(Debug, Clone, Copy)]
pub struct IdlePolicy {
    /// Time without activity before the pool considers itself idle.
    /// `None` means "never": the ticker is disabled and the daemon
    /// stays up forever.
    pub window: Option<Duration>,
    /// How often the ticker re-checks the idle state.
    pub poll: Duration,
}

impl IdlePolicy {
    pub const fn production() -> Self {
        Self {
            window: Some(Duration::from_secs(5 * 60)),
            poll: Duration::from_secs(30),
        }
    }

    pub const fn disabled() -> Self {
        Self {
            window: None,
            poll: Duration::from_secs(30),
        }
    }

    pub fn with_window(mut self, window: Duration) -> Self {
        self.window = Some(window);
        self
    }

    pub fn with_poll(mut self, poll: Duration) -> Self {
        self.poll = poll;
        self
    }
}

impl Default for IdlePolicy {
    fn default() -> Self {
        Self::production()
    }
}

/// Shared activity map: one entry per enrollment, keyed by name.
/// Cloned cheaply by the dispatch path so a single
/// `Arc<EnrollmentActivity>` per enrollment is reachable from every
/// site that bumps/decrements a counter.
pub type SharedActivityMap = Arc<RwLock<HashMap<String, Arc<Mutex<EnrollmentActivity>>>>>;

/// Owner of the per-enrollment task tree.
///
/// The pool holds:
/// - the [`JoinSet`] that owns every task (so panics are caught and
///   logged, not propagated),
/// - the shared [`SharedHandleMap`] consulted by the IPC router for
///   `X-AH-Enrollment: <name>` dispatch,
/// - the current `default` enrollment name from `enrollments.toml`
///   so the router can fall back when no header is present.
pub struct EnrollmentPool {
    config: PoolConfig,
    handles: SharedHandleMap,
    default: Arc<RwLock<Option<String>>>,
    join_set: Mutex<JoinSet<TaskOutcome>>,
    /// LR1: per-enrollment activity counters consulted by the idle-
    /// shutdown ticker. Cloned cheaply for read/write by the dispatch
    /// path and the heartbeat loop.
    activity: SharedActivityMap,
    /// LR1: idle-shutdown policy. `window = None` disables the ticker;
    /// the ticker is spawned by [`EnrollmentPool::spawn_idle_ticker`].
    idle_policy: RwLock<IdlePolicy>,
    /// LR1: pool start-time, used as the "no activity ever" baseline
    /// when the pool has zero enrollments.
    started_at: Instant,
}

/// Per-task exit summary surfaced by the join set. The supervisor logs
/// it for forensics; the routing layer doesn't depend on it.
#[derive(Debug)]
pub struct TaskOutcome {
    pub name: String,
    pub reason: String,
}

impl EnrollmentPool {
    pub fn new(config: PoolConfig) -> Self {
        Self {
            config,
            handles: Arc::new(RwLock::new(HashMap::new())),
            default: Arc::new(RwLock::new(None)),
            join_set: Mutex::new(JoinSet::new()),
            activity: Arc::new(RwLock::new(HashMap::new())),
            idle_policy: RwLock::new(IdlePolicy::production()),
            started_at: Instant::now(),
        }
    }

    /// Cheap clone of the per-enrollment activity map. The dispatch
    /// path bumps/decrements counters through this handle.
    pub fn activity(&self) -> SharedActivityMap {
        self.activity.clone()
    }

    /// LR1: replace the idle-shutdown policy. The next ticker tick
    /// picks up the new window.
    pub async fn set_idle_policy(&self, policy: IdlePolicy) {
        *self.idle_policy.write().await = policy;
    }

    pub async fn current_idle_policy(&self) -> IdlePolicy {
        *self.idle_policy.read().await
    }

    /// LR1: return `true` when every enrollment's [`EnrollmentActivity`]
    /// has been quiet for at least `window`. Pool-level helper consumed
    /// by the idle-shutdown ticker and by the integration tests.
    ///
    /// An empty pool (zero enrollments) is treated as idle once the
    /// `started_at` watermark is older than `window`: that handles the
    /// LR1 test case where the daemon boots without any
    /// `enrollments.toml` entries, sits idle, and is expected to
    /// self-terminate after the configured window.
    pub async fn all_enrollments_idle(&self, window: Duration) -> bool {
        let activity_map = self.activity.read().await.clone();
        let now = Instant::now();
        if activity_map.is_empty() {
            return now.saturating_duration_since(self.started_at) >= window;
        }
        for entry in activity_map.values() {
            let act = entry.lock().await;
            if !act.is_quiet(now, window, self.started_at) {
                return false;
            }
        }
        true
    }

    /// LR1: mark `name` as having seen activity at `now`. Public so
    /// the IPC router / dispatch path can flag traffic without going
    /// through the activity map directly.
    pub async fn touch_activity(&self, name: &str) {
        let entry = {
            let map = self.activity.read().await;
            map.get(name).cloned()
        };
        if let Some(entry) = entry {
            entry.lock().await.touch(Instant::now());
        }
    }

    /// Cheap clone of the routing table for the IPC router.
    pub fn handles(&self) -> SharedHandleMap {
        self.handles.clone()
    }

    /// Cheap clone of the default-name slot for the IPC router.
    pub fn default_slot(&self) -> Arc<RwLock<Option<String>>> {
        self.default.clone()
    }

    /// Spawn every entry in `registry` for the first time. Idempotent:
    /// callers that want to refresh an already-running pool should use
    /// [`EnrollmentPool::reload`] instead.
    pub async fn start(&self, registry: &EnrollmentRegistry) {
        for entry in &registry.enrollments {
            self.spawn_task(entry.clone()).await;
        }
        *self.default.write().await = registry.default.clone();
    }

    /// Diff `new_registry` against the running task set; return the
    /// (added, removed, updated) tuple. Unchanged entries' QUIC
    /// connections are explicitly *not* touched — they keep their
    /// `stable_id` per the `pool_hot_reload_diff_minimizes_churn`
    /// invariant.
    pub async fn reload(
        &self,
        new_registry: &EnrollmentRegistry,
    ) -> (Vec<String>, Vec<String>, Vec<String>) {
        let mut added = Vec::new();
        let mut removed = Vec::new();
        let mut updated = Vec::new();

        let new_by_name: HashMap<String, EnrollmentEntry> =
            new_registry.enrollments.iter().map(|e| (e.name.clone(), e.clone())).collect();

        // Snapshot current names without holding the write lock.
        let current_names: Vec<String> = {
            let map = self.handles.read().await;
            map.keys().cloned().collect()
        };

        // Drop tasks that disappeared.
        for name in &current_names {
            if !new_by_name.contains_key(name) {
                self.tear_down(name).await;
                removed.push(name.clone());
            }
        }

        // Add or update.
        for (name, new_entry) in &new_by_name {
            let existing = {
                let map = self.handles.read().await;
                map.get(name).cloned()
            };

            match existing {
                Some(handle) => {
                    // Only the fields that affect the wire connection
                    // count as "changed enough to respawn". The
                    // `state` (active/paused) toggle is handled
                    // separately via [`set_state`].
                    let connection_relevant_changed = handle.entry.remote_server
                        != new_entry.remote_server
                        || handle.entry.fleet_url != new_entry.fleet_url
                        || handle.entry.identity_provider != new_entry.identity_provider
                        || handle.entry.identity_cert != new_entry.identity_cert
                        || handle.entry.identity_key != new_entry.identity_key
                        || handle.entry.identity_spiffe_socket != new_entry.identity_spiffe_socket;
                    if connection_relevant_changed {
                        self.tear_down(name).await;
                        self.spawn_task(new_entry.clone()).await;
                        updated.push(name.clone());
                    } else if handle.entry.state != new_entry.state {
                        // State flip without identity churn: ping the
                        // task so it can self-pause. M10 implements
                        // pause/resume by tearing down and respawning;
                        // M14 will refine this to a no-respawn
                        // signal. For now we mirror the M9 behaviour
                        // (no respawn) and let `set_state` handle the
                        // visible status flip.
                        handle.notify_reload.notify_one();
                        updated.push(name.clone());
                    }
                }
                None => {
                    self.spawn_task(new_entry.clone()).await;
                    added.push(name.clone());
                }
            }
        }

        *self.default.write().await = new_registry.default.clone();

        (added, removed, updated)
    }

    /// Flip a single entry's lifecycle state (pause/resume) without
    /// touching its QUIC connection. M10 surfaces this in the
    /// `RuntimeState::Paused` arm; full respawn-on-resume lands in M14.
    pub async fn set_state(&self, name: &str, state: EnrollmentState) -> Option<()> {
        let handle = self.handles.read().await.get(name).cloned()?;
        let mut status = handle.status.write().await;
        status.state = match state {
            EnrollmentState::Paused => RuntimeState::Paused,
            EnrollmentState::Active => RuntimeState::Connecting,
        };
        // A paused loop is not connecting; resuming starts a fresh episode.
        if matches!(state, EnrollmentState::Paused) {
            status.connecting_since = None;
        }
        handle.notify_reload.notify_one();
        Some(())
    }

    /// Snapshot of every (name → handle) entry, intended for the
    /// control-socket `status` response.
    pub async fn list(&self) -> Vec<(String, Arc<EnrollmentHandle>)> {
        let map = self.handles.read().await;
        let mut out: Vec<_> = map.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// One status row per enrollment this pool runs, as the control-socket
    /// `status` verb (`ah server enrollment-agent`) and the per-user daemon's
    /// `GetFleetEnrollments` RPC both answer it (`ah login status`,
    /// Fleet-Observability.md §4.2).
    ///
    /// The runtime [`RuntimeState`] is squashed into the M9 `Active|Paused`
    /// `state` older clients decode, and reported in full as `connection`.
    pub async fn snapshot_status(&self) -> Vec<EnrollmentStatus> {
        let default = self.current_default().await;
        let entries = self.list().await;
        let now = chrono::Utc::now();
        let mut out = Vec::with_capacity(entries.len());
        for (name, handle) in entries {
            let status = handle.current_status().await;
            let not_after = crate::enroll::identity_not_after(&handle.entry);
            out.push(EnrollmentStatus {
                name: name.clone(),
                remote_server: handle.entry.remote_server.clone(),
                state: match status.state {
                    RuntimeState::Paused => EnrollmentStatusState::Paused,
                    _ => EnrollmentStatusState::Active,
                },
                spawned_secs: handle.spawned_secs(),
                is_default: default.as_deref() == Some(name.as_str()),
                last_error: status.last_error,
                // §2.4.4: the row's provenance travels with its status so the
                // CLI can distinguish daemon-owned rows from operator rows.
                source: handle.entry.source,
                // Fleet Connect M3: re-mint activity travels with the status for
                // the same reason the error does — it is the difference between
                // "not connected and doing something about it" and "not
                // connected and not".
                remint_attempts: status.remint_attempts,
                remints_succeeded: status.remints_succeeded,
                connection: Some(match status.state {
                    RuntimeState::Connecting => EnrollmentConnection::Connecting,
                    RuntimeState::Available => EnrollmentConnection::Connected,
                    RuntimeState::Degraded => EnrollmentConnection::Degraded,
                    RuntimeState::Lost => EnrollmentConnection::Lost,
                    RuntimeState::Paused => EnrollmentConnection::Paused,
                }),
                dialed_address: Some(crate::enroll::dialed_address(&handle.entry)),
                connecting_since: status
                    .connecting_since
                    .map(|since| since.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)),
                attempt: status.attempt,
                not_after: not_after
                    .map(|at| at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)),
                expired: not_after.map(|at| at <= now),
            });
        }
        out
    }

    /// Whether any enrollment in this pool keeps the per-user daemon up past
    /// its idle timer (Auto-Daemonization.md §_Activity and idle shutdown_):
    /// its connection loop is still running and it is not paused. A loop that
    /// has ended for good (an identity refused with no recovery, a self-enroll
    /// withheld by policy) leaves its handle in the map with its last state,
    /// so the state alone cannot answer this; whether the task has finished
    /// can.
    pub async fn has_active_enrollment(&self) -> bool {
        for (_, handle) in self.list().await {
            if handle.abort.is_finished() {
                continue;
            }
            if handle.current_status().await.state != RuntimeState::Paused {
                return true;
            }
        }
        false
    }

    /// Current default enrollment name. The IPC router consults this
    /// when an incoming record has no `X-AH-Enrollment` header.
    pub async fn current_default(&self) -> Option<String> {
        self.default.read().await.clone()
    }

    /// Drain the join set and shut down every task. Best-effort —
    /// caller is responsible for awaiting any per-task finalisation.
    pub async fn shutdown(&self) {
        let names: Vec<String> = self.handles.read().await.keys().cloned().collect();
        for name in names {
            self.tear_down(&name).await;
        }
    }

    async fn spawn_task(&self, entry: EnrollmentEntry) {
        let status = Arc::new(RwLock::new(EnrollmentRuntimeStatus {
            state: RuntimeState::Connecting,
            stable_id: None,
            last_error: None,
            heartbeats: 0,
            reconnect_attempts: 0,
            backoff_trace: Vec::new(),
            svid_revoked: false,
            remint_attempts: 0,
            remints_succeeded: 0,
            connecting_since: Some(chrono::Utc::now()),
            attempt: 0,
        }));
        let notify_reload = Arc::new(Notify::new());

        // LR1: ensure an EnrollmentActivity entry exists for this name
        // before any dispatch site can look it up. New rows start with
        // zero counters and no `last_activity`, which means the very
        // first idle window after startup counts the enrollment as
        // quiet only after the window elapses with no traffic.
        let activity_entry = Arc::new(Mutex::new(EnrollmentActivity::default()));
        self.activity.write().await.insert(entry.name.clone(), activity_entry.clone());

        let live: Arc<RwLock<Option<LiveConnection>>> = Arc::new(RwLock::new(None));

        let task_status = status.clone();
        let task_entry = entry.clone();
        let task_config = self.config.clone();
        let task_name = entry.name.clone();
        // Executor-Enrollment §6.7.1: one retention store per enrollment, created
        // here so it survives every reconnect this task performs. Its LR1
        // activity reservation keeps the idle-shutdown ticker from stopping the
        // daemon while an agent works on a dead connection, or while a finished
        // result is waiting for the server to reattach and collect it.
        let agent_results = Arc::new(
            crate::server::agent_result_retention::AgentResultRetention::new(
                crate::server::agent_result_retention::RetentionPolicy::production(),
            )
            .with_activity(activity_entry.clone()),
        );

        let task_channels = TaskChannels {
            status: status.clone(),
            notify_reload: notify_reload.clone(),
            activity: activity_entry.clone(),
            live: live.clone(),
            agent_results,
        };

        let mut join_set = self.join_set.lock().await;
        let abort = join_set.spawn(async move {
            // Catch panics here so a bad provider doesn't crash the
            // whole daemon. `JoinSet` itself surfaces panics as
            // `JoinError::is_panic`, but driving an explicit
            // `AssertUnwindSafe` boundary lets us log a clean exit
            // reason and lets the supervisor restart cleanly.
            use futures_util::FutureExt;
            let task_name_inner = task_name.clone();
            let inner =
                run_enrollment_task(task_name.clone(), task_entry, task_channels, task_config);
            let result = std::panic::AssertUnwindSafe(inner).catch_unwind().await;
            let reason = match result {
                Ok(()) => "exited normally".to_string(),
                Err(panic) => {
                    let msg = panic
                        .downcast_ref::<&'static str>()
                        .map(|s| (*s).to_string())
                        .or_else(|| panic.downcast_ref::<String>().cloned())
                        .unwrap_or_else(|| "unknown panic".to_string());
                    warn!(
                        component = "ah-enrollment-pool",
                        enrollment = %task_name_inner,
                        panic = %msg,
                        "per-enrollment task panicked; siblings unaffected"
                    );
                    let mut s = task_status.write().await;
                    s.state = RuntimeState::Lost;
                    s.record_error(format!("panic: {msg}"));
                    drop(s);
                    format!("panic: {msg}")
                }
            };
            TaskOutcome {
                name: task_name,
                reason,
            }
        });

        let handle = Arc::new(EnrollmentHandle {
            entry,
            status,
            notify_reload,
            live,
            abort,
            spawned_at: Instant::now(),
        });

        self.handles.write().await.insert(handle.entry.name.clone(), handle);
    }

    async fn tear_down(&self, name: &str) {
        let removed = self.handles.write().await.remove(name);
        if let Some(handle) = removed {
            handle.abort.abort();
        }
        // LR1: drop the activity row so an idle-shutdown check after a
        // teardown doesn't trip on a stale 0-counter entry that would
        // otherwise (correctly) report quiet.
        self.activity.write().await.remove(name);
    }
}

/// What ended one pass through the connect/serve cycle.
///
/// Fleet Connect M3 exists because these two were previously indistinguishable:
/// a refused identity came back from `drive_connection` as "the connection
/// ended", and the supervisor answered it with the §6.7.1 reconnect schedule —
/// an endless loop against material the server had already decided it would
/// never accept again.
#[derive(Debug, PartialEq, Eq)]
enum ConnectionOutcome {
    /// The access point **accepted** this enrollment's identity and the
    /// connection later ended for a reason a reconnect can fix. Reaching this
    /// state is the proof that any revocation episode in progress is over.
    Disconnected,
    /// The `Hello`/`HelloAck` exchange failed without the access point saying
    /// anything about the SVID's liveness — a stream error, or a rejection that
    /// a re-mint cannot fix (wrong tenant, the gateway claim is held by another
    /// node).
    ///
    /// A reconnect may fix it, as it can fix [`ConnectionOutcome::Disconnected`]
    /// (for a refusal the gateway names as persistent, only once someone
    /// changes the configuration), but it is deliberately a distinct answer:
    /// the identity was never accepted, so it must NOT clear the re-mint rate
    /// limit's counter. Folding the two together let one transport hiccup
    /// between two refusals restart the mint schedule at zero, which is
    /// precisely the unthrottled mint loop the limit exists to prevent.
    ///
    /// Carries the failure, already rendered for the status surface: when the
    /// access point closed the connection or a stream, the QUIC close code
    /// (named when it is one of the gateway's `Hello` refusals,
    /// Executor-Enrollment §4.2.1) and its sanitized reason
    /// ([`ah_connectivity::quic_close::describe_error_chain`]), which is what
    /// tells a refused identity from an overloaded or restarted hub.
    HandshakeFailed {
        /// The rendered failure.
        failure: String,
        /// The access point named a refusal that every retry of this
        /// identity and this `Hello` meets again
        /// ([`HelloRefusal::is_persistent`]: a tenant mismatch, an
        /// impersonation, …). The supervisor then walks the §6.7.1 schedule
        /// toward its cap, as it does for a connect that keeps failing,
        /// instead of retrying at its first step forever.
        ///
        /// [`HelloRefusal::is_persistent`]: ah_connectivity::control_messages::HelloRefusal::is_persistent
        persistent: bool,
    },
    /// The server refused the identity itself (§2.4.1 long absence). Carries the
    /// refusal the peer sent, for the status surface.
    IdentityRefused(String),
}

/// What the supervisor should do after a refused identity.
enum RecoveryDecision {
    /// Identity material was replaced; reconnect immediately with `entry`.
    Reconnect(Box<EnrollmentEntry>),
    /// This enrollment cannot recover here. §6.7.1: mark **that** enrollment
    /// terminal and stop its reconnect loop, leaving every sibling alone.
    Terminal,
    /// The operator paused this enrollment while the episode was running. Hand
    /// control back to the supervisor, whose loop head parks on `notify_reload`
    /// until it is resumed. This is not terminal: a resumed enrollment re-enters
    /// recovery on its next refusal.
    Paused,
}

/// The `attempt` value that picks the wait after a connection ended.
///
/// A connection that stayed up for `stable_after` was healthy: the outage that
/// just began starts at the schedule's first step (`1`). One that ended sooner
/// is the same outage continuing (a hub that accepts and then drops, or closes
/// every Hello), so the schedule keeps climbing. Resetting to the first step
/// regardless made such a hub cost a reconnect every second, indefinitely.
fn next_attempt_after_connection(attempt: usize, lived: Duration, stable_after: Duration) -> usize {
    if lived >= stable_after {
        1
    } else {
        attempt.saturating_add(1)
    }
}

#[cfg(test)]
mod reconnect_schedule_tests {
    use std::time::Duration;

    use super::{BackoffPolicy, next_attempt_after_connection};

    const STABLE: Duration = Duration::from_secs(60);

    #[test]
    fn a_connection_that_stayed_up_restarts_the_schedule() {
        assert_eq!(next_attempt_after_connection(0, STABLE, STABLE), 1);
        assert_eq!(
            next_attempt_after_connection(5, Duration::from_secs(3600), STABLE),
            1
        );
    }

    /// The incident shape: a hub that accepts and drops climbs the schedule to
    /// its cap instead of being retried every first-step second.
    #[test]
    fn a_flapping_hub_climbs_the_schedule_to_its_cap() {
        let policy = BackoffPolicy::production();
        let mut attempt = 0;
        let mut waits = Vec::new();
        for _ in 0..8 {
            attempt = next_attempt_after_connection(attempt, Duration::from_millis(50), STABLE);
            waits.push(policy.delay_for_attempt(attempt));
        }
        let secs: Vec<u64> = waits.iter().map(Duration::as_secs).collect();
        assert_eq!(secs, [1, 2, 5, 10, 30, 60, 60, 60]);
    }

    #[test]
    fn the_attempt_counter_cannot_overflow() {
        assert_eq!(
            next_attempt_after_connection(usize::MAX, Duration::ZERO, STABLE),
            usize::MAX
        );
    }
}

/// Per-enrollment task body. Runs an unbounded
/// `connect → hello → heartbeat → (disconnect) → backoff` loop.
///
/// The loop exits cleanly when the server refuses this enrollment's identity
/// **and** the pool has no [`RevocationRecovery`] to replace it with (the daemon
/// emits a structured "svid revoked" log line and the systemd unit's `Restart=`
/// policy takes over). With a recovery installed — the per-user daemon's pool,
/// Fleet Connect M3 — the refusal instead drives a rate-limited re-mint and the
/// loop continues with fresh material. Either way the handling is **scoped to
/// this task**: §6.7.1 requires the parent process and every other multiplexed
/// enrollment to survive one server's revocation. Other exits — panic (handled
/// in [`EnrollmentPool::spawn_task`]) and task-abort (initiated by the
/// supervisor on tear-down) — are unchanged.
async fn run_enrollment_task(
    name: String,
    entry: EnrollmentEntry,
    channels: TaskChannels,
    config: PoolConfig,
) {
    let mut entry = entry;
    let TaskChannels {
        status,
        notify_reload,
        activity,
        live,
        agent_results,
    } = channels;
    // Self-Hosted-Fleet M4: the advertised feature inventory, kept across
    // this enrollment's reconnects (see [`FeatureAdvertiser`]).
    let features = Arc::new(FeatureAdvertiser::default());
    // 1-indexed attempt counter that drives the
    // `BackoffPolicy::delay_for_attempt` schedule. The first connect
    // happens immediately (no delay); each failed attempt advances the
    // counter so subsequent waits walk the §6.7.1 schedule.
    let mut attempt: usize = 0;
    // Fleet Connect M3: re-mints performed during the *current* revocation
    // episode. Drives the mint rate limit (`config.remint_backoff`) and is
    // cleared the moment a connection is accepted, so an enrollment that
    // recovers does not carry a penalty into its next, unrelated outage.
    let mut remint_attempts: usize = 0;
    // specs/Fleet-Observability.md § 3.1: a retried failure is logged at WARN
    // (or INFO) once per streak and at DEBUG on the repeats. A streak ends
    // only when the hub accepted a connection that then stayed up for
    // `config.stable_connection` (the same notion of "recovered" the backoff
    // schedule uses), so a hub that refuses the Hello, or accepts and drops
    // at once, does not log a fresh INFO on every backoff step.
    // `connect_reported`: `executor_connect_attempt` was logged at INFO in
    // this streak. `expiry_reported`: `enrollment_identity_expired` was logged
    // at WARN for the SVID this enrollment holds now.
    let mut connect_reported = false;
    let mut expiry_reported = false;

    loop {
        // If we're paused, just wait for a wake-up.
        {
            let s = status.read().await;
            if matches!(s.state, RuntimeState::Paused) {
                drop(s);
                notify_reload.notified().await;
                continue;
            }
        }

        let episode_attempt: u32 = {
            let mut s = status.write().await;
            s.state = RuntimeState::Connecting;
            s.stable_id = None;
            // A new episode starts at the first attempt after a connection (or at
            // the loop's start); every later attempt of the same episode counts
            // on from there, so `ah login status` can say "attempt 4 since
            // 10:02" rather than only "not connected".
            if s.connecting_since.is_none() {
                s.connecting_since = Some(chrono::Utc::now());
                s.attempt = 1;
            } else {
                s.attempt = s.attempt.saturating_add(1);
            }
            s.attempt
        };

        match renew_before_connect(&name, &entry, &mut expiry_reported).await {
            PreConnectRenewal::Dial => {}
            // Identity-Lifetimes.md §2 rule 4: the server will not renew this
            // serial, and an expired certificate is refused by the hub's TLS,
            // so a pool that can re-mint its own identity treats the refusal
            // as final for the serial and recovers as the `IdentityRefused`
            // arm does, met before the dial instead of after it. A pool that
            // cannot re-mint (an operator row) does not end the enrollment on
            // it: the same refusal answers causes the holder can remove (a
            // client clock outside the proof's freshness window), so it backs
            // off like any other failed renewal of an expired SVID, below.
            PreConnectRenewal::Refused(reason) if config.remint.is_some() => {
                match recover_refused_identity(
                    &name,
                    &entry,
                    &reason,
                    &status,
                    &notify_reload,
                    &config,
                    &mut remint_attempts,
                )
                .await
                {
                    RecoveryDecision::Reconnect(fresh) => {
                        entry = *fresh;
                        attempt = 0;
                        // A fresh SVID: its expiry would be news.
                        expiry_reported = false;
                        continue;
                    }
                    RecoveryDecision::Terminal => return,
                    RecoveryDecision::Paused => continue,
                }
            }
            // The renewal could not run, or was refused to a pool that cannot
            // re-mint, and the certificate has expired. The hub's TLS refuses
            // an expired client certificate, and TLS 1.3 reports that only
            // after the client's half of the handshake is done, so the dial
            // would look like a dropped `Hello` and be retried at the first
            // backoff step. Back off along the schedule instead; the next
            // attempt renews again.
            PreConnectRenewal::Refused(reason) | PreConnectRenewal::ExpiredUnrenewed(reason) => {
                {
                    let mut s = status.write().await;
                    // A pause that landed during the renewal is the operator's
                    // decision and outranks this task's view of the connection
                    // (as in `recover_refused_identity`).
                    if !matches!(s.state, RuntimeState::Paused) {
                        s.state = RuntimeState::Lost;
                    }
                    s.record_error(reason);
                    s.reconnect_attempts = s.reconnect_attempts.saturating_add(1);
                }
                // The hub spends a renewal proof under its signing second
                // (serial, organization, `signed_at` in whole seconds) before
                // it rotates the SVID, so a proof spent by a renewal that then
                // failed with a 5xx makes a retry signed within the same
                // second a replay, refused with the same `renewal_refused` a
                // superseded serial gets. Waiting into the next second keeps a
                // transient failure from being read as a final refusal.
                wait_for_next_signing_second().await;
                attempt = attempt.saturating_add(1);
                back_off_before_next_attempt(&config, attempt, &status, &notify_reload).await;
                continue;
            }
        }
        log_connect_attempt(&name, &entry, episode_attempt, !connect_reported);
        connect_reported = true;
        // The dial is bounded here rather than inside any one connector: the
        // supervisor's own liveness is its business, and the trait cannot
        // promise that an injected connector returns. A dial that overruns is
        // an ordinary failed attempt — `Lost`, a recorded error, a step along
        // the §6.7.1 schedule — and not a terminal one: nothing about a silent
        // peer says this identity is refused. It is deliberately not routed
        // through the `Err` arm below, because that arm consults
        // `last_error_is_revoked()`, which a timeout did not set and a
        // previous attempt may have.
        let dialed =
            match tokio::time::timeout(config.connect_timeout, config.connector.connect(&entry))
                .await
            {
                Ok(dialed) => dialed,
                Err(_elapsed) => {
                    let reason = format!(
                        "QUIC connect to {} did not complete within {:?}",
                        entry.remote_server, config.connect_timeout
                    );
                    warn!(
                        component = "ah-enrollment-pool",
                        enrollment = %name,
                        remote_server = %entry.remote_server,
                        timeout_secs = config.connect_timeout.as_secs_f64(),
                        attempt = episode_attempt,
                        "connect attempt timed out; will back off"
                    );
                    {
                        let mut s = status.write().await;
                        // A pause that landed during the dial is the operator's
                        // decision and outranks this task's view of the
                        // connection, as in the renewal-refused arm above.
                        if !matches!(s.state, RuntimeState::Paused) {
                            s.state = RuntimeState::Lost;
                        }
                        s.record_error(reason);
                        s.reconnect_attempts = s.reconnect_attempts.saturating_add(1);
                    }
                    attempt = attempt.saturating_add(1);
                    back_off_before_next_attempt(&config, attempt, &status, &notify_reload).await;
                    continue;
                }
            };
        match dialed {
            Ok(conn) => {
                let stable_id = conn.stable_id();
                {
                    let mut s = status.write().await;
                    s.state = RuntimeState::Available;
                    s.stable_id = Some(stable_id);
                    s.last_error = None;
                    s.reconnect_attempts = 0;
                    s.connecting_since = None;
                    // NOTE: we deliberately do NOT clear
                    // `backoff_trace` on a successful reconnect. The
                    // trace is a forensic record of what the §6.7.1
                    // schedule did during the last outage; integration
                    // tests assert on its contents after the daemon
                    // has recovered, so wiping it the instant we get a
                    // good connection would race them. The trace is
                    // bounded at 32 entries so it cannot grow forever.
                }
                info!(
                    component = "ah-enrollment-pool",
                    enrollment = %name,
                    stable_id,
                    "QUIC connection up; entering heartbeat loop"
                );

                let connected_at = tokio::time::Instant::now();
                let outcome = drive_connection(
                    &name,
                    &entry,
                    &conn,
                    &DriveHandles {
                        status: &status,
                        notify_reload: &notify_reload,
                        activity: &activity,
                        live: &live,
                        agent_results: &agent_results,
                        features: &features,
                        account_limits: config.account_limits.as_ref(),
                    },
                    config.heartbeat,
                )
                .await;

                match outcome {
                    ConnectionOutcome::Disconnected => {
                        // The connection ended (closed by peer, or the
                        // supervisor poked us). Set `attempt` so the next
                        // iteration waits per the §6.7.1 schedule rather than
                        // racing in with a zero-delay retry: its first step
                        // after a stable connection, the next one up after a
                        // connection that did not last (see
                        // [`next_attempt_after_connection`]).
                        let mut s = status.write().await;
                        s.state = RuntimeState::Degraded;
                        s.stable_id = None;
                        // The access point ACCEPTED this identity, so the
                        // current revocation episode (if any) is over.
                        s.remint_attempts = 0;
                        drop(s);
                        remint_attempts = 0;
                        // A connection that stayed up ends the streak: the
                        // next outage is news again.
                        if connected_at.elapsed() >= config.stable_connection {
                            connect_reported = false;
                            expiry_reported = false;
                        }
                        attempt = next_attempt_after_connection(
                            attempt,
                            connected_at.elapsed(),
                            config.stable_connection,
                        );
                    }
                    ConnectionOutcome::HandshakeFailed {
                        failure,
                        persistent,
                    } => {
                        // Same reconnect treatment, but the episode counter
                        // stands: nothing here says the server would accept
                        // this identity.
                        let mut s = status.write().await;
                        s.state = RuntimeState::Degraded;
                        s.stable_id = None;
                        // Say why on the status surface (`ah login status`):
                        // without it a hub that closes every handshake leaves
                        // the row looking merely "degraded".
                        s.record_error(format!("Hello/HelloAck handshake failed: {failure}"));
                        drop(s);
                        // A refusal the hub says every retry meets again (a
                        // tenant mismatch, an impersonation) backs off along
                        // the schedule, exactly as a connect that keeps failing
                        // does; retrying it at the first step would hammer the
                        // hub every second until someone changed the
                        // configuration. A refusal about this attempt alone
                        // retries at the first step: it is the hub answering,
                        // not a connection that kept dropping, so the
                        // stability window of the `Disconnected` arm does not
                        // apply. A reload still wakes the wait early.
                        attempt = if persistent {
                            attempt.saturating_add(1).max(1)
                        } else {
                            1
                        };
                    }
                    ConnectionOutcome::IdentityRefused(reason) => {
                        match recover_refused_identity(
                            &name,
                            &entry,
                            &reason,
                            &status,
                            &notify_reload,
                            &config,
                            &mut remint_attempts,
                        )
                        .await
                        {
                            RecoveryDecision::Reconnect(fresh) => {
                                entry = *fresh;
                                expiry_reported = false;
                                // Fresh material: dial it now rather than
                                // serving out a backoff earned by the identity
                                // we just replaced.
                                attempt = 0;
                                continue;
                            }
                            RecoveryDecision::Terminal => return,
                            // The loop head parks a paused enrollment on
                            // `notify_reload`; going there is the whole answer.
                            RecoveryDecision::Paused => continue,
                        }
                    }
                }
            }
            Err(err) => {
                let err_chain = format!("{err:#}");
                // The identity material itself is refused (the identity
                // provider reports it revoked or expired). Same §2.4.1 problem
                // the `IdentityRefused` arm handles, detected one layer lower,
                // so it goes through the same recovery rather than a second
                // policy: without a recovery installed this is M14's graceful
                // shutdown, verbatim.
                if config.connector.last_error_is_revoked() {
                    match recover_refused_identity(
                        &name,
                        &entry,
                        &err_chain,
                        &status,
                        &notify_reload,
                        &config,
                        &mut remint_attempts,
                    )
                    .await
                    {
                        RecoveryDecision::Reconnect(fresh) => {
                            entry = *fresh;
                            attempt = 0;
                            expiry_reported = false;
                            continue;
                        }
                        RecoveryDecision::Terminal => return,
                        RecoveryDecision::Paused => continue,
                    }
                } else {
                    warn!(
                        component = "ah-enrollment-pool",
                        enrollment = %name,
                        error = %err_chain,
                        attempt = attempt + 1,
                        "connect attempt failed; will back off"
                    );
                    let mut s = status.write().await;
                    s.state = RuntimeState::Lost;
                    s.record_error(err_chain);
                    s.reconnect_attempts = s.reconnect_attempts.saturating_add(1);
                    attempt = attempt.saturating_add(1);
                }
            }
        }

        back_off_before_next_attempt(&config, attempt, &status, &notify_reload).await;
    }
}

/// Sleep until the wall clock's next whole second, so the next SVID renewal
/// proof is signed at a later `signed_at` than the one just spent
/// (`svid_renewal::RenewableIdentity::renew` signs whole seconds; the hub keys
/// spent proofs on them, `handlers/executor_enrollment.rs`).
async fn wait_for_next_signing_second() {
    let into_second = chrono::Utc::now().timestamp_subsec_millis();
    let remaining = 1_000_u64.saturating_sub(u64::from(into_second.min(999)));
    // A few milliseconds past the boundary, so a clock read at exactly the
    // boundary on the other side is still in the next second.
    tokio::time::sleep(Duration::from_millis(remaining + 5)).await;
}

/// Wait out the reconnect schedule's delay for `attempt` (§6.7.1), waking
/// early on a reload.
async fn back_off_before_next_attempt(
    config: &PoolConfig,
    attempt: usize,
    status: &Arc<RwLock<EnrollmentRuntimeStatus>>,
    notify_reload: &Arc<Notify>,
) {
    // Compute the delay for the next attempt and record it before
    // sleeping so tests can observe the schedule. We only push a
    // trace entry when there's actually a non-zero delay — `attempt`
    // is reset to 0 after a successful connect, and the first
    // iteration also has `attempt == 0`, so the no-op recovery
    // path doesn't pollute the trace.
    let delay = config.backoff.delay_for_attempt(attempt);
    if !delay.is_zero() {
        let mut s = status.write().await;
        if s.backoff_trace.len() < 32 {
            s.backoff_trace.push(delay);
        }
    }

    // M5 §4: sleep the FULL-JITTERED delay (base × [0.5,1.5)) so a gateway
    // loss does not become a thundering herd, while the un-jittered base is
    // still recorded in `backoff_trace` for schedule assertions. The trace
    // observes the schedule; the wire observes jitter.
    let jittered = config.backoff.delay_for_attempt_jittered(attempt);

    // Sleep before the next attempt, but wake early on reload.
    tokio::select! {
        _ = tokio::time::sleep(jittered) => {}
        _ = notify_reload.notified() => {}
    }
}

/// Fleet Connect M3: drive one revocation-recovery episode for a single
/// enrollment (Executor-Enrollment.md §2.4.1 "long absence").
///
/// The episode is deliberately **contained here** rather than folded into the
/// supervisor's reconnect loop. Once the server has refused the identity,
/// dialing again with the same material is pointless — it is refused again, by
/// construction — so the only thing worth retrying is the mint, and this
/// function retries exactly that, under [`PoolConfig::remint_backoff`], until it
/// has fresh material to hand back. §6.7.1's scoping is what the containment
/// buys: everything this function touches belongs to one task, so a revocation
/// on one server cannot reach the daemon process or any sibling enrollment's
/// live connection.
///
/// `remint_attempts` is the caller's, not this function's, because the rate
/// limit has to survive the episode: a device whose freshly minted SVID is
/// refused the moment it presents it would otherwise restart the schedule at
/// zero every round trip and mint on every retry, which is precisely what the
/// limit exists to prevent. It is reset only when a connection is actually
/// accepted.
///
/// Containment cuts both ways, and an episode that owns its own loop owns the
/// two ways out of it that the supervisor would otherwise have noticed:
///
/// * **A pause.** `EnrollmentPool::set_state` publishes `Paused` and pokes
///   `notify_reload` — the same `Notify` this loop waits on — so an episode that
///   did not re-read the state would answer a pause by minting *sooner*. It is
///   re-read before every mint, and [`RecoveryDecision::Paused`] hands control
///   back to the supervisor's parking loop.
/// * **A terminal refusal.** A mint the tenant's policy withholds
///   ([`RemintRefusal::PolicyDenied`]) cannot be fixed by waiting, so §2.4.5's
///   "fail closed with a diagnostic naming the policy" ends the episode instead
///   of retrying at the 60 s cap forever.
#[allow(clippy::too_many_arguments)]
async fn recover_refused_identity(
    name: &str,
    entry: &EnrollmentEntry,
    reason: &str,
    status: &Arc<RwLock<EnrollmentRuntimeStatus>>,
    notify_reload: &Arc<Notify>,
    config: &PoolConfig,
    remint_attempts: &mut usize,
) -> RecoveryDecision {
    {
        let mut s = status.write().await;
        // A pause that landed while the connection was being refused must not be
        // overwritten by the refusal record, or the loop below would read `Lost`
        // and mint once against an enrollment the operator has stopped. The
        // refusal itself is still recorded — `last_error` and `svid_revoked` are
        // what the refusal *observed*, and they stay true of a paused row — but
        // `Paused` is the operator's decision and outranks this task's view of
        // the connection.
        if !matches!(s.state, RuntimeState::Paused) {
            s.state = RuntimeState::Lost;
        }
        s.stable_id = None;
        s.record_error(format!("svid revoked: {reason}"));
        s.svid_revoked = true;
    }

    let Some(recovery) = config.remint.clone() else {
        // §6.7.1 verbatim, and the behaviour every pre-M3 caller keeps: "mark
        // that enrollment terminal and stop its reconnect loop — but the parent
        // daemon process keeps running to service every other multiplexed
        // enrollment."
        warn!(
            component = "ah-enrollment-pool",
            enrollment = %name,
            reason = "svid revoked",
            error = %reason,
            "enrollment is terminal: the server refused this identity and this pool \
             has no self-enroll recovery; siblings are unaffected"
        );
        return RecoveryDecision::Terminal;
    };

    // A paused enrollment mints nothing. This is checked here rather than only
    // in the supervisor's loop head because `notify_reload` is shared: the very
    // poke `set_state` sends to publish a pause is the one that CUTS the wait
    // below short, so an episode that did not re-read the state would answer
    // "you have been paused" by minting sooner — and, because each successful
    // mint hands back a `Reconnect` that starts the cycle again, would keep
    // doing so for as long as the server kept refusing.
    macro_rules! stop_if_paused {
        () => {
            if matches!(status.read().await.state, RuntimeState::Paused) {
                info!(
                    component = "ah-enrollment-pool",
                    enrollment = %name,
                    attempts = *remint_attempts,
                    "enrollment was paused mid-recovery; ending the re-mint episode \
                     without asking the mint again"
                );
                return RecoveryDecision::Paused;
            }
        };
    }

    loop {
        stop_if_paused!();

        // Rate limit. Attempt 0 of an episode is not delayed — a laptop waking
        // up after its identity was reaped should rejoin at once — and every
        // repeat walks the schedule, jittered so a fleet that lost its
        // identities together does not re-mint in lockstep.
        let delay = config.remint_backoff.delay_for_attempt_jittered(*remint_attempts);
        if !delay.is_zero() {
            info!(
                component = "ah-enrollment-pool",
                enrollment = %name,
                attempt = *remint_attempts + 1,
                delay_ms = delay.as_millis() as u64,
                "rate-limiting the self-enroll re-mint after a refused identity"
            );
            tokio::select! {
                _ = tokio::time::sleep(delay) => {}
                _ = notify_reload.notified() => {}
            }
            // Re-read after the wait: see above — the wake-up may BE the pause.
            stop_if_paused!();
        }
        *remint_attempts = remint_attempts.saturating_add(1);
        {
            let mut s = status.write().await;
            s.remint_attempts = (*remint_attempts).min(u32::MAX as usize) as u32;
        }

        match recovery.remint(entry).await {
            Ok(fresh) => {
                info!(
                    component = "ah-enrollment-pool",
                    enrollment = %name,
                    attempt = *remint_attempts,
                    "re-ran the self-enroll mint after a refused identity; reconnecting \
                     with fresh material"
                );
                let mut s = status.write().await;
                s.svid_revoked = false;
                s.last_error = None;
                s.remints_succeeded = s.remints_succeeded.saturating_add(1);
                drop(s);
                return RecoveryDecision::Reconnect(Box::new(fresh));
            }
            // §2.4.5's fail-closed exit. The tenant withholds the verb, so the
            // next request would be refused for the same reason by the same
            // policy; the episode stops and the diagnostic names the policy, on
            // the row `ah login status` reads.
            Err(RemintRefusal::PolicyDenied { policy, detail }) => {
                warn!(
                    component = "ah-enrollment-pool",
                    enrollment = %name,
                    attempt = *remint_attempts,
                    policy = %policy,
                    error = %detail,
                    "self-enrollment is withheld by organization policy; this enrollment \
                     is terminal and no further mint will be attempted"
                );
                let mut s = status.write().await;
                s.record_error(format!(
                    "self-enrollment is withheld by organization policy `{policy}`: {detail}"
                ));
                drop(s);
                return RecoveryDecision::Terminal;
            }
            // Another identity of this device is live on the hub: every mint
            // until it goes is answered the same 409, so the episode stops
            // with the remedy on the row (`remint_auto_enrollment` records it).
            Err(refusal @ RemintRefusal::EnrollmentHeld { .. }) => {
                let diagnostic = refusal.to_string();
                warn!(
                    component = "ah-enrollment-pool",
                    enrollment = %name,
                    attempt = *remint_attempts,
                    error = %diagnostic,
                    "this device's enrollment is held by another executor identity; this \
                     enrollment is terminal until a sign-in, an enroll or a daemon restart"
                );
                let mut s = status.write().await;
                s.record_error(diagnostic);
                drop(s);
                return RecoveryDecision::Terminal;
            }
            Err(refusal) => {
                let err_chain = refusal.to_string();
                warn!(
                    component = "ah-enrollment-pool",
                    enrollment = %name,
                    attempt = *remint_attempts,
                    error = %err_chain,
                    "self-enroll re-mint failed; will retry under the mint rate limit"
                );
                let mut s = status.write().await;
                s.record_error(format!("re-mint failed: {err_chain}"));
            }
        }
    }
}

/// Drive a live QUIC connection.
///
/// SC3 (LR4 closer): after the QUIC handshake completes, the in-VM
/// enrollment daemon opens a bidi control stream and sends a
/// `ControlMessage::Hello`. The host-side
/// `access_point::handle_executor_connection` expects this exact
/// shape: org_id from the `AuthzContext`, executor_id derived from
/// the bootstrap payload's `vm_id` (so the REST
/// `/vm-sessions/launch` handler — which polls the presence registry
/// keyed by `vm_id` — observes the row), and a `HelloAck` returned on
/// the same stream. Only after the ack lands do we enter the
/// heartbeat loop.
///
/// Heartbeats themselves are intentionally NOT counted as activity
/// (an enrollment that is "up but unused" must still register as idle
/// so the LR1 idle-shutdown trigger can fire after the window). The
/// dispatch sites (pull-RPC, session-launch, AHR recording stream)
/// are the only writers to `activity.last_activity`.
/// M4 §4: open the executor-local durable DB and build the
/// [`ExecutorEpochFence`](crate::server::pull_rpc_dispatcher::ExecutorEpochFence)
/// that backs the production fenced serving path. The accepted-epoch state lives
/// in the `executor_accepted_epochs` table (created by the M4 migration), keyed
/// by `(cell_id, shard_id)`, so the highest accepted epoch survives an executor
/// process restart. Returns `None` (with a warning) when the DB cannot be
/// opened, so the caller can fall back to the unfenced serving path rather than
/// dropping all RPCs.
/// Process-wide guard so the M5 command-journal restart recovery runs exactly
/// once per executor process, even though [`build_executor_epoch_fence`] is
/// invoked per inbound connection.
static EXECUTOR_JOURNAL_RECOVERED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

async fn build_executor_epoch_fence()
-> Option<crate::server::pull_rpc_dispatcher::ExecutorEpochFence> {
    let db_path = ah_server::recorder::default_daemon_db_path();
    if let Some(parent) = db_path.parent() {
        if let Err(err) = std::fs::create_dir_all(parent) {
            warn!(
                component = "ah-enrollment-pool",
                ?parent,
                error = %err,
                "M4: could not ensure executor epoch-store directory; serving unfenced"
            );
            return None;
        }
    }
    let url = format!("sqlite:{}", db_path.to_string_lossy());
    match ah_local_db::Database::open(&url, &Default::default()).await {
        Ok(db) => {
            let fence =
                crate::server::pull_rpc_dispatcher::ExecutorEpochFence::new(db.pool().clone());
            // M5 §4: run the executor-local command-journal restart recovery
            // ONCE per process, before any serving begins. It sweeps every
            // non-idempotent command still in `started` (a crash was observed
            // mid-side-effect) to `outcome_unknown` so it is never
            // auto-re-executed. The fence is built per-connection, so a
            // process-wide guard ensures the sweep runs exactly once.
            if !EXECUTOR_JOURNAL_RECOVERED.swap(true, std::sync::atomic::Ordering::SeqCst) {
                match fence.recover_on_restart().await {
                    Ok(n) if n > 0 => info!(
                        component = "ah-enrollment-pool",
                        count = n,
                        "M5: restart recovery swept non-idempotent `started` commands to outcome_unknown"
                    ),
                    Ok(_) => {}
                    Err(err) => warn!(
                        component = "ah-enrollment-pool",
                        error = %err,
                        "M5: command-journal restart recovery failed; non-idempotent crash-window commands may not be swept"
                    ),
                }
            }
            Some(fence)
        }
        Err(err) => {
            warn!(
                component = "ah-enrollment-pool",
                url = %url,
                error = %err,
                "M4: could not open executor epoch store; serving unfenced (stale-epoch RPCs not rejected)"
            );
            None
        }
    }
}

/// The executor process's hosted-workspace state
/// ([`crate::server::executor_workspace`]): the workspace roots it serves
/// ([`crate::server::executor_workspace::production_policy`]); its in-process
/// snapshots are stored beside the executor's durable database.
pub(crate) fn executor_workspace_state()
-> std::sync::Arc<crate::server::executor_workspace::ExecutorWorkspaceState> {
    static STATE: std::sync::OnceLock<
        std::sync::Arc<crate::server::executor_workspace::ExecutorWorkspaceState>,
    > = std::sync::OnceLock::new();
    std::sync::Arc::clone(STATE.get_or_init(|| {
        let db_path = ah_server::recorder::default_daemon_db_path();
        let root = db_path
            .parent()
            .map(|parent| parent.join("executor-workspace-snapshots"))
            .unwrap_or_else(crate::server::executor_workspace::default_snapshot_root);
        let policy = crate::server::executor_workspace::production_policy(
            pick_in_vm_default_cwd().as_deref(),
        );
        crate::server::executor_workspace::warn_unless_git_supports_hardened_inspections();
        std::sync::Arc::new(
            crate::server::executor_workspace::ExecutorWorkspaceState::new(policy)
                .with_snapshot_root(root),
        )
    }))
}

/// The guest-session router of enrollment `name` (Batch K2c-1): one per
/// enrollment for the life of the process, so its guests outlive a reconnect.
async fn guest_session_router(
    name: &str,
    entry: &EnrollmentEntry,
    live: Arc<RwLock<Option<LiveConnection>>>,
    runtime: &crate::server::guest_sessions::config::SessionRuntime,
    config: crate::server::guest_sessions::config::GuestRuntimeConfig,
) -> Arc<crate::server::guest_sessions::GuestSessionServices> {
    use crate::server::guest_sessions::{GuestSessionOptions, GuestSessionServices};
    static ROUTERS: std::sync::OnceLock<
        tokio::sync::Mutex<std::collections::HashMap<String, Arc<GuestSessionServices>>>,
    > = std::sync::OnceLock::new();
    let mut routers = ROUTERS.get_or_init(Default::default).lock().await;
    if let Some(router) = routers.get(name) {
        return router.clone();
    }
    let (provisioner, _) =
        crate::server::guest_sessions::production_runtime(runtime, &config).await;
    let mut options = GuestSessionOptions::without_runtime(config);
    options.provisioner = provisioner;
    options.server_url = Some(entry.remote_server.clone());
    options.recording_tokens = Some(Arc::new(
        crate::server::recording_credentials::FleetRecordingCredentials::new(live),
    ));
    options.extras_bundle_base64 =
        std::env::var(crate::agent::extensions_remote::EXTRAS_BUNDLE_ENV)
            .ok()
            .filter(|bundle| !bundle.trim().is_empty());
    if let crate::server::guest_sessions::config::SessionRuntime::Misconfigured(reason) = runtime {
        options.misconfigured = Some(reason.clone());
    }
    let router = GuestSessionServices::start(options).await;
    routers.insert(name.to_string(), router.clone());
    router
}

/// Borrowed view of [`TaskChannels`] for the duration of one connection.
struct DriveHandles<'a> {
    status: &'a Arc<RwLock<EnrollmentRuntimeStatus>>,
    notify_reload: &'a Arc<Notify>,
    activity: &'a Arc<Mutex<EnrollmentActivity>>,
    live: &'a Arc<RwLock<Option<LiveConnection>>>,
    agent_results: &'a Arc<crate::server::agent_result_retention::AgentResultRetention>,
    features: &'a Arc<FeatureAdvertiser>,
    /// Account Limits AL17: the reporting this pool was configured with.
    account_limits: Option<&'a AccountLimitsReporting>,
}

async fn drive_connection(
    name: &str,
    entry: &EnrollmentEntry,
    conn: &quinn::Connection,
    handles: &DriveHandles<'_>,
    heartbeat: HeartbeatPolicy,
) -> ConnectionOutcome {
    let DriveHandles {
        status,
        notify_reload,
        activity,
        live,
        agent_results,
        features,
        account_limits,
    } = handles;
    // SC3 / LR4: derive the Hello payload from the bootstrap.json if
    // present (vm_id, org_id, project_id are pinned there by the
    // REST `/vm-sessions/launch` mint step). Falls back to the
    // enrollment entry's `name` for legacy operator-edited setups
    // that don't have a bootstrap payload on disk.
    let hello_ident = derive_hello_identity(entry).await;
    // Self-Hosted-Fleet M4: the executor-feature inventory this Hello carries.
    // Only the first connection waits for the probes; see `FeatureAdvertiser`.
    let mut features = features.for_hello(name).await;
    // This executor runs task operations' pinned programs for the
    // enrollment's organization, and says so in its `Hello`
    // (`operations.program`, Executor-Enrollment §6.8): only an executor that
    // advertises it is ever placed an operation's execution. The runner's own
    // descriptor (with the enrollment's registered workflow commands) is the
    // authority, so it replaces any same-named manifest entry.
    let operation_runner = Arc::new(operation_runner_for(name, entry));
    let operation_feature = operation_runner.feature();
    features.retain(|feature| feature.name != operation_feature.name);
    features.push(operation_feature);
    // Batch K2c-1: where this host runs its sessions. Unset (the default) is
    // exactly the code path below; `guest` forwards every session-scoped verb
    // into a guest of the session's own, and withdraws what a guest-mode host
    // cannot serve yet (a task operation's program would run on the host).
    let (session_runtime, guest_config) = crate::server::guest_sessions::config::configured();
    if session_runtime.is_guest() {
        crate::server::guest_sessions::withdraw_guest_unsupported_features(&mut features);
    }

    match send_hello_and_await_ack(name, conn, &hello_ident, features).await {
        Ok(HelloOutcome::Accepted) => {}
        // Fleet Connect M3 / §2.4.1: the server did not refuse *this attempt*,
        // it refused the identity. Reconnecting cannot fix that; the caller
        // re-runs the §2.4.2 mint instead.
        Ok(HelloOutcome::IdentityRefused(reason)) => {
            warn!(
                component = "ah-enrollment-pool",
                enrollment = %name,
                executor_id = %hello_ident.executor_id,
                reason = %reason,
                "the access point refused this enrollment's SVID"
            );
            return ConnectionOutcome::IdentityRefused(reason);
        }
        Err(err) => {
            // `%err` alone would print only the outermost context ("open bidi
            // control stream") and drop the reason the access point gave for
            // closing. Keep the whole chain, with the QUIC close (variant,
            // code, sanitized peer reason) both in the text and as fields.
            let (failure, close) = ah_connectivity::quic_close::describe_error_chain(&err);
            // Executor-Enrollment §4.2.1: a gateway that refuses a `Hello`
            // closes with a code naming the refusal.
            let refusal = close
                .as_ref()
                .filter(|c| c.kind == "application_closed")
                .and_then(|c| c.code)
                .and_then(ah_connectivity::control_messages::HelloRefusal::from_close_code);
            warn!(
                component = "ah-enrollment-pool",
                enrollment = %name,
                error = %failure,
                close_kind = close.as_ref().map(|c| c.kind),
                close_code = close.as_ref().and_then(|c| c.code),
                close_name = close.as_ref().and_then(|c| c.code_name.as_deref()),
                close_reason = close.as_ref().and_then(|c| c.reason.as_deref()),
                "Hello/HelloAck handshake failed; treating as disconnect"
            );
            // The close code only names the refusal and sets the backoff. It
            // does not reclassify the failure: an SVID-not-active close whose
            // `HelloAck` marker was not read stays a failed handshake, as it
            // was before the gateway named its closes. The next attempt renews
            // an SVID that merely expired (`renew_before_connect`), which a
            // pool without a re-mint recovery would otherwise end as terminal.
            return ConnectionOutcome::HandshakeFailed {
                failure,
                persistent: refusal.is_some_and(|refusal| refusal.is_persistent()),
            };
        }
    }

    info!(
        component = "ah-enrollment-pool",
        enrollment = %name,
        executor_id = %hello_ident.executor_id,
        org_id = %hello_ident.org_id,
        "Hello acknowledged; entering heartbeat loop"
    );

    // Fleet Connect M2: publish the live connection so the shutdown path can
    // send a real `Goodbye` on it. Cleared on every exit from this function by
    // the guard below, so a stale connection can never be announced to.
    *live.write().await = Some(LiveConnection {
        conn: conn.clone(),
        executor_id: hello_ident.executor_id.clone(),
        org_id: hello_ident.org_id.clone(),
        project_id: hello_ident.project_id.clone(),
    });
    let live_slot: Arc<RwLock<Option<LiveConnection>>> = (*live).clone();
    let _live_guard = scopeguard::guard((), move |()| {
        // `drive_connection` is not `async fn drop`-capable, so clear the slot
        // from a detached task. It is a single write to an `RwLock<Option<_>>`
        // and the supervisor's next connect overwrites it regardless, so a lost
        // race here degrades to "the slot briefly names a closed connection" —
        // and `broadcast_goodbye` already tolerates a closed connection.
        let live_slot = live_slot.clone();
        tokio::spawn(async move {
            *live_slot.write().await = None;
        });
    });

    // SC7 / M15: spawn the in-VM pull-RPC dispatcher. It accepts each
    // inbound bidi stream (the host opens one per RPC, e.g.
    // `ExecuteAgent` from the REST `/vm-sessions/launch` handler),
    // decodes the request, runs the matching `LocalServices` method
    // (here: spawns the agent CLI via `InVmLocalServices`), and writes
    // back the response. The accept loop runs for the lifetime of the
    // QUIC connection; on connection close `serve_connection` returns
    // and the task exits naturally. The heartbeat ticker below runs
    // alongside it.
    //
    // SC8: thread the host REST URL (entry.remote_server) and the
    // vm_id from the Hello identity into the LocalServices instance
    // so its recorder can stream AHR frames back to the same host
    // session row that vm-sessions/launch pre-registered.
    // SC21 E1+E2: prefer the SC21-baked agent-owned workspace
    // (`/Users/agent/agent-harbor` on macOS, `/home/agent/agent-harbor`
    // on Linux) when present so the drop-privs-exec'd agent process
    // can write the working tree. Fall back to the SC19 admin-owned
    // mirror at `/var/lib/ah/agent-harbor` when the SC21 image bake
    // hasn't run yet, so existing dev images keep working.
    let default_cwd = pick_in_vm_default_cwd();
    // This enrollment's identity material is the daemon's own: no hosted
    // workspace root may reach it.
    let workspace_state = executor_workspace_state();
    // The identity directory (certificate and key) as a whole; the bootstrap
    // handoff and the SPIFFE socket as files, plus the service state directory
    // when the handoff sits in it (`identity_dir_for_bootstrap_source`).
    for identity_file in [
        entry.identity_cert.as_deref(),
        entry.identity_key.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        workspace_state.protect(identity_file.to_path_buf());
        if let Some(dir) = identity_file.parent().filter(|dir| dir.parent().is_some()) {
            workspace_state.protect(dir.to_path_buf());
        }
    }
    for file in [
        entry.identity_spiffe_socket.as_deref(),
        entry.bootstrap_source.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        workspace_state.protect(file.to_path_buf());
    }
    // No configured session account may be able to read the key or the
    // bootstrap handoff (`session_identity::refuse_daemon_equivalent_account`).
    for secret in [
        entry.identity_key.as_deref(),
        entry.bootstrap_source.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        workspace_state.register_secret(
            secret.to_path_buf(),
            crate::server::session_identity::DaemonSecretAccess::Read,
        );
    }
    if let Some(state_dir) = entry
        .bootstrap_source
        .as_deref()
        .and_then(std::path::Path::parent)
        .filter(|dir| dir.file_name().and_then(|name| name.to_str()) == Some("enrollment-daemon"))
    {
        workspace_state.protect(state_dir.to_path_buf());
    }
    let guest_router = if session_runtime.is_guest() {
        Some(
            guest_session_router(name, entry, (*live).clone(), &session_runtime, guest_config)
                .await,
        )
    } else {
        None
    };
    let mut in_vm_services = crate::server::in_vm_local_services::InVmLocalServices::new()
        .with_server_url(entry.remote_server.clone())
        .with_vm_id(hello_ident.executor_id.clone())
        // Self-Hosted-Fleet M5: a placed session's recording upload
        // authenticates with a token the hub issues over this enrollment's
        // SVID-authenticated connection — the live slot, so a run that
        // outlives this connection asks over the next one.
        .with_recording_credentials(
            crate::server::recording_credentials::FleetRecordingCredentials::new((*live).clone()),
        )
        // One hosted-workspace state per executor process, shared by every
        // connection: its write locks and its snapshot store outlive a
        // reconnect, and two connections never open the store twice.
        .with_workspace_state(workspace_state)
        .with_operation_runner(operation_runner);
    if let Some(cwd) = default_cwd {
        in_vm_services = in_vm_services.with_default_cwd(cwd);
    }
    // Executor-Enrollment §6.7.1: wrap the in-VM services so `ExecuteAgent` runs
    // detached from this connection's stream handler and its terminal result is
    // buffered for a bounded window. Without this, the agent's exit code, stdout,
    // stderr and every `--collect-output-file` payload exist only inside the
    // single socket write on the connection that carried the request — so a
    // mid-run reconnect discarded finished work. The store comes from the
    // enrollment task, so it outlives this connection.
    // In guest mode the router, never `InVmLocalServices`, serves the
    // session-scoped verbs: nothing session-scoped runs on the host (D3).
    let session_services: Arc<dyn crate::server::pull_rpc_dispatcher::LocalServices> =
        match guest_router {
            Some(router) => router,
            None => Arc::new(in_vm_services),
        };
    let dispatcher_services: Arc<dyn crate::server::pull_rpc_dispatcher::LocalServices> = Arc::new(
        crate::server::agent_result_retention::RetainingLocalServices::new(
            session_services,
            (*agent_results).clone(),
        ),
    );
    let dispatcher_conn = conn.clone();
    let dispatcher_activity: Arc<Mutex<EnrollmentActivity>> = (*activity).clone();

    // M4 §4: build the executor-side epoch fence over a DURABLE executor-local
    // DB so a stale-epoch RPC is rejected in production AND the highest-accepted
    // epoch per (cell_id, shard_id) survives a process restart. We route the
    // serving path through `serve_connection_fenced`: every inbound RPC that
    // carries the `RpcFencing` tuple is checked against the durable
    // accepted-epoch state before any LocalServices method runs; a legacy
    // unfenced frame still dispatches (the dispatcher tolerates both).
    let executor_epoch_fence = build_executor_epoch_fence().await;
    let dispatcher_task = tokio::spawn(async move {
        match executor_epoch_fence {
            Some(fence) => {
                crate::server::pull_rpc_dispatcher::serve_connection_fenced_with_activity(
                    dispatcher_conn,
                    dispatcher_services,
                    fence,
                    Some(dispatcher_activity),
                )
                .await;
            }
            None => {
                // The durable epoch store could not be opened; fall back to the
                // unfenced serving path so the executor still serves RPCs rather
                // than going dark. This is logged at build time.
                crate::server::pull_rpc_dispatcher::serve_connection_with_activity(
                    dispatcher_conn,
                    dispatcher_services,
                    Some(dispatcher_activity),
                )
                .await;
            }
        }
    });

    // Account Limits AL17: report this host's limit observations while this
    // connection is up; the worker stops with it (the handle is dropped on
    // every return path) and the next connection resumes from the cursor.
    let _account_limits_reporter =
        account_limits.map(|reporting| reporting.spawn(name, conn, &hello_ident.executor_id));

    let mut ticker = tokio::time::interval(heartbeat.interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    // Executor-Enrollment §3.1.1 / §3.7 "Renewal": the SVID this daemon
    // redeemed itself is renewed two thirds into its lifetime, while the
    // connection stays up.
    let renewal = renewable_identity(entry, &hello_ident.org_id);
    let mut renew_at = match renewal.as_ref() {
        Some(identity) => next_renewal_instant(identity).await,
        None => None,
    };

    // Wrap the heartbeat loop so every return path tears down the
    // dispatcher task too — leaving it orphaned across reconnects would
    // leak handles on the long-lived in-VM daemon.
    let _dispatcher_guard = scopeguard::guard(dispatcher_task, |handle| {
        handle.abort();
    });

    loop {
        tokio::select! {
            _ = ticker.tick() => {
                if conn.close_reason().is_some() {
                    info!(
                        component = "ah-enrollment-pool",
                        enrollment = %name,
                        "peer closed connection; will reconnect"
                    );
                    return ConnectionOutcome::Disconnected;
                }
                // Open a short uni stream and write a heartbeat marker.
                // The marker is a single byte — tests count writes via
                // the mock server's accept-uni loop. Production will
                // replace this with `ControlMessage::Heartbeat` once
                // the access-point side wires the receive path
                // (separate milestone).
                match conn.open_uni().await {
                    Ok(mut send) => {
                        if send.write_all(b"hb").await.is_ok() {
                            let _ = send.finish();
                            let mut s = status.write().await;
                            s.heartbeats = s.heartbeats.saturating_add(1);
                        }
                    }
                    Err(err) => {
                        warn!(
                            component = "ah-enrollment-pool",
                            enrollment = %name,
                            error = %err,
                            "heartbeat stream open failed; treating as disconnect"
                        );
                        return ConnectionOutcome::Disconnected;
                    }
                }
            }
            _ = conn.closed() => {
                info!(
                    component = "ah-enrollment-pool",
                    enrollment = %name,
                    "connection closed by peer"
                );
                return ConnectionOutcome::Disconnected;
            }
            () = sleep_until_renewal(renew_at) => {
                let Some(identity) = renewal.as_ref() else {
                    renew_at = None;
                    continue;
                };
                renew_at = renew_identity(name, identity, conn).await;
            }
            _ = notify_reload.notified() => {
                // Reload poke; check if the parent wants us to pause.
                let s = status.read().await;
                if matches!(s.state, RuntimeState::Paused) {
                    drop(s);
                    return ConnectionOutcome::Disconnected;
                }
            }
        }
    }
}

/// The identity this enrollment renews itself, if any: the certificate, key and
/// CA bundle the daemon redeemed into the enrollment's identity directory
/// (the bootstrap path, `identity-provider = "spiffe"` with a
/// `bootstrap_source`). Material an operator supplies is rotated by whoever
/// issued it (`crate::server::svid_renewal`).
fn renewable_identity(
    entry: &EnrollmentEntry,
    org_id: &str,
) -> Option<crate::server::svid_renewal::RenewableIdentity> {
    if !matches!(
        entry.identity_provider,
        ah_enroll_config::IdentityProviderKind::Spiffe
    ) {
        return None;
    }
    let bootstrap_source = entry.bootstrap_source.as_deref()?;
    let identity_dir =
        production_connector::identity_dir_for_bootstrap_source(bootstrap_source, &entry.name)
            .ok()?;
    Some(
        crate::server::svid_renewal::RenewableIdentity::in_identity_dir(
            &identity_dir,
            entry.remote_server.clone(),
            org_id,
        ),
    )
}

/// What [`renew_before_connect`] leaves the connect attempt to do.
#[derive(Debug, Clone, PartialEq, Eq)]
enum PreConnectRenewal {
    /// Dial: the SVID did not need renewing, was renewed, or is not one this
    /// enrollment renews, or the renewal failed but the SVID is still valid.
    Dial,
    /// The SVID has expired and the server refused to renew it
    /// ([`crate::server::svid_renewal::RenewalRefused`]). Never dialed with. A
    /// pool that can re-mint treats it as final for the serial and re-mints;
    /// one that cannot backs off and asks again, as for
    /// [`Self::ExpiredUnrenewed`] (Identity-Lifetimes.md §2 rule 4). Carries
    /// the reason for the status surface.
    Refused(String),
    /// The renewal failed for a reason a later attempt may not meet (the server
    /// unreachable, a 5xx) and the SVID has expired, so the hub would refuse the
    /// dial. Carries the reason for the status surface.
    ExpiredUnrenewed(String),
}

/// Renew this enrollment's own SVID before a connect attempt when it is due or
/// has expired (`specs/Identity-Lifetimes.md` §2; Executor-Enrollment §3.1.1).
/// Renewal runs over REST, so a server that dropped the connection the
/// in-connection renewal rides on cannot let the SVID lapse, and an expired one
/// that was not revoked is renewed instead of presented and refused.
///
/// A failed renewal of an SVID that is still valid is logged and the attempt
/// goes ahead. An expired SVID whose renewal failed is not dialed with
/// ([`PreConnectRenewal`]): the hub's TLS refuses an expired client
/// certificate, and the server's refusal to renew it is told apart from a
/// renewal that could not run (rule 4: "the key of an expired, superseded
/// certificate renews nothing").
///
/// `expiry_reported` says whether this SVID's expiry was already logged at
/// WARN in the current outage; it is set once it has been, so an expired SVID
/// is warned about once, however many attempts find it expired and whenever
/// in the outage it expired (specs/Fleet-Observability.md § 3.4,
/// `enrollment_identity_expired`).
async fn renew_before_connect(
    name: &str,
    entry: &EnrollmentEntry,
    expiry_reported: &mut bool,
) -> PreConnectRenewal {
    let org_id = derive_hello_identity(entry).await.org_id;
    let Some(identity) = renewable_identity(entry, &org_id) else {
        return PreConnectRenewal::Dial;
    };
    let err = match identity.renew_if_due().await {
        Ok(Some(renewed)) => {
            info!(
                component = "ah-enrollment-pool",
                enrollment = %name,
                serial = %renewed.serial_hex,
                not_after = renewed.not_after_unix,
                "renewed this enrollment's SVID before reconnecting"
            );
            return PreConnectRenewal::Dial;
        }
        Ok(None) => return PreConnectRenewal::Dial,
        Err(err) => err,
    };
    // A still-valid SVID is dialed with whatever the renewal said: the hub
    // accepts it until it expires, and the next attempt asks again.
    let now = chrono::Utc::now().timestamp();
    // `first_report`: the first time this outage finds this SVID expired.
    let (not_after, first_report) = match identity.not_after_unix().await {
        Ok(not_after) if not_after <= now => {
            let first_report = !std::mem::replace(expiry_reported, true);
            log_identity_expired(name, not_after, first_report);
            (not_after, first_report)
        }
        _ => {
            warn!(
                component = "ah-enrollment-pool",
                enrollment = %name,
                error = %format!("{err:#}"),
                "could not renew this enrollment's SVID before reconnecting; connecting anyway"
            );
            return PreConnectRenewal::Dial;
        }
    };
    if let Some(refused) = err.downcast_ref::<crate::server::svid_renewal::RenewalRefused>() {
        warn!(
            component = "ah-enrollment-pool",
            event = "executor_svid_renewal_refused",
            enrollment = %name,
            serial = %refused.serial_hex,
            error = %refused,
            "the server refused to renew this enrollment's expired SVID; not presenting it"
        );
        return PreConnectRenewal::Refused(format!("SVID renewal refused: {refused}"));
    }
    let reason = format!(
        "the SVID expired at {} and could not be renewed: {err:#}",
        chrono::DateTime::from_timestamp(not_after, 0)
            .map(|at| at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
            .unwrap_or_else(|| not_after.to_string())
    );
    // Once per outage at WARN, like `enrollment_identity_expired` above: the
    // pool retries this on every backoff step while the hub stays away.
    if first_report {
        warn!(
            component = "ah-enrollment-pool",
            enrollment = %name,
            error = %reason,
            "not presenting an expired SVID; will back off and renew again"
        );
    } else {
        tracing::debug!(
            component = "ah-enrollment-pool",
            enrollment = %name,
            error = %reason,
            "not presenting an expired SVID; will back off and renew again"
        );
    }
    PreConnectRenewal::ExpiredUnrenewed(reason)
}

/// `executor_connect_attempt` (specs/Fleet-Observability.md § 3.4): the
/// executor is about to dial the hub. INFO on the first attempt of a streak,
/// DEBUG on the retries, so an outage logs one INFO line and not one per
/// backoff step. `attempt` is the attempt's number since the last connection
/// (what `ah login status` shows).
/// `dialed_address` is the URL the dial uses without its credentials, query or
/// fragment ([`crate::enroll::dialed_address`]).
fn log_connect_attempt(name: &str, entry: &EnrollmentEntry, attempt: u32, first_of_streak: bool) {
    let dialed_address = crate::enroll::dialed_address(entry);
    if first_of_streak {
        info!(
            component = "ah-enrollment-pool",
            event = "executor_connect_attempt",
            enrollment = %name,
            dialed_address = %dialed_address,
            attempt,
            "connecting to the hub"
        );
    } else {
        tracing::debug!(
            component = "ah-enrollment-pool",
            event = "executor_connect_attempt",
            enrollment = %name,
            dialed_address = %dialed_address,
            attempt,
            "connecting to the hub again"
        );
    }
}

/// `enrollment_identity_expired` (specs/Fleet-Observability.md § 3.4): a
/// connect attempt found this enrollment's SVID expired, so it must be renewed
/// before the hub will accept it. WARN the first time an outage finds it
/// expired, DEBUG on the retries of the same outage.
fn log_identity_expired(name: &str, not_after_unix: i64, first_of_streak: bool) {
    let not_after = chrono::DateTime::from_timestamp(not_after_unix, 0)
        .map(|at| at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        .unwrap_or_else(|| not_after_unix.to_string());
    if first_of_streak {
        warn!(
            component = "ah-enrollment-pool",
            event = "enrollment_identity_expired",
            enrollment = %name,
            not_after = %not_after,
            "this enrollment's SVID has expired; renewing it before connecting"
        );
    } else {
        tracing::debug!(
            component = "ah-enrollment-pool",
            event = "enrollment_identity_expired",
            enrollment = %name,
            not_after = %not_after,
            "this enrollment's SVID is still expired"
        );
    }
}

/// When `identity` is next due for renewal, as a timer deadline; `None` when
/// the certificate cannot be read or does not expire (nothing to renew), or
/// when the time is too far off for the clock to hold.
async fn next_renewal_instant(
    identity: &crate::server::svid_renewal::RenewableIdentity,
) -> Option<tokio::time::Instant> {
    let due = identity.renew_at_unix().await.ok()??;
    let wait = u64::try_from(due.saturating_sub(chrono::Utc::now().timestamp())).unwrap_or(0);
    tokio::time::Instant::now().checked_add(Duration::from_secs(wait))
}

/// A future that completes at `at`, or never.
async fn sleep_until_renewal(at: Option<tokio::time::Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// Renew `identity`, tell the gateway on `conn`, and return when to renew
/// next: the renewed certificate's due time, or a retry
/// ([`crate::server::svid_renewal::RENEWAL_RETRY`]) after a failure. A
/// renewal the gateway does not adopt is still kept on disk: the next
/// reconnect presents it.
async fn renew_identity(
    name: &str,
    identity: &crate::server::svid_renewal::RenewableIdentity,
    conn: &quinn::Connection,
) -> Option<tokio::time::Instant> {
    match identity.renew().await {
        Ok(renewed) => {
            info!(
                component = "ah-enrollment-pool",
                enrollment = %name,
                serial = %renewed.serial_hex,
                not_after = renewed.not_after_unix,
                "renewed this enrollment's SVID"
            );
            if let Err(err) = crate::server::svid_renewal::announce(conn, &renewed.serial_hex).await
            {
                warn!(
                    component = "ah-enrollment-pool",
                    enrollment = %name,
                    error = %format!("{err:#}"),
                    "the gateway did not adopt the renewed SVID; the next reconnect presents it"
                );
            }
            next_renewal_instant(identity).await
        }
        Err(err) => {
            warn!(
                component = "ah-enrollment-pool",
                enrollment = %name,
                error = %format!("{err:#}"),
                retry_in_secs = crate::server::svid_renewal::RENEWAL_RETRY.as_secs(),
                "SVID renewal failed; will retry"
            );
            Some(tokio::time::Instant::now() + crate::server::svid_renewal::RENEWAL_RETRY)
        }
    }
}

/// Identity fields the in-VM daemon stamps onto its `Hello` message.
///
/// Derived from the bootstrap payload on disk (BI2 / LR3 path) when
/// available; otherwise falls back to the enrollment entry's `name`.
#[derive(Debug, Clone)]
struct HelloIdentity {
    executor_id: String,
    org_id: String,
    project_id: Option<String>,
}

/// SC21 E1+E2: pick the in-VM default workspace path. Tries the
/// SC21-baked agent-owned location first (`/Users/agent/agent-harbor`
/// on macOS, `/home/agent/agent-harbor` on Linux), then the SC19
/// admin-owned mirror, then `None` so the daemon's session-workdir map
/// still works on dev hosts.
fn pick_in_vm_default_cwd() -> Option<std::path::PathBuf> {
    #[cfg(target_os = "macos")]
    let candidates = [
        std::path::PathBuf::from("/Users/agent/agent-harbor"),
        std::path::PathBuf::from("/var/lib/ah/agent-harbor"),
    ];
    #[cfg(target_os = "linux")]
    let candidates = [
        std::path::PathBuf::from("/home/agent/agent-harbor"),
        std::path::PathBuf::from("/var/lib/ah/agent-harbor"),
    ];
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let candidates: [std::path::PathBuf; 0] = [];
    for path in candidates.iter() {
        if path.join(".git").exists() {
            return Some(path.clone());
        }
    }
    None
}

async fn derive_hello_identity(entry: &EnrollmentEntry) -> HelloIdentity {
    if let Some(path) = entry.bootstrap_source.as_ref() {
        match tokio::fs::read_to_string(path).await {
            Ok(raw) => match serde_json::from_str::<serde_json::Value>(&raw) {
                Ok(v) => {
                    let vm_id = v.get("vm_id").and_then(|s| s.as_str()).map(|s| s.to_string());
                    let org_id = persisted_org_id(&v).map(str::to_string);
                    let project_id = v
                        .get("project_id")
                        .and_then(|s| s.as_str())
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    if let (Some(vm_id), Some(org_id)) = (vm_id, org_id) {
                        return HelloIdentity {
                            executor_id: vm_id,
                            org_id,
                            project_id,
                        };
                    }
                }
                Err(err) => {
                    warn!(
                        component = "ah-enrollment-pool",
                        enrollment = %entry.name,
                        path = %path.display(),
                        error = %err,
                        "parse bootstrap.json for Hello identity failed; falling back to entry.name"
                    );
                }
            },
            Err(err) => {
                warn!(
                    component = "ah-enrollment-pool",
                    enrollment = %entry.name,
                    path = %path.display(),
                    error = %err,
                    "read bootstrap.json for Hello identity failed; falling back to entry.name"
                );
            }
        }
    }
    // Fallback: operator-edited enrollments.toml without BI2 wiring.
    HelloIdentity {
        executor_id: entry.name.clone(),
        org_id: entry.name.clone(),
        project_id: None,
    }
}

/// Read the authoritative organization from mutable bootstrap state.
///
/// Current writers keep the canonical wire spelling (`tenant_id`). A briefly
/// shipped writer added `org_id` beside the original carrier value; when both
/// are present, `org_id` is the server-authoritative value and must win during
/// stale-image migration.
fn persisted_org_id(value: &serde_json::Value) -> Option<&str> {
    value
        .get("org_id")
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.is_empty())
        .or_else(|| {
            value
                .get("tenant_id")
                .and_then(serde_json::Value::as_str)
                .filter(|value| !value.is_empty())
        })
}

/// How the access point answered this enrollment's `Hello`.
///
/// Separating "refused my identity" from "refused this attempt" is the whole
/// point: only the former is recoverable by re-running the §2.4.2 mint, and only
/// the latter is recoverable by retrying with what is already on disk. Getting
/// this wrong in either direction is a real failure — a missed refusal loops
/// forever against a revoked SVID, a spurious one burns the user's §2.4.5
/// rate-limit budget on a certificate they already hold.
#[derive(Debug, PartialEq, Eq)]
enum HelloOutcome {
    Accepted,
    IdentityRefused(String),
}

/// One enrollment's advertised feature inventory, kept across its reconnects.
///
/// The probes can take seconds (the network-egress probe alone allows 3 s, a
/// container probe shells out), and a reconnect after an access-point restart
/// must not wait for them (§6.7.1 reattach window). So only the FIRST `Hello`
/// waits for [`advertised_features`]; every later one sends the cached
/// inventory immediately and starts a background re-probe whose result the
/// next `Hello` carries. A capability installed, or withdrawn in the manifest,
/// is therefore advertised from the reconnect after the one that started the
/// re-probe (or at the next daemon start).
#[derive(Default)]
struct FeatureAdvertiser {
    cached: RwLock<Option<Vec<ah_domain_types::executor_features::FeatureDescriptor>>>,
    refreshing: std::sync::atomic::AtomicBool,
}

impl FeatureAdvertiser {
    /// The inventory to send in this connection's `Hello`.
    async fn for_hello(
        self: &Arc<Self>,
        name: &str,
    ) -> Vec<ah_domain_types::executor_features::FeatureDescriptor> {
        use std::sync::atomic::Ordering;
        let cached = self.cached.read().await.clone();
        let Some(cached) = cached else {
            let fresh = advertised_features(name).await;
            *self.cached.write().await = Some(fresh.clone());
            return fresh;
        };
        // At most one background re-probe at a time.
        if !self.refreshing.swap(true, Ordering::SeqCst) {
            let this = Arc::clone(self);
            let name = name.to_string();
            tokio::spawn(async move {
                let fresh = advertised_features(&name).await;
                *this.cached.write().await = Some(fresh);
                this.refreshing.store(false, Ordering::SeqCst);
            });
        }
        cached
    }
}

/// The executor-feature inventory this machine advertises at `Hello`
/// (Executor-Enrollment.md §6.8, Self-Hosted-Fleet.md §3.4).
///
/// Every probe the `ah-executor-features` library ships runs in parallel, each
/// bounded by its own timeout, so a hung probe delays the `Hello` by at most
/// that bound and never blocks it. The operator manifest
/// (`AH_EXECUTOR_FEATURES_MANIFEST`, else the platform default path) is then
/// merged on top: it can add features no probe detects and patch the health or
/// attributes of probed ones (e.g. withdraw a capability by marking it
/// `unavailable`).
///
/// Advertisement is best-effort by design: an unreadable or malformed manifest
/// is logged and the probed set is advertised alone, because refusing to
/// connect would take the executor out of the fleet over a capability list.
/// The OS probe always reports on Linux, macOS and Windows, so placement by
/// `os.*` works even with no manifest at all.
async fn advertised_features(
    name: &str,
) -> Vec<ah_domain_types::executor_features::FeatureDescriptor> {
    use ah_executor_features::{FeatureManifest, ProbeRunner, merge_with_manifest};

    let mut runner = ProbeRunner::new();
    runner.register_default_probes();
    let probed = runner.run_all().await;
    for (probe, error) in &probed.errored {
        info!(
            component = "ah-enrollment-pool",
            enrollment = %name,
            probe = %probe,
            error = %error,
            "feature probe failed; the feature is not advertised"
        );
    }
    let manifest = match FeatureManifest::load_default().await {
        Ok(manifest) => manifest,
        Err(err) => {
            warn!(
                component = "ah-enrollment-pool",
                enrollment = %name,
                error = %err,
                "executor features manifest is unusable; advertising probed features only"
            );
            FeatureManifest::default()
        }
    };
    // This executor answers `ResumeAgent` (Fleet-Session-Archive.md §5,
    // "Executor targeting"), and says so (`sessions.resume`, §6.8), so the hub
    // never places a continuation on an executor built before it. It joins the
    // discovered set before the manifest merge, so an operator's manifest
    // override can force-disable it like any probed feature.
    let mut probed_features = probed.features;
    let resume_feature = crate::server::archived_resume_executor::session_resume_feature();
    probed_features.retain(|feature| feature.name != resume_feature.name);
    probed_features.push(resume_feature);
    // It also delivers an `ExecuteAgent`'s assembled prompt
    // (Enabled-Practices EP2, `sessions.prompt_snapshot`), so the hub places a
    // session whose prompt it assembles here and never on an executor built
    // before the field, which would run the agent without it. Added the same
    // way, so a manifest override can withdraw it too.
    let prompt_feature = crate::server::in_vm_local_services::prompt_snapshot_feature();
    probed_features.retain(|feature| feature.name != prompt_feature.name);
    probed_features.push(prompt_feature);
    let merged = merge_with_manifest(probed_features, &manifest);
    if !merged.unmatched_overrides.is_empty() {
        warn!(
            component = "ah-enrollment-pool",
            enrollment = %name,
            unmatched = ?merged.unmatched_overrides,
            "executor features manifest overrides name features this host does not advertise"
        );
    }
    info!(
        component = "ah-enrollment-pool",
        enrollment = %name,
        features = ?merged.features.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(),
        "advertising executor features at Hello"
    );
    let mut features = merged.features;
    // An executor that is a device of the user's vault says which one, so a
    // launching device can seal a credential for it (Self-Hosted-Fleet M7,
    // "Launcher projection"). Only the device id is advertised.
    if let Some(vault_device) =
        crate::credentials::projection::vault_device_feature(&Default::default())
    {
        features.retain(|f| f.name != vault_device.name);
        features.push(vault_device);
    }
    // Whether the account this executor runs agent sessions as can become
    // root (Executor-Enrollment §3.1.1): an informational label that no
    // placement rule reads. Appended after the manifest merge, like the vault
    // device, so a manifest cannot rewrite it.
    let session_root =
        tokio::task::spawn_blocking(crate::server::session_root_probe::probe_session_root)
            .await
            .unwrap_or_else(|error| {
                ah_domain_types::executor_features::session_root::SessionRootReport::unknown(
                    None,
                    format!("the probe did not complete: {error}"),
                )
            });
    info!(
        component = "ah-enrollment-pool",
        enrollment = %name,
        access = session_root.access.as_str(),
        account = ?session_root.account,
        via = ?session_root.via,
        detail = ?session_root.detail,
        "reporting whether the session account can become root (informational)"
    );
    let session_root = session_root.to_feature();
    features.retain(|f| f.name != session_root.name);
    features.push(session_root);
    // How this executor runs its sessions (Executor-Enrollment §3.1.1, K2):
    // on the host itself until the guest-session runtime exists (K2c). Only a
    // managed-class issuance's shape is trusted (D4), and placement reads it
    // for nothing else; appended after the manifest merge so a manifest
    // cannot claim a guest runtime the daemon does not run.
    //
    // Batch K2c-2: a guest-mode host reports `guest` only when its guest
    // runtime is ready (its provisioner's probe passed), and withdraws what
    // it does not serve yet.
    //
    // This executor also understands `EndSession` (D8), so the gateway
    // delivers it the end of every session placed here (`sessions.end`).
    let (session_runtime, guest_config) = crate::server::guest_sessions::config::configured();
    let (_, readiness) =
        crate::server::guest_sessions::production_runtime(&session_runtime, &guest_config).await;
    crate::server::guest_sessions::apply_session_runtime_to_hello(
        &mut features,
        &session_runtime,
        readiness.as_ref(),
    );
    features
}

/// The `sessions.end` feature (Executor-Enrollment §6.8, Batch K2c-1): this
/// executor understands `EndSession`.
pub fn session_end_feature() -> ah_domain_types::executor_features::FeatureDescriptor {
    use ah_domain_types::executor_features::{
        FeatureDescriptor, FeatureHealth, FeatureName, FeatureScope,
    };
    FeatureDescriptor {
        name: FeatureName::new(ah_executor_control_proto::SESSION_END_FEATURE)
            .expect("sessions.end is a valid feature name"),
        version: ah_executor_control_proto::SESSION_END_FEATURE_VERSION.to_string(),
        attributes: std::collections::BTreeMap::new(),
        scope: FeatureScope::SystemWide,
        health: FeatureHealth::Available,
    }
}

/// The runner of task operations' programs for `entry`'s organization, with
/// the workflow commands its `operations-config` registers. A registry that
/// cannot be read is logged and replaced by an empty one: the executor still
/// runs `script` operations, and never advertises a workflow command it could
/// not verify.
fn operation_runner_for(
    name: &str,
    entry: &EnrollmentEntry,
) -> crate::server::operation_runner::OperationRunner {
    let registry = match entry.operations_config.as_deref() {
        None => ah_rest_server::operation_registry::OperationsConfig::default(),
        Some(path) => {
            match ah_rest_server::operation_registry::OperationsConfig::load_executor_registry(path)
            {
                Ok(registry) => registry,
                Err(error) => {
                    warn!(
                        component = "ah-enrollment-pool",
                        enrollment = %name,
                        %error,
                        "the enrollment's operations-config cannot be read; advertising no \
                         workflow commands"
                    );
                    ah_rest_server::operation_registry::OperationsConfig::default()
                }
            }
        }
    };
    crate::server::operation_runner::OperationRunner::for_this_process(Arc::new(registry))
}

/// How long the executor waits, after reading a refusing `HelloAck`, for the
/// gateway to close the connection with the code that names the refusal
/// (Executor-Enrollment §4.2.1). The gateway closes as soon as the executor
/// acknowledges the `HelloAck`, so this is a round trip in practice; the bound
/// only matters for a peer that never closes, and the supervisor backs off
/// after a failed handshake anyway.
const HUB_REFUSAL_CLOSE_WAIT: Duration = Duration::from_secs(2);

async fn send_hello_and_await_ack(
    name: &str,
    conn: &quinn::Connection,
    ident: &HelloIdentity,
    features: Vec<ah_domain_types::executor_features::FeatureDescriptor>,
) -> Result<HelloOutcome> {
    use ah_connectivity::control_messages::{AuthzContext, Hello};
    use anyhow::Context;

    let mut authz = AuthzContext::new(ident.org_id.clone());
    if let Some(project) = ident.project_id.as_deref() {
        authz = authz.with_project(project);
    }
    // Advertise the OS and architecture. `Hello.labels` is documented as
    // "Labels for task placement (OS, region, tags, etc.)" and `with_label` has
    // existed all along, but nothing populated it — so the access point learned
    // an executor's identity and never its platform, and a self-enrolled machine
    // could not be placed by `fleet.required_hosts` because the server had no OS
    // to record for it. The self-enroll body's `platform` is explicitly
    // informational ("the executor's real capabilities arrive over the
    // enrollment channel's `Hello`"), which is this message.
    let hello = Hello::new(ident.executor_id.clone(), authz)
        .with_label("os", std::env::consts::OS)
        .with_label("arch", std::env::consts::ARCH)
        // Self-Hosted-Fleet M4: the capabilities placement matches against.
        // Labels are display-only and not persisted; the feature inventory is
        // what the access point records (`executor_features`) and what
        // `--requires` / a task's `requires` are matched with.
        .with_features(features);
    let bytes = serde_json::to_vec(&ControlMessage::Hello(hello)).context("serialize Hello")?;

    let (mut send, mut recv) = conn.open_bi().await.context("open bidi control stream")?;
    send.write_all(&bytes).await.context("write Hello to control stream")?;
    send.finish().context("finish Hello send half")?;

    // Read the HelloAck reply until the access-point closes the send
    // half. The host-side `handle_executor_connection` calls
    // `send.finish()` after writing the ack, so a clean EOF on the
    // recv stream marks "ack delivered".
    let mut buf = Vec::with_capacity(512);
    let mut chunk = [0u8; 4096];
    loop {
        match recv.read(&mut chunk).await {
            Ok(Some(0)) => break,
            Ok(Some(n)) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.len() > 1024 * 1024 {
                    anyhow::bail!("HelloAck reply too large");
                }
            }
            Ok(None) => break,
            // Keep the `quinn::ReadError` in the chain rather than flattening
            // it into text: it carries the connection's close code and reason.
            Err(err) => return Err(anyhow::Error::new(err).context("read HelloAck reply")),
        }
    }
    if buf.is_empty() {
        anyhow::bail!("HelloAck reply was empty");
    }
    let msg: ControlMessage = serde_json::from_slice(&buf).context("deserialize HelloAck reply")?;
    match msg {
        ControlMessage::HelloAck(ack) if ack.authorized => {
            info!(
                component = "ah-enrollment-pool",
                enrollment = %name,
                org_id = %ack.org_id,
                "received HelloAck (authorized)"
            );
            Ok(HelloOutcome::Accepted)
        }
        ControlMessage::HelloAck(ack) => {
            let detail = ack.message.unwrap_or_else(|| "no detail".to_string());
            if ah_connectivity::control_messages::hello_ack_refused_for_svid(Some(&detail)) {
                return Ok(HelloOutcome::IdentityRefused(detail));
            }
            let rejected = format!("HelloAck rejected enrollment: {detail}");
            // A gateway closes a refused connection right after the executor
            // has read the refusing `HelloAck`, with a close code naming the
            // refusal (Executor-Enrollment §4.2.1). Wait for that close, briefly,
            // and keep it in the chain: the caller's `describe_error_chain`
            // renders and classifies it. An older gateway closes with code 0
            // when it drops the connection, which is just as quick.
            match tokio::time::timeout(HUB_REFUSAL_CLOSE_WAIT, conn.closed()).await {
                Ok(close) => Err(anyhow::Error::new(close).context(rejected)),
                Err(_) => Err(anyhow::anyhow!(rejected)),
            }
        }
        other => anyhow::bail!(
            "expected HelloAck reply, got {:?}",
            std::mem::discriminant(&other)
        ),
    }
}

// =============================================================================
// Account Limits AL17: executor → server limit reporting
// =============================================================================

/// How long one report may take before the round counts as failed (the
/// connection is up but the gateway does not answer).
const ACCOUNT_LIMITS_REPORT_TIMEOUT: Duration = Duration::from_secs(30);

/// The largest answer to a report the executor reads.
const ACCOUNT_LIMITS_REPORT_ANSWER_MAX_BYTES: usize = 64 * 1024;

/// Account Limits AL17 (`specs/Account-Limits-Dashboard.md` § Multi-device
/// synchronization, "Executor → server"): what an enrollment needs to report
/// the limit observations of the sessions it runs to its server.
///
/// The sessions' proxies record into this host's database
/// (`--account-limits-database`, sink (a)) under this host's device id. While
/// an enrollment is connected, a worker
/// ([`ah_rest_server::account_limits::sync::SyncWorker`], push only) sends
/// that device's observations numbered after the last acknowledgement, in
/// batches of at most 500, as [`ControlMessage::ReportAccountLimitObservations`]
/// on streams of the enrollment's SVID-authenticated connection. The server
/// stores them under the SVID's executor (`executor:<id>`), acknowledges each batch after
/// its commit with its estimate of this executor's clock skew, and the
/// worker moves the cursor (`account_limit_sync_cursors`, server id
/// `executor:<enrollment>`) only then: a report lost with its connection is
/// sent again on the next one, and the server stores a replayed observation
/// once. An executor that lost its database is told where the server's
/// numbering stands (`local_seq_conflict`) and renumbers above it.
///
/// [`ControlMessage::ReportAccountLimitObservations`]: ah_connectivity::control_messages::ControlMessage::ReportAccountLimitObservations
#[derive(Clone)]
pub struct AccountLimitsReporting {
    /// The database the sessions' proxies record into.
    pub database: Arc<ah_local_db::Database>,
    /// The organization of that database's rows (a device database's
    /// default).
    pub org_id: String,
    /// This host's device id: the device of the rows to report.
    pub device_id: String,
}

impl AccountLimitsReporting {
    /// Report the observations `device_id` recorded in `database`.
    pub fn new(database: Arc<ah_local_db::Database>, device_id: impl Into<String>) -> Self {
        Self {
            database,
            org_id: ah_local_db::DEFAULT_TENANT_ID.to_string(),
            device_id: device_id.into(),
        }
    }

    /// The reporting of this host: the executor's durable database (the
    /// daemon database, where its epoch fence lives and its sessions'
    /// proxies record) and this host's device id. `None` (logged) when
    /// either cannot be resolved: the executor then serves on and reports
    /// nothing.
    pub async fn for_this_host() -> Option<Self> {
        let device_id = match crate::daemon::account_limits_import::daemon_device_id() {
            Ok(device_id) => device_id,
            Err(error) => {
                warn!(
                    component = "ah-enrollment-pool",
                    error = %format!("{error:#}"),
                    "account limits: no device id; this executor reports no limit observations"
                );
                return None;
            }
        };
        let path = ah_server::recorder::default_daemon_db_path();
        if let Some(parent) = path.parent() {
            if let Err(error) = std::fs::create_dir_all(parent) {
                warn!(
                    component = "ah-enrollment-pool",
                    error = %error,
                    "account limits: no database directory; this executor reports no limit \
                     observations"
                );
                return None;
            }
        }
        match ah_local_db::Database::open_sqlite_path(&path, &Default::default()).await {
            Ok(database) => Some(Self::new(Arc::new(database), device_id)),
            Err(error) => {
                warn!(
                    component = "ah-enrollment-pool",
                    error = %error,
                    "account limits: the database does not open; this executor reports no limit \
                     observations"
                );
                None
            }
        }
    }

    /// The cursor name of enrollment `name`.
    fn server_id(name: &str) -> String {
        format!("executor:{name}")
    }

    /// Start the push-only worker for one connection of enrollment `name`.
    /// Dropping the handle stops it.
    fn spawn(
        &self,
        name: &str,
        conn: &quinn::Connection,
        executor_id: &str,
    ) -> ah_rest_server::account_limits::sync::SyncWorkerHandle {
        use ah_rest_server::account_limits::sync::{
            SyncStatusHandle, SyncTarget, SyncWorker, SyncWorkerDeps, TargetResolution,
            spawn_sync_worker,
        };
        let target = SyncTarget {
            server_id: Self::server_id(name),
            transport: Arc::new(QuicObservationsTransport {
                conn: conn.clone(),
                executor_id: executor_id.to_string(),
                not_served: std::sync::atomic::AtomicBool::new(false),
            }),
        };
        spawn_sync_worker(SyncWorker::new(SyncWorkerDeps {
            database: self.database.clone(),
            org_id: self.org_id.clone(),
            device_id: self.device_id.clone(),
            targets: Arc::new(move || TargetResolution::Target(target.clone())),
            clock: Arc::new(|| chrono::Utc::now().timestamp_millis()),
            // Nobody reads an executor's state: it shows no dashboard.
            status: SyncStatusHandle::default(),
            // Milestone AL39: an executor holds no registry and runs no
            // scheduler, so it pushes its windows and its credential facts
            // only.
            members: None,
        }))
    }
}

/// The executor's reports, over one enrollment connection.
struct QuicObservationsTransport {
    conn: quinn::Connection,
    executor_id: String,
    /// Set once this connection's gateway showed that it stores no reports
    /// ([`ReportAnswer::NotServed`]). Every later round then waits for the
    /// connection to end instead of asking again; the next connection asks
    /// afresh (it may reach an upgraded gateway).
    not_served: std::sync::atomic::AtomicBool,
}

/// How a gateway answered one report stream.
#[derive(Debug, PartialEq)]
enum ReportAnswer {
    /// An answer to the report (boxed: a control message is large).
    Answer(Box<ControlMessage>),
    /// The gateway takes no reports on this connection. Either it closed the
    /// stream without an answer (a gateway older than AL17 cannot decode the
    /// message and only finishes the stream), or it answered `unavailable`
    /// (no database, or a database login that may not store account limits,
    /// such as the hosted `ah_executor_gateway`). Asked again on the same
    /// connection it answers the same every round, and both sides would log
    /// it each time.
    NotServed,
}

/// Read the bytes a gateway answered a report with.
fn decode_report_answer(answer: &[u8]) -> Result<ReportAnswer> {
    use ah_executor_control_proto::account_limits::UNAVAILABLE_CODE;
    use anyhow::Context as _;
    if answer.is_empty() {
        return Ok(ReportAnswer::NotServed);
    }
    let message =
        serde_json::from_slice::<ControlMessage>(answer).context("decode the report's answer")?;
    Ok(match message {
        ControlMessage::AccountLimitObservationsRefused(refused)
            if refused.code == UNAVAILABLE_CODE =>
        {
            ReportAnswer::NotServed
        }
        other => ReportAnswer::Answer(Box::new(other)),
    })
}

#[async_trait]
impl ah_rest_server::account_limits::sync::SyncTransport for QuicObservationsTransport {
    async fn post_batch(
        &self,
        _device_id: &str,
        batch: &ah_rest_api_contract::AccountLimitObservationsBatch,
    ) -> std::result::Result<
        ah_rest_api_contract::AccountLimitObservationsAck,
        ah_rest_server::account_limits::sync::SyncError,
    > {
        use ah_executor_control_proto::account_limits::{
            BAD_REQUEST_CODE, EXECUTOR_MISMATCH_CODE, LOCAL_SEQ_CONFLICT_CODE, UNAVAILABLE_CODE,
        };
        use ah_rest_server::account_limits::sync::SyncError;
        use std::sync::atomic::Ordering;
        if self.not_served.load(Ordering::Relaxed) {
            self.conn.closed().await;
            return Err(SyncError::Unreachable);
        }
        let report = ah_executor_control_proto::ReportAccountLimitObservations {
            executor_id: self.executor_id.clone(),
            batch: serde_json::to_value(batch)
                .map_err(|error| SyncError::Local(format!("encode the batch: {error}")))?,
        };
        let answer = tokio::time::timeout(
            ACCOUNT_LIMITS_REPORT_TIMEOUT,
            report_account_limit_observations(&self.conn, &report),
        )
        .await
        .map_err(|_| SyncError::Unreachable)?
        .map_err(|error| {
            tracing::debug!(
                component = "ah-enrollment-pool",
                error = %format!("{error:#}"),
                "account limits: the report did not reach the server"
            );
            SyncError::Unreachable
        })?;
        let answer = match answer {
            ReportAnswer::Answer(answer) => *answer,
            ReportAnswer::NotServed => {
                if !self.not_served.swap(true, Ordering::Relaxed) {
                    info!(
                        component = "ah-enrollment-pool",
                        executor_id = %self.executor_id,
                        "account limits: this gateway stores no limit observations (an older \
                         version, or no account-limits store); not reporting on this connection"
                    );
                }
                // The round waits here until the connection ends, and the
                // worker stops with it; nothing is asked again meanwhile.
                self.conn.closed().await;
                return Err(SyncError::Unreachable);
            }
        };
        match answer {
            ControlMessage::AccountLimitObservationsReported(reported) => {
                Ok(ah_rest_api_contract::AccountLimitObservationsAck {
                    acked_through_seq: reported.acked_through_seq,
                    clock_skew_ms: reported.clock_skew_ms,
                    accepted: reported.accepted,
                })
            }
            ControlMessage::AccountLimitObservationsRefused(refused) => {
                match (refused.code.as_str(), refused.resume_after_seq) {
                    (LOCAL_SEQ_CONFLICT_CODE, Some(resume_after_seq)) => {
                        Err(SyncError::SequenceTaken { resume_after_seq })
                    }
                    (code, _) => Err(SyncError::Refused {
                        // The REST status of the same answer, for the log.
                        status: match code {
                            BAD_REQUEST_CODE => 400,
                            EXECUTOR_MISMATCH_CODE => 403,
                            UNAVAILABLE_CODE => 503,
                            _ => 500,
                        },
                        device_identity: code == EXECUTOR_MISMATCH_CODE,
                    }),
                }
            }
            other => Err(SyncError::Local(format!(
                "unexpected answer {:?}",
                std::mem::discriminant(&other)
            ))),
        }
    }

    async fn pull(
        &self,
        _changed_since: Option<i64>,
    ) -> std::result::Result<
        ah_rest_api_contract::AccountLimitsSyncWindows,
        ah_rest_server::account_limits::sync::SyncError,
    > {
        // Never called: `pulls` is false.
        Err(ah_rest_server::account_limits::sync::SyncError::NotConfigured)
    }

    fn pulls(&self) -> bool {
        false
    }
}

/// Send `report` on a fresh stream of `conn` and read the gateway's answer.
async fn report_account_limit_observations(
    conn: &quinn::Connection,
    report: &ah_executor_control_proto::ReportAccountLimitObservations,
) -> Result<ReportAnswer> {
    use anyhow::Context as _;
    let (mut send, mut recv) = conn.open_bi().await.context("open a report stream")?;
    let encoded = serde_json::to_vec(&ControlMessage::ReportAccountLimitObservations(
        report.clone(),
    ))
    .context("encode the report")?;
    send.write_all(&encoded).await.context("send the report")?;
    send.finish().context("finish the report")?;
    let answer = recv
        .read_to_end(ACCOUNT_LIMITS_REPORT_ANSWER_MAX_BYTES)
        .await
        .context("read the report's answer")?;
    decode_report_answer(&answer)
}

#[cfg(test)]
mod report_answer_tests {
    use super::*;
    use ah_executor_control_proto::account_limits::{
        AccountLimitObservationsRefused, AccountLimitObservationsReported, INTERNAL_CODE,
        UNAVAILABLE_CODE,
    };

    fn encoded(message: ControlMessage) -> Vec<u8> {
        serde_json::to_vec(&message).expect("encode")
    }

    /// A gateway that cannot take reports (an older one closes the stream
    /// unanswered; one without an account-limits store answers
    /// `unavailable`) is told apart from every other answer, so the executor
    /// stops asking it on that connection. An `internal` failure may pass and
    /// is retried; an acknowledgement is an answer.
    #[test]
    #[serial_test::parallel(env)]
    fn a_gateway_that_takes_no_reports_is_told_apart() {
        assert_eq!(
            decode_report_answer(b"").expect("empty"),
            ReportAnswer::NotServed
        );
        assert_eq!(
            decode_report_answer(&encoded(ControlMessage::AccountLimitObservationsRefused(
                AccountLimitObservationsRefused::new(UNAVAILABLE_CODE)
            )))
            .expect("unavailable"),
            ReportAnswer::NotServed
        );
        let internal = ControlMessage::AccountLimitObservationsRefused(
            AccountLimitObservationsRefused::new(INTERNAL_CODE),
        );
        assert_eq!(
            decode_report_answer(&encoded(internal.clone())).expect("internal"),
            ReportAnswer::Answer(Box::new(internal))
        );
        let reported =
            ControlMessage::AccountLimitObservationsReported(AccountLimitObservationsReported {
                acked_through_seq: 4,
                clock_skew_ms: 0,
                accepted: Vec::new(),
            });
        assert_eq!(
            decode_report_answer(&encoded(reported.clone())).expect("reported"),
            ReportAnswer::Answer(Box::new(reported))
        );
        assert!(decode_report_answer(b"{not json").is_err());
    }
}

// =============================================================================
// Production connector
// =============================================================================

/// Production connector wiring: load identity via
/// [`ah_identity_provider::IdentityProvider`], build a `quinn`
/// `ClientConfig`, dial the remote, and (in a follow-up milestone)
/// send `Hello`.
///
/// M14 finishes the path:
///
/// 1. Read the per-enrollment identity material from the `EnrollmentEntry`
///    (either a SPIFFE socket or `identity-cert` / `identity-key` PEM
///    paths). Bootstrap-token redemption — the optional step when no
///    identity material has been minted yet — is a documented operator
///    workflow (`ah login --bootstrap-token …`) that runs out
///    of band; the daemon's per-enrollment task only ever dials with
///    existing material.
///
/// 2. Build a `rustls::ClientConfig` from the
///    `IdentityProvider::load()` output. The CA root used to verify
///    the access point is read from the `--server-ca` field on the
///    enrollment entry (when present); otherwise the system root store
///    is consulted.
///
/// 3. Dial through the connector's one shared `quinn::Endpoint::client(…)`
///    (one UDP socket for the whole process, bound on first use), with
///    this enrollment's own client config. QUIC's built-in connection
///    migration handles short blips transparently. The endpoint is
///    never created per attempt: that leaked a socket per reconnect.
///
/// 4. The daemon's `drive_connection` loop owns the post-handshake
///    work (heartbeat, AHR push (QC1), pull-RPC dispatch (M15)).
pub mod production_connector {
    use std::sync::atomic::{AtomicBool, Ordering};

    use ah_enroll_config::{EnrollmentEntry, IdentityProviderKind};
    use ah_identity_provider::{FilesIdentityProvider, IdentityProvider, PeerPolicy};
    use anyhow::Context;
    use quinn::Endpoint;
    use rustls::pki_types::ServerName;

    use super::*;

    /// Sentinel error tag the connector raises when the identity
    /// provider reports a revoked SVID. The supervisor checks for
    /// this prefix (and via [`Connector::last_error_is_revoked`])
    /// to decide whether to keep retrying or exit gracefully.
    pub const REVOKED_TAG: &str = "svid_revoked";

    /// How long a QUIC handshake to the fleet endpoint may take before the
    /// attempt fails and is retried with the pool's back-off
    /// (specs/Fleet-Observability.md FOBS-AREQ12, 15 s by default). Without a
    /// bound, a handshake to an address that drops every packet waited for
    /// QUIC's idle timeout: an executor hung for six hours.
    pub const QUIC_HANDSHAKE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

    /// The setting that changes [`QUIC_HANDSHAKE_TIMEOUT`] machine-wide
    /// (specs/Configuration.md, `network.quic-handshake-timeout`).
    pub const QUIC_HANDSHAKE_TIMEOUT_POINTER: &str = "/network/quic-handshake-timeout";

    /// The longest handshake bound the setting may give: an hour, well under
    /// the executor control transport's six-hour QUIC idle timeout, which
    /// would otherwise fail the dial first (and unlogged), and far from the
    /// values a deadline cannot be computed for, which `tokio::time::timeout`
    /// treats as no deadline at all.
    pub const MAX_QUIC_HANDSHAKE_TIMEOUT: std::time::Duration =
        std::time::Duration::from_secs(3600);

    /// The handshake bound `config` sets, else [`QUIC_HANDSHAKE_TIMEOUT`].
    ///
    /// The value is a duration in the configuration syntax (`20s`, `1m`, a
    /// bare number of seconds), and must be positive. One that is not is
    /// logged as an error and the default kept, as the daemon treats its
    /// other malformed host keys; one above [`MAX_QUIC_HANDSHAKE_TIMEOUT`] is
    /// logged and capped. A typo never leaves a dial unbounded.
    pub fn handshake_timeout_from(config: &serde_json::Value) -> std::time::Duration {
        let Some(raw) = config.pointer(QUIC_HANDSHAKE_TIMEOUT_POINTER) else {
            return QUIC_HANDSHAKE_TIMEOUT;
        };
        let parsed = match raw {
            serde_json::Value::String(text) => {
                ah_config_types::duration::parse_config_duration(text)
                    .map_err(|error| error.to_string())
            }
            serde_json::Value::Number(number) => number
                .as_u64()
                .map(std::time::Duration::from_secs)
                .ok_or_else(|| "not a whole number of seconds".to_string()),
            _ => Err("not a duration".to_string()),
        };
        match parsed {
            Ok(timeout) if timeout > MAX_QUIC_HANDSHAKE_TIMEOUT => {
                tracing::error!(
                    component = "ah-enrollment-pool",
                    key = "network.quic-handshake-timeout",
                    value = %raw,
                    max_ms = u64::try_from(MAX_QUIC_HANDSHAKE_TIMEOUT.as_millis()).unwrap_or(u64::MAX),
                    "capping a QUIC handshake timeout longer than its maximum"
                );
                MAX_QUIC_HANDSHAKE_TIMEOUT
            }
            Ok(timeout) if !timeout.is_zero() => timeout,
            outcome => {
                let reason = outcome.err().unwrap_or_else(|| "must be positive".to_string());
                tracing::error!(
                    component = "ah-enrollment-pool",
                    key = "network.quic-handshake-timeout",
                    value = %raw,
                    reason = %reason,
                    default_ms = u64::try_from(QUIC_HANDSHAKE_TIMEOUT.as_millis()).unwrap_or(u64::MAX),
                    "ignoring an invalid QUIC handshake timeout; the default stands"
                );
                QUIC_HANDSHAKE_TIMEOUT
            }
        }
    }

    /// The whole-dial bound ([`PoolConfig::connect_timeout`]) a handshake
    /// bound of `handshake` needs: at least [`DEFAULT_CONNECT_TIMEOUT`], and
    /// 15 s longer than the handshake for the work a dial does before it
    /// (loading the identity, redeeming a bootstrap token, resolving the
    /// address), so an unanswered handshake usually fails at its own bound
    /// and is the one logged (`executor_handshake_timed_out`). A dial whose
    /// earlier steps are slow can still reach this bound first.
    pub fn connect_timeout_covering(handshake: std::time::Duration) -> std::time::Duration {
        DEFAULT_CONNECT_TIMEOUT.max(handshake.saturating_add(std::time::Duration::from_secs(15)))
    }

    /// Await a QUIC handshake for at most `timeout`. A handshake that gets no
    /// answer in time fails, so the caller retries it, and is logged at WARN
    /// (`executor_handshake_timed_out`) with the address that was dialed.
    pub async fn bounded_handshake(
        connecting: quinn::Connecting,
        timeout: std::time::Duration,
        enrollment: &str,
        dialed_address: &str,
    ) -> Result<quinn::Connection> {
        match tokio::time::timeout(timeout, connecting).await {
            Ok(connected) => connected.context("QUIC handshake"),
            Err(_) => {
                warn!(
                    component = "ah-enrollment-pool",
                    event = "executor_handshake_timed_out",
                    enrollment = %enrollment,
                    dialed_address = %dialed_address,
                    timeout_ms = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
                    "the QUIC handshake got no answer in time; retrying"
                );
                anyhow::bail!(
                    "QUIC handshake to {dialed_address} timed out after {} ms",
                    timeout.as_millis()
                )
            }
        }
    }

    /// Production connector. Production wiring: file/SPIFFE identity
    /// provider + real QUIC dial. The stub the M10 daemon installed
    /// has been replaced (M14) by this real connector.
    ///
    /// Holds an internal `last_revoked` flag so the supervisor loop
    /// can short-circuit retries via
    /// [`Connector::last_error_is_revoked`].
    pub struct ProductionConnector {
        last_revoked: AtomicBool,
        /// The one QUIC client endpoint (one UDP socket) every dial of this
        /// connector goes through, for every enrollment and every reconnect.
        /// Bound on first use, not in [`Self::new`], because `Endpoint::client`
        /// needs a running Tokio runtime. A fresh endpoint per attempt, never
        /// closed, leaked a UDP socket per reconnect until a host ran out of
        /// ephemeral ports (issues/2026-11-14-the-enrollment-pool-leaks-a-quic-udp-socket-per-reconnect.org).
        endpoint: std::sync::Mutex<Option<Endpoint>>,
        /// How long one QUIC handshake may take ([`QUIC_HANDSHAKE_TIMEOUT`]
        /// unless configured).
        handshake_timeout: std::time::Duration,
    }

    impl ProductionConnector {
        /// A connector with the default handshake bound.
        pub fn new() -> Self {
            Self::with_handshake_timeout(QUIC_HANDSHAKE_TIMEOUT)
        }

        /// A connector whose handshakes give up after `handshake_timeout`.
        pub fn with_handshake_timeout(handshake_timeout: std::time::Duration) -> Self {
            Self {
                last_revoked: AtomicBool::new(false),
                endpoint: std::sync::Mutex::new(None),
                handshake_timeout,
            }
        }

        /// A connector with the handshake bound this host configures
        /// (`network.quic-handshake-timeout`, from the host's own layers:
        /// system, user, environment; never a workspace's). Read once, when
        /// the daemon builds its pool, so a change takes a daemon restart.
        pub fn from_host_configuration() -> Self {
            Self::with_handshake_timeout(handshake_timeout_from(
                &crate::server::executor_workspace::host_configuration(),
            ))
        }

        /// The bound this connector puts on each handshake.
        pub fn handshake_timeout(&self) -> std::time::Duration {
            self.handshake_timeout
        }

        /// The shared client endpoint, bound on first use. A bind failure is
        /// returned (and retried on the next attempt, under the pool's
        /// backoff) rather than cached.
        fn shared_endpoint(&self) -> Result<Endpoint> {
            let mut guard = self
                .endpoint
                .lock()
                .map_err(|_| anyhow::anyhow!("the QUIC client endpoint lock is poisoned"))?;
            if let Some(endpoint) = guard.as_ref() {
                return Ok(endpoint.clone());
            }
            let endpoint = Endpoint::client("0.0.0.0:0".parse().unwrap())
                .context("bind QUIC client endpoint")?;
            *guard = Some(endpoint.clone());
            Ok(endpoint)
        }
    }

    impl Default for ProductionConnector {
        fn default() -> Self {
            Self::new()
        }
    }

    impl ProductionConnector {
        /// One QUIC dial, through the shared endpoint with this dial's own
        /// client config (each enrollment has its own identity). The returned
        /// connection keeps the endpoint's socket alive for as long as it lives;
        /// a failed attempt leaves nothing behind.
        async fn dial(
            &self,
            client_config: quinn::ClientConfig,
            addr: std::net::SocketAddr,
            server_name: &str,
            enrollment: &str,
        ) -> Result<quinn::Connection> {
            let endpoint = self.shared_endpoint()?;
            let connecting = match endpoint.connect_with(client_config, addr, server_name) {
                Ok(connecting) => connecting,
                Err(error) => {
                    // An endpoint that has stopped (its driver died) or run out of
                    // connection ids can never dial again. Forget it so the next
                    // attempt binds a fresh socket, as every attempt did before the
                    // endpoint was shared; the pool's backoff retries meanwhile.
                    if matches!(
                        error,
                        quinn::ConnectError::EndpointStopping | quinn::ConnectError::CidsExhausted
                    ) {
                        if let Ok(mut slot) = self.endpoint.lock() {
                            *slot = None;
                        }
                    }
                    return Err(anyhow::Error::new(error).context("initiate QUIC connect"));
                }
            };
            bounded_handshake(
                connecting,
                self.handshake_timeout,
                enrollment,
                &addr.to_string(),
            )
            .await
        }
    }

    #[async_trait]
    impl Connector for ProductionConnector {
        async fn connect(&self, entry: &EnrollmentEntry) -> Result<quinn::Connection> {
            // M14: build an IdentityProvider per `entry.identity_provider`.
            //
            // Only `Files` is wired here for M14 — the `Spiffe` path
            // needs the `spiffe` crate's `WorkloadApiClient` and ships
            // alongside M15's pull-RPC work. Operators using SPIFFE
            // still get a clear error pointing them at the
            // not-yet-supported message.
            let materials = match entry.identity_provider {
                IdentityProviderKind::Files => {
                    let cert_path = entry
                        .identity_cert
                        .as_ref()
                        .context("identity-cert path required for `files` provider")?
                        .clone();
                    let key_path = entry
                        .identity_key
                        .as_ref()
                        .context("identity-key path required for `files` provider")?
                        .clone();
                    let provider =
                        FilesIdentityProvider::new(cert_path, key_path, None, PeerPolicy::WebPki);
                    match provider.load().await {
                        Ok(m) => m,
                        Err(err) => {
                            // Identity-provider errors that smell like
                            // "revoked" map onto the daemon's graceful
                            // shutdown path. We check the lower-case
                            // message for the well-known marker
                            // strings; the actual SPIRE / file-IDP error
                            // shape is opaque so we err on inclusive
                            // matching here.
                            let msg = err.to_string().to_lowercase();
                            let revoked = msg.contains("revoked") || msg.contains("expired");
                            self.last_revoked.store(revoked, Ordering::SeqCst);
                            return Err(anyhow::anyhow!(
                                "identity load failed for '{}': {}",
                                entry.name,
                                err
                            ));
                        }
                    }
                }
                IdentityProviderKind::Spiffe => {
                    // LR4: in-VM bootstrap chain. When the entry has
                    // `bootstrap_source` set (the BI2 path), redeem the
                    // bundled JWT at the access-point's
                    // `/api/v1/executors/enroll` endpoint and persist
                    // the returned SVID to disk. On subsequent
                    // reconnects the files already exist and we skip
                    // straight to the Files-mode load.
                    let bootstrap_source = entry.bootstrap_source.as_ref().ok_or_else(|| {
                        anyhow::anyhow!(
                            "M14: SPIFFE identity provider for enrollment '{}' has no \
                             bootstrap_source; the SPIFFE workload-API path is not yet \
                             wired in the production connector. Use \
                             identity-provider=files with cert/key paths for now.",
                            entry.name
                        )
                    })?;
                    let identity_dir =
                        identity_dir_for_bootstrap_source(bootstrap_source, &entry.name)?;
                    let cert_path = identity_dir.join("cert.pem");
                    let key_path = identity_dir.join("key.pem");
                    let ca_path = identity_dir.join("ca.pem");
                    if !cert_path.exists() {
                        redeem_bootstrap_jwt(
                            bootstrap_source,
                            &entry.remote_server,
                            &identity_dir,
                            &cert_path,
                            &key_path,
                            &ca_path,
                        )
                        .await
                        .with_context(|| {
                            format!("LR4: redeem bootstrap JWT for enrollment '{}'", entry.name)
                        })?;
                    }
                    // A crash after the SVID rename but before bootstrap-token
                    // scrubbing leaves a valid identity and a consumed secret.
                    // Every reconnect repairs that narrow window before loading
                    // the certificate, so the token cannot persist indefinitely.
                    remove_consumed_bootstrap_token_if_present(bootstrap_source)
                        .await
                        .with_context(|| {
                            format!(
                                "LR4: scrub consumed bootstrap token for enrollment '{}'",
                                entry.name
                            )
                        })?;
                    let provider = FilesIdentityProvider::new(
                        cert_path.clone(),
                        key_path.clone(),
                        Some(ca_path.clone()),
                        PeerPolicy::WebPki,
                    );
                    match provider.load().await {
                        Ok(m) => m,
                        Err(err) => {
                            let msg = err.to_string().to_lowercase();
                            let revoked = msg.contains("revoked") || msg.contains("expired");
                            self.last_revoked.store(revoked, Ordering::SeqCst);
                            return Err(anyhow::anyhow!(
                                "LR4: identity load failed for '{}' after JWT redemption: {}",
                                entry.name,
                                err
                            ));
                        }
                    }
                }
                IdentityProviderKind::Vault => {
                    // SC20 Phase 3.E: dispatch to the Vault PKI provider.
                    // The entry must carry the four `identity-vault-*`
                    // fields written by `ah login
                    // --identity-provider vault` (see
                    // crates/ah-enroll-config/src/lib.rs).
                    use ah_identity_provider::vault_provider::{
                        VaultAuthMethod, VaultIdentityProvider,
                    };
                    let vault_addr = entry
                        .identity_vault_addr
                        .as_deref()
                        .context("identity-vault-addr required for `vault` provider")?;
                    let pki_mount = entry.identity_vault_mount.as_deref().unwrap_or("pki");
                    let role = entry
                        .identity_vault_role
                        .as_deref()
                        .context("identity-vault-role required for `vault` provider")?;
                    let token = entry
                        .identity_vault_token
                        .clone()
                        .context(
                            "identity-vault-token required for `vault` provider \
                             (SC20: a future patch will accept AppRole / k8s auth via dedicated fields)",
                        )?;
                    // Peer policy: WebPKI by default; SAN allowlists are
                    // wired in a follow-up commit once the access-point
                    // SAN is configurable.
                    let provider = VaultIdentityProvider::new(
                        vault_addr,
                        pki_mount,
                        role,
                        VaultAuthMethod::Token { token },
                        entry.name.clone(),
                        PeerPolicy::WebPki,
                    );
                    match provider.load().await {
                        Ok(m) => m,
                        Err(err) => {
                            let msg = err.to_string().to_lowercase();
                            let revoked = msg.contains("revoked") || msg.contains("expired");
                            self.last_revoked.store(revoked, Ordering::SeqCst);
                            return Err(anyhow::anyhow!(
                                "SC20: Vault identity load failed for '{}': {}",
                                entry.name,
                                err
                            ));
                        }
                    }
                }
                IdentityProviderKind::Exec => {
                    // SC20 Phase 3.F: dispatch to the Exec provider.
                    // The entry must carry `identity-exec-command`
                    // (a shell-style splittable command line).
                    use ah_identity_provider::exec_provider::{
                        DEFAULT_EXEC_REFRESH_INTERVAL, DEFAULT_EXEC_TIMEOUT, ExecIdentityProvider,
                    };
                    let cmdline = entry
                        .identity_exec_command
                        .as_deref()
                        .context("identity-exec-command required for `exec` provider")?;
                    let parts = shell_words::split(cmdline).context(
                        "failed to parse identity-exec-command with shell-style splitting",
                    )?;
                    let (command, args) = parts
                        .split_first()
                        .context("identity-exec-command must include an executable")?;
                    // SAN allowlist is required by the exec provider;
                    // derive a minimal DNS allowlist from the remote_server
                    // hostname so the provider's load() doesn't reject the
                    // policy. Operators that want stricter SAN pinning
                    // should set identity-vault-token-style additional
                    // fields in a follow-up.
                    let host = parse_remote_target(&entry.remote_server)
                        .map(|t| t.host)
                        .unwrap_or_else(|_| {
                            entry
                                .remote_server
                                .trim_start_matches("https://")
                                .trim_start_matches("http://")
                                .split('/')
                                .next()
                                .unwrap_or("")
                                .split(':')
                                .next()
                                .unwrap_or("")
                                .to_string()
                        });
                    let provider = ExecIdentityProvider::new(
                        command,
                        args.to_vec(),
                        DEFAULT_EXEC_REFRESH_INTERVAL,
                        DEFAULT_EXEC_TIMEOUT,
                        PeerPolicy::SanAllowlist {
                            allowed_dns: vec![host],
                            allowed_uris: Vec::new(),
                        },
                    );
                    match provider.load().await {
                        Ok(m) => m,
                        Err(err) => {
                            let msg = err.to_string().to_lowercase();
                            let revoked = msg.contains("revoked") || msg.contains("expired");
                            self.last_revoked.store(revoked, Ordering::SeqCst);
                            return Err(anyhow::anyhow!(
                                "SC20: Exec identity load failed for '{}': {}",
                                entry.name,
                                err
                            ));
                        }
                    }
                }
            };

            // Reset the revoked flag now that we have fresh materials;
            // it'll get set again if a subsequent rotation fails.
            self.last_revoked.store(false, Ordering::SeqCst);

            // Build the rustls client config from the loaded materials.
            // Peer-policy validation happens inside `materials.peer_policy`
            // — for M14 we use WebPKI (chain verification only); the
            // SAN-allowlist policy is wired in a follow-up milestone
            // once the access-point's SPIFFE-ID is configurable here.
            let mut tls = rustls::ClientConfig::builder()
                .with_root_certificates(materials.ca_roots.clone())
                .with_client_auth_cert(materials.cert_chain.clone(), materials.key.clone_key())
                .context("build rustls client config from identity provider")?;
            tls.alpn_protocols = vec![b"hq-29".to_vec()];
            let quic = quinn::crypto::rustls::QuicClientConfig::try_from(tls)
                .context("convert rustls config to quic client config")?;
            let mut client_config = quinn::ClientConfig::new(Arc::new(quic));
            client_config
                .transport_config(ah_executor_control_proto::executor_control_transport_config());

            // SC3: prefer `entry.fleet_url` when present so the QUIC
            // dial targets the fleet endpoint (the consolidated
            // `ah server start` runs REST on a TCP port and fleet
            // QUIC on a separate UDP port). The pre-SC3 fallback to
            // `entry.remote_server` keeps deployments that
            // co-locate both endpoints working unchanged.
            let dial_target = entry.fleet_url.as_deref().unwrap_or(&entry.remote_server);
            let target = parse_remote_target(dial_target)
                .with_context(|| format!("parse fleet QUIC target `{}`", dial_target))?;
            let server_name = target.host.clone();

            let _ = ServerName::try_from(server_name.clone())
                .context("invalid TLS ServerName from remote_server")?;
            self.dial(
                client_config,
                target.addr,
                &server_name,
                entry.name.as_str(),
            )
            .await
        }

        fn last_error_is_revoked(&self) -> bool {
            self.last_revoked.load(Ordering::SeqCst)
        }
    }

    /// Resolved remote-server URL.
    struct RemoteTarget {
        addr: std::net::SocketAddr,
        host: String,
    }

    fn parse_remote_target(raw: &str) -> Result<RemoteTarget> {
        use std::net::ToSocketAddrs;
        let stripped = raw.trim_start_matches("https://").trim_start_matches("http://");
        let (host_part, _path) = match stripped.find('/') {
            Some(idx) => stripped.split_at(idx),
            None => (stripped, ""),
        };
        let mut addrs = host_part
            .to_socket_addrs()
            .with_context(|| format!("resolve `{}`", host_part))?;
        let addr = addrs.next().context("no addresses resolved")?;
        let host = host_part.split(':').next().unwrap_or("localhost").to_string();
        Ok(RemoteTarget { addr, host })
    }

    pub(crate) fn identity_dir_for_bootstrap_source(
        bootstrap_source: &std::path::Path,
        enrollment_name: &str,
    ) -> Result<std::path::PathBuf> {
        let parent = bootstrap_source.parent().ok_or_else(|| {
            anyhow::anyhow!(
                "bootstrap_source `{}` has no parent dir",
                bootstrap_source.display()
            )
        })?;
        if parent.file_name().and_then(|name| name.to_str()) == Some("enrollment-daemon") {
            return Ok(parent.join(enrollment_name));
        }
        // Pre-staging images pointed directly at the specified transient
        // handoff. Preserve that one canonical compatibility case while
        // treating every other parent as the configured service stateDir.
        if bootstrap_source == std::path::Path::new("/var/lib/ah/bootstrap.json") {
            return Ok(parent.join("enrollment-daemon").join(enrollment_name));
        }
        Ok(parent.join(enrollment_name))
    }

    async fn persist_authoritative_bootstrap_identity(
        bootstrap_path: &std::path::Path,
        original: &serde_json::Value,
        vm_id: &str,
        org_id: &str,
        project_id: Option<&str>,
        retain_token: bool,
    ) -> Result<()> {
        let mut updated = original.clone();
        let root = updated.as_object_mut().context("bootstrap.json root must be an object")?;
        root.insert(
            "vm_id".to_string(),
            serde_json::Value::String(vm_id.to_string()),
        );
        // `BootstrapPayload` serializes the stable v1 wire spelling as
        // `tenant_id`. Do not retain the short-lived `org_id` alias beside it:
        // serde correctly rejects both aliases as a duplicate field on the
        // next bootstrap run.
        root.insert(
            "tenant_id".to_string(),
            serde_json::Value::String(org_id.to_string()),
        );
        root.remove("org_id");
        match project_id {
            Some(project_id) => {
                root.insert(
                    "project_id".to_string(),
                    serde_json::Value::String(project_id.to_string()),
                );
            }
            None => {
                root.remove("project_id");
            }
        }
        if !retain_token {
            if let Some(enrollment) =
                root.get_mut("enrollment").and_then(serde_json::Value::as_object_mut)
            {
                enrollment.remove("token");
            }
        }

        let parent = bootstrap_path.parent().ok_or_else(|| {
            anyhow::anyhow!(
                "bootstrap path `{}` has no parent directory",
                bootstrap_path.display()
            )
        })?;
        let tmp = parent.join(format!(
            ".bootstrap.json.{}.tmp",
            uuid::Uuid::new_v4().simple()
        ));
        let mut encoded = serde_json::to_vec(&updated).context("serialize bootstrap identity")?;
        encoded.push(b'\n');
        let persist_result = async {
            use tokio::io::AsyncWriteExt;

            let mut options = tokio::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                options.mode(0o600);
            }
            let mut file =
                options.open(&tmp).await.with_context(|| format!("create {}", tmp.display()))?;
            file.write_all(&encoded)
                .await
                .with_context(|| format!("write {}", tmp.display()))?;
            file.sync_all().await.with_context(|| format!("fsync {}", tmp.display()))?;
            drop(file);

            tokio::fs::rename(&tmp, bootstrap_path).await.with_context(|| {
                format!("rename {} -> {}", tmp.display(), bootstrap_path.display())
            })?;
            #[cfg(unix)]
            tokio::fs::File::open(parent)
                .await
                .with_context(|| format!("open parent directory {}", parent.display()))?
                .sync_all()
                .await
                .with_context(|| format!("fsync parent directory {}", parent.display()))?;
            Ok(())
        }
        .await;
        if persist_result.is_err() {
            let _ = tokio::fs::remove_file(&tmp).await;
        }
        persist_result
    }

    async fn remove_consumed_bootstrap_token_if_present(
        bootstrap_path: &std::path::Path,
    ) -> Result<()> {
        let raw = tokio::fs::read_to_string(bootstrap_path)
            .await
            .with_context(|| format!("read {}", bootstrap_path.display()))?;
        let parsed: serde_json::Value = serde_json::from_str(&raw)
            .with_context(|| format!("parse {}", bootstrap_path.display()))?;
        let has_token = parsed.pointer("/enrollment/token").is_some();
        let has_legacy_org_alias = parsed.get("org_id").is_some();
        if !has_token && !has_legacy_org_alias {
            return Ok(());
        }
        let org_id = persisted_org_id(&parsed)
            .context("cannot remove bootstrap token before authoritative tenant is persisted")?;
        let vm_id = parsed
            .get("vm_id")
            .and_then(serde_json::Value::as_str)
            .filter(|value| !value.is_empty())
            .context("cannot remove bootstrap token before authoritative vm_id is persisted")?;
        let project_id = parsed.get("project_id").and_then(serde_json::Value::as_str);
        persist_authoritative_bootstrap_identity(
            bootstrap_path,
            &parsed,
            vm_id,
            org_id,
            project_id,
            false,
        )
        .await
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct ValidatedEnrollmentIdentity {
        vm_id: String,
        org_id: String,
        project_id: Option<String>,
    }

    /// Bind a successful response to the exact identity scope of the submitted
    /// single-use token. The local enrollment name never participates in this
    /// decision: it is only a profile/routing key on the executor host.
    fn validate_enrollment_response_identity(
        body: &serde_json::Value,
        token_identity: &BootstrapTokenIdentity,
    ) -> Result<ValidatedEnrollmentIdentity> {
        let response_vm_id = body
            .get("vm_id")
            .and_then(serde_json::Value::as_str)
            .filter(|value| !value.is_empty())
            .context("enrollment response missing vm_id")?;
        anyhow::ensure!(
            response_vm_id == token_identity.vm_id,
            "enrollment response vm_id mismatch: token bound `{}`, got `{response_vm_id}`",
            token_identity.vm_id
        );

        let response_org_id = compatible_org_id(body, "enrollment response")?;
        anyhow::ensure!(
            response_org_id == token_identity.org_id,
            "enrollment response organization mismatch: token bound `{}`, got `{response_org_id}`",
            token_identity.org_id
        );

        let response_project_id = match body.get("project_id") {
            None | Some(serde_json::Value::Null) => None,
            Some(serde_json::Value::String(project_id)) if !project_id.is_empty() => {
                Some(project_id.as_str())
            }
            Some(serde_json::Value::String(_)) => {
                anyhow::bail!("enrollment response `project_id` must be non-empty when present")
            }
            Some(_) => anyhow::bail!("enrollment response `project_id` must be a string or null"),
        };
        anyhow::ensure!(
            response_project_id == token_identity.project_id.as_deref(),
            "enrollment response project mismatch: token bound {:?}, got {:?}",
            token_identity.project_id,
            response_project_id
        );

        let spiffe_id = body
            .get("spiffe_id")
            .and_then(serde_json::Value::as_str)
            .filter(|value| !value.is_empty())
            .context("enrollment response missing spiffe_id")?;
        let spiffe = url::Url::parse(spiffe_id).context("parse enrollment response spiffe_id")?;
        let expected_path = format!("/ah/executor/{}", token_identity.vm_id);
        anyhow::ensure!(
            spiffe.scheme() == "spiffe"
                && spiffe.host_str().is_some_and(|host| !host.is_empty())
                && spiffe.username().is_empty()
                && spiffe.password().is_none()
                && spiffe.query().is_none()
                && spiffe.fragment().is_none()
                && spiffe.path() == expected_path,
            "enrollment response spiffe_id `{spiffe_id}` is not bound to token executor `{}`",
            token_identity.vm_id
        );

        Ok(ValidatedEnrollmentIdentity {
            vm_id: response_vm_id.to_string(),
            org_id: response_org_id.to_string(),
            project_id: response_project_id.map(str::to_string),
        })
    }

    /// Create `path` as a fresh inode with exactly `mode`, then write
    /// `contents` into it.
    ///
    /// Both properties are load-bearing for the redemption path, which
    /// persists a PEM **private key** into a directory whose traversability
    /// depends on how the deployment provisioned the enclosing state tree:
    ///
    /// * The inode is created *with* its final permissions (the `O_CREAT`
    ///   mode argument), never created loose and tightened afterwards. A
    ///   `write()`-then-`chmod()` sequence leaves the key readable to every
    ///   local user for the whole window between the two syscalls, because
    ///   the creating `open()` applies the process umask (commonly `0022`,
    ///   yielding `0644`).
    /// * `create_new(true)` is `O_CREAT | O_EXCL`, which by POSIX never
    ///   follows a symlink and never adopts an existing inode. A temporary
    ///   path pre-planted by another local user therefore cannot redirect
    ///   key material somewhere of their choosing, and cannot donate its own
    ///   looser mode to our write. See
    ///   <https://pubs.opengroup.org/onlinepubs/9699919799/functions/open.html>.
    ///
    /// The temporary names are deterministic (`cert.pem.tmp` and friends) so
    /// that a crash-looping daemon reclaims one known leftover per file
    /// instead of littering the identity dir with unbounded unique temps.
    /// The cost is that a run which died between create and rename would
    /// otherwise wedge every later attempt on `EEXIST`, so a leftover
    /// *regular* file is unlinked first. That reclaim stays fail-closed: an
    /// attacker who wins the race between the unlink and the exclusive
    /// create can only make the create fail, never make it follow a symlink.
    /// Anything that is not a regular file — a symlink, a directory, a FIFO
    /// — is refused outright rather than unlinked, so this never deletes a
    /// path whose meaning it does not own.
    pub(crate) async fn write_identity_material(
        path: &std::path::Path,
        contents: &str,
        mode: u32,
    ) -> Result<(), anyhow::Error> {
        use tokio::io::AsyncWriteExt as _;

        match tokio::fs::symlink_metadata(path).await {
            Ok(meta) if meta.file_type().is_file() => {
                tokio::fs::remove_file(path).await.with_context(|| {
                    format!("reclaim stale temporary file `{}`", path.display())
                })?;
            }
            Ok(meta) => {
                let kind = if meta.file_type().is_symlink() {
                    "a symlink"
                } else if meta.is_dir() {
                    "a directory"
                } else {
                    "not a regular file"
                };
                anyhow::bail!(
                    "refusing to write identity material to `{}`: it already exists and is {kind}",
                    path.display()
                );
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("stat temporary path `{}`", path.display()));
            }
        }

        let mut options = tokio::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(mode);
        #[cfg(not(unix))]
        let _ = mode;
        let mut file = options
            .open(path)
            .await
            .with_context(|| format!("exclusively create `{}`", path.display()))?;
        file.write_all(contents.as_bytes())
            .await
            .with_context(|| format!("write `{}`", path.display()))?;
        file.sync_all().await.with_context(|| format!("sync `{}`", path.display()))?;
        Ok(())
    }

    /// The HTTP client an enrollment daemon talks to its server's enrollment
    /// endpoint with: the bootstrap redemption and the SVID renewal
    /// (`crate::server::svid_renewal`).
    ///
    /// It trusts the system roots plus the CA the server's catalog entry names
    /// (`ca_cert_file`, see `ah_rest_client::trust`) and nothing else: there is
    /// no switch that disables certificate verification (the former
    /// `AH_INSECURE_TLS` toggle was removed, operator decision 2026-11-21). A
    /// hub with an internal or self-signed certificate is trusted by
    /// registering its CA file in the catalog entry.
    pub(crate) fn enrollment_http_client(server: &str) -> Result<reqwest::Client, anyhow::Error> {
        ah_rest_client::trust::client_builder(server)
            .timeout(std::time::Duration::from_secs(30))
            .connect_timeout(std::time::Duration::from_secs(10))
            .build()
            .context("build reqwest client")
    }

    /// LR4 JWT redemption: read the BI2-staged bootstrap payload,
    /// POST its JWT to the access point's
    /// `/api/v1/executors/enroll` endpoint, and persist the returned
    /// SVID (cert + key + CA root) to disk so subsequent reconnects
    /// can load it through `FilesIdentityProvider`.
    ///
    /// The single-use jti is consumed on the server side; if the
    /// daemon restarts before this function finishes writing the
    /// files, the next attempt will fail with `token_already_used`.
    /// That is acceptable for LR4 — the launcher will reissue.
    pub(super) async fn redeem_bootstrap_jwt(
        bootstrap_path: &std::path::Path,
        remote_server: &str,
        identity_dir: &std::path::Path,
        cert_path: &std::path::Path,
        key_path: &std::path::Path,
        ca_path: &std::path::Path,
    ) -> Result<(), anyhow::Error> {
        use serde_json::Value;
        let raw = tokio::fs::read_to_string(bootstrap_path)
            .await
            .with_context(|| format!("read bootstrap.json `{}`", bootstrap_path.display()))?;
        let parsed: Value = serde_json::from_str(&raw)
            .with_context(|| format!("parse bootstrap.json `{}`", bootstrap_path.display()))?;
        let token = parsed
            .pointer("/enrollment/token")
            .and_then(|v| v.as_str())
            .context("bootstrap.json has no enrollment.token (JWT)")?
            .to_string();
        let token_identity = decode_bootstrap_token_identity(&token)
            .context("decode executor identity from enrollment token")?;
        let staged_vm_id = parsed
            .pointer("/vm_id")
            .and_then(|v| v.as_str())
            .context("bootstrap.json has no vm_id")?
            .to_string();
        // Check before POSTing: a mismatched staged payload must not consume the
        // single-use token and strand the executor without identity material.
        anyhow::ensure!(
            staged_vm_id == token_identity.vm_id,
            "bootstrap vm_id mismatch: token bound `{}`, staged `{staged_vm_id}`",
            token_identity.vm_id
        );

        // Server URL is `http(s)://host:port`; tolerate trailing /.
        let base = remote_server.trim_end_matches('/');
        let url = format!("{}/api/v1/executors/enroll", base);

        let client = enrollment_http_client(base)?;
        let resp = client
            .post(&url)
            .json(&serde_json::json!({
                "method": "jwt_token",
                "proof": { "token": token },
                "vm_id": token_identity.vm_id,
            }))
            .send()
            .await
            .with_context(|| format!("POST {}", url))?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            anyhow::bail!("POST {} -> HTTP {}: {}", url, status, body);
        }
        let body: Value = resp
            .json()
            .await
            .with_context(|| format!("decode enrollment response from {}", url))?;
        let cert_pem = body
            .get("cert_pem")
            .and_then(|v| v.as_str())
            .context("enrollment response missing cert_pem")?;
        let key_pem = body
            .get("key_pem")
            .and_then(|v| v.as_str())
            .context("enrollment response missing key_pem")?;
        let ca_cert_pem = body
            .get("ca_cert_pem")
            .and_then(|v| v.as_str())
            .context("enrollment response missing ca_cert_pem")?;
        let authoritative_identity = validate_enrollment_response_identity(&body, &token_identity)?;
        // Persist the server-authoritative tenant before making the SVID live.
        // The gateway validates this Hello claim against the exact certificate
        // serial, so a cleartext or operator-supplied tenant can never authorize
        // a connection.
        persist_authoritative_bootstrap_identity(
            bootstrap_path,
            &parsed,
            &authoritative_identity.vm_id,
            &authoritative_identity.org_id,
            authoritative_identity.project_id.as_deref(),
            true,
        )
        .await
        .context("persist authoritative executor identity")?;

        tokio::fs::create_dir_all(identity_dir)
            .await
            .with_context(|| format!("create identity dir `{}`", identity_dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // `create_dir_all` applies the process umask, so a stock `0022`
            // umask publishes the directory that holds the executor's
            // private key as world-traversable `0755`. Tighten it to `0700`
            // while it is still empty — before any key material lands in it
            // — matching the mode the unattended `ah login` already gives its
            // per-enrollment state dirs (see `enroll::write_bootstrap_source`
            // and `fleet::write_bootstrap_source`).
            tokio::fs::set_permissions(identity_dir, std::fs::Permissions::from_mode(0o700))
                .await
                .with_context(|| format!("chmod 0700 {}", identity_dir.display()))?;
        }
        // Write to a tempfile + rename so a crash mid-write leaves no
        // half-populated cert/key on disk. `rename` carries the temporary
        // inode's mode across, so the modes requested here are the modes the
        // published `cert.pem` / `key.pem` / `ca.pem` end up with; nothing
        // chmods them afterwards.
        let tmp_cert = cert_path.with_extension("pem.tmp");
        let tmp_key = key_path.with_extension("pem.tmp");
        let tmp_ca = ca_path.with_extension("pem.tmp");
        write_identity_material(&tmp_cert, cert_pem, 0o644).await?;
        write_identity_material(&tmp_key, key_pem, 0o600).await?;
        write_identity_material(&tmp_ca, ca_cert_pem, 0o644).await?;
        tokio::fs::rename(&tmp_cert, cert_path)
            .await
            .with_context(|| format!("rename {} -> {}", tmp_cert.display(), cert_path.display()))?;
        tokio::fs::rename(&tmp_key, key_path)
            .await
            .with_context(|| format!("rename {} -> {}", tmp_key.display(), key_path.display()))?;
        tokio::fs::rename(&tmp_ca, ca_path)
            .await
            .with_context(|| format!("rename {} -> {}", tmp_ca.display(), ca_path.display()))?;
        persist_authoritative_bootstrap_identity(
            bootstrap_path,
            &parsed,
            &authoritative_identity.vm_id,
            &authoritative_identity.org_id,
            authoritative_identity.project_id.as_deref(),
            false,
        )
        .await
        .context("remove consumed bootstrap token")?;
        tracing::info!(
            cert_path = %cert_path.display(),
            "LR4: redeemed bootstrap JWT and persisted SVID"
        );
        Ok(())
    }

    /// Regression tests for the QUIC UDP-socket leak (issue
    /// `2026-11-14-the-enrollment-pool-leaks-a-quic-udp-socket-per-reconnect`).
    ///
    /// Why no mocks: the sockets are the thing under test, so these run the real
    /// [`ProductionConnector::dial`] against a real loopback `quinn` server and
    /// count the process's real socket file descriptors in `/proc/self/fd`. Linux
    /// only because that is where the fd table is readable and where the incident
    /// happened (ephemeral-UDP-port exhaustion starved DNS). Each test is its own
    /// process under nextest, so the fd count is not disturbed by other tests.
    #[cfg(all(test, target_os = "linux"))]
    mod endpoint_leak_tests {
        use std::sync::Arc;

        use super::ProductionConnector;

        /// Redials much larger than any slack below: a per-dial leak shows up as
        /// roughly this many sockets.
        const REDIALS: usize = 60;
        /// Sockets the process may gain across all redials (one shared client
        /// endpoint, plus slack for runtime internals).
        const SLACK: usize = 6;

        fn socket_fd_count() -> usize {
            std::fs::read_dir("/proc/self/fd")
                .expect("read /proc/self/fd")
                .filter_map(Result::ok)
                .filter_map(|e| std::fs::read_link(e.path()).ok())
                .filter(|t| t.to_string_lossy().starts_with("socket:"))
                .count()
        }

        struct Pki {
            ca_roots: rustls::RootCertStore,
            server_cert: rustls::pki_types::CertificateDer<'static>,
            server_key: rustls::pki_types::PrivateKeyDer<'static>,
        }

        fn pki(ca_cn: &str) -> Pki {
            let mut ca_params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
            ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
            ca_params.distinguished_name.push(rcgen::DnType::CommonName, ca_cn);
            let ca_key = rcgen::KeyPair::generate().unwrap();
            let ca = ca_params.self_signed(&ca_key).unwrap();
            let leaf_key = rcgen::KeyPair::generate().unwrap();
            let leaf = rcgen::CertificateParams::new(vec!["localhost".to_string()])
                .unwrap()
                .signed_by(&leaf_key, &ca, &ca_key)
                .unwrap();
            let mut ca_roots = rustls::RootCertStore::empty();
            ca_roots.add(ca.der().clone()).unwrap();
            Pki {
                ca_roots,
                server_cert: leaf.der().clone(),
                server_key: rustls::pki_types::PrivateKeyDer::try_from(leaf_key.serialize_der())
                    .unwrap(),
            }
        }

        fn client_config(roots: rustls::RootCertStore) -> quinn::ClientConfig {
            let mut tls = rustls::ClientConfig::builder()
                .with_root_certificates(roots)
                .with_no_client_auth();
            tls.alpn_protocols = vec![b"hq-29".to_vec()];
            quinn::ClientConfig::new(Arc::new(
                quinn::crypto::rustls::QuicClientConfig::try_from(tls).unwrap(),
            ))
        }

        /// A hub that completes every handshake and then drops the connection:
        /// the flapping-hub shape that drove the incident's reconnect storm.
        fn flapping_hub(pki: &Pki) -> (quinn::Endpoint, std::net::SocketAddr) {
            let mut tls = rustls::ServerConfig::builder()
                .with_no_client_auth()
                .with_single_cert(vec![pki.server_cert.clone()], pki.server_key.clone_key())
                .unwrap();
            tls.alpn_protocols = vec![b"hq-29".to_vec()];
            let cfg = quinn::ServerConfig::with_crypto(Arc::new(
                quinn::crypto::rustls::QuicServerConfig::try_from(tls).unwrap(),
            ));
            let server = quinn::Endpoint::server(cfg, "127.0.0.1:0".parse().unwrap()).unwrap();
            let addr = server.local_addr().unwrap();
            let accepting = server.clone();
            tokio::spawn(async move {
                while let Some(incoming) = accepting.accept().await {
                    if let Ok(conn) = incoming.await {
                        conn.close(1u32.into(), b"hub flapping");
                    }
                }
            });
            (server, addr)
        }

        /// Many reconnects to a hub that accepts then drops each connection must
        /// not grow the process's socket count with the number of reconnects.
        #[tokio::test]
        async fn reconnects_to_a_flapping_hub_keep_the_socket_count_bounded() {
            let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
            let pki = pki("Hub CA");
            let (_hub, addr) = flapping_hub(&pki);
            let connector = ProductionConnector::new();
            let before = socket_fd_count();
            for _ in 0..REDIALS {
                let conn = connector
                    .dial(client_config(pki.ca_roots.clone()), addr, "localhost", "t")
                    .await
                    .expect("the flapping hub accepts the handshake");
                drop(conn);
            }
            let grown = socket_fd_count().saturating_sub(before);
            assert!(
                grown <= SLACK,
                "{REDIALS} reconnects grew the process by {grown} sockets (limit {SLACK}): \
                 each reconnect leaks its QUIC client UDP socket"
            );
        }

        /// A hub whose certificate the daemon does not trust fails every
        /// handshake; failed attempts must not accumulate sockets either.
        #[tokio::test]
        async fn failed_handshakes_keep_the_socket_count_bounded() {
            let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
            let hub_pki = pki("Hub CA");
            let other_pki = pki("Some other CA");
            let (_hub, addr) = flapping_hub(&hub_pki);
            let connector = ProductionConnector::new();
            let before = socket_fd_count();
            for _ in 0..REDIALS {
                connector
                    .dial(
                        client_config(other_pki.ca_roots.clone()),
                        addr,
                        "localhost",
                        "t",
                    )
                    .await
                    .expect_err("an untrusted hub certificate fails the handshake");
            }
            let grown = socket_fd_count().saturating_sub(before);
            assert!(
                grown <= SLACK,
                "{REDIALS} failed dials grew the process by {grown} sockets (limit {SLACK})"
            );
        }
    }

    #[cfg(test)]
    mod handshake_tests {
        use std::sync::Arc;
        use std::time::{Duration, Instant};

        use super::bounded_handshake;

        /// A QUIC handshake to an address that never answers (a UDP socket that is
        /// bound but never read: the packets are dropped, as on the unreachable
        /// fleet URL an executor dialed for six hours) fails at the bound, so the
        /// pool retries it, instead of waiting for QUIC's idle timeout.
        #[tokio::test]
        async fn an_unanswered_handshake_fails_at_its_bound() {
            let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
            let silent = std::net::UdpSocket::bind("127.0.0.1:0").expect("bind a silent socket");
            let addr = silent.local_addr().unwrap();
            let crypto = rustls::ClientConfig::builder()
                .with_root_certificates(rustls::RootCertStore::empty())
                .with_no_client_auth();
            let client = quinn::ClientConfig::new(Arc::new(
                quinn::crypto::rustls::QuicClientConfig::try_from(crypto).expect("client config"),
            ));
            let mut endpoint =
                quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).expect("client endpoint");
            endpoint.set_default_client_config(client);
            let connecting = endpoint.connect(addr, "localhost").expect("initiate the dial");
            let bound = Duration::from_millis(400);
            let started = Instant::now();
            // The guard only stops a hung test; the bound must fire long before.
            let outcome = tokio::time::timeout(
                Duration::from_secs(10),
                bounded_handshake(connecting, bound, "test-enrollment", &addr.to_string()),
            )
            .await
            .expect("the handshake is bounded, not left to QUIC's idle timeout");
            let elapsed = started.elapsed();
            let error = outcome.expect_err("an unanswered handshake fails");
            assert!(
                format!("{error:#}").contains("timed out"),
                "the error says the handshake timed out: {error:#}"
            );
            assert!(
                elapsed >= bound && elapsed < Duration::from_secs(5),
                "{elapsed:?}"
            );
            drop(silent);
        }

        /// `network.quic-handshake-timeout` changes the bound; an absent,
        /// malformed or zero value keeps the 15 s default.
        #[test]
        fn the_handshake_bound_is_the_configured_one_or_15_seconds() {
            use super::{QUIC_HANDSHAKE_TIMEOUT, handshake_timeout_from};
            use serde_json::json;
            let set = |value: serde_json::Value| {
                handshake_timeout_from(&json!({"network": {"quic-handshake-timeout": value}}))
            };
            assert_eq!(QUIC_HANDSHAKE_TIMEOUT, Duration::from_secs(15));
            assert_eq!(handshake_timeout_from(&json!({})), QUIC_HANDSHAKE_TIMEOUT);
            assert_eq!(
                handshake_timeout_from(&serde_json::Value::Null),
                QUIC_HANDSHAKE_TIMEOUT
            );
            assert_eq!(set(json!("40s")), Duration::from_secs(40));
            assert_eq!(set(json!("2m")), Duration::from_secs(120));
            assert_eq!(set(json!(5)), Duration::from_secs(5));
            for invalid in [json!("0s"), json!(0), json!("soon"), json!(-3), json!(true)] {
                assert_eq!(set(invalid.clone()), QUIC_HANDSHAKE_TIMEOUT, "{invalid}");
            }
            // Too long to be meant, or to be computed as a deadline: capped.
            for huge in [json!("2h"), json!(9_999_999_999_999u64)] {
                assert_eq!(
                    set(huge.clone()),
                    super::MAX_QUIC_HANDSHAKE_TIMEOUT,
                    "{huge}"
                );
            }
            assert_eq!(set(json!("1h")), Duration::from_secs(3600));
        }

        /// The whole dial outlasts the handshake, so a long configured bound
        /// is not cut short by the pool's own timeout.
        #[test]
        fn the_dial_bound_covers_a_long_handshake_bound() {
            use super::connect_timeout_covering;
            use crate::server::enrollment_pool::DEFAULT_CONNECT_TIMEOUT;
            assert_eq!(
                connect_timeout_covering(Duration::from_secs(15)),
                DEFAULT_CONNECT_TIMEOUT
            );
            assert!(connect_timeout_covering(Duration::from_secs(60)) > Duration::from_secs(60));
        }

        /// The connector dials with the bound it was built with, so a
        /// configured bound is the one an unanswered handshake fails at.
        #[tokio::test]
        async fn the_connector_fails_an_unanswered_handshake_at_its_configured_bound() {
            let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
            let silent = std::net::UdpSocket::bind("127.0.0.1:0").expect("bind a silent socket");
            let addr = silent.local_addr().unwrap();
            let crypto = rustls::ClientConfig::builder()
                .with_root_certificates(rustls::RootCertStore::empty())
                .with_no_client_auth();
            let client = quinn::ClientConfig::new(Arc::new(
                quinn::crypto::rustls::QuicClientConfig::try_from(crypto).expect("client config"),
            ));
            let bound = Duration::from_millis(400);
            let connector = super::ProductionConnector::with_handshake_timeout(bound);
            assert_eq!(connector.handshake_timeout(), bound);
            let started = Instant::now();
            let outcome = tokio::time::timeout(
                Duration::from_secs(10),
                connector.dial(client, addr, "localhost", "test-enrollment"),
            )
            .await
            .expect("the dial is bounded by the configured handshake bound");
            let elapsed = started.elapsed();
            let error = outcome.expect_err("an unanswered handshake fails");
            assert!(
                format!("{error:#}").contains("timed out after 400 ms"),
                "{error:#}"
            );
            assert!(
                elapsed >= bound && elapsed < Duration::from_secs(5),
                "{elapsed:?}"
            );
            drop(silent);
        }
    }

    #[cfg(test)]
    mod tests {
        #[cfg(unix)]
        use ah_process_output::ReliableOutput;
        use std::path::{Path, PathBuf};

        use super::{
            identity_dir_for_bootstrap_source, persist_authoritative_bootstrap_identity,
            redeem_bootstrap_jwt, remove_consumed_bootstrap_token_if_present,
            validate_enrollment_response_identity,
        };
        use crate::enroll::bootstrap_token::BootstrapTokenIdentity;

        struct TestLog {
            path: PathBuf,
            file: std::fs::File,
        }

        impl TestLog {
            fn new(name: &str) -> Self {
                use std::io::Write as _;

                let stamp = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .expect("system time")
                    .as_nanos();
                let dir = PathBuf::from("target/test-logs/ah-cli/enrollment-pool");
                std::fs::create_dir_all(&dir).expect("create enrollment test log dir");
                let path = dir.join(format!("{name}-{}-{stamp}.log", std::process::id()));
                let mut file = std::fs::File::create(&path).expect("create enrollment test log");
                writeln!(file, "test={name}").expect("write enrollment test log header");
                Self { path, file }
            }

            fn record(&mut self, message: impl AsRef<str>) {
                use std::io::Write as _;

                writeln!(self.file, "{}", message.as_ref()).expect("write enrollment test log");
            }
        }

        impl Drop for TestLog {
            fn drop(&mut self) {
                if std::thread::panicking() {
                    use std::io::Write as _;

                    let _ = self.file.flush();
                    let size = std::fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
                    let _ = writeln!(
                        std::io::stderr(),
                        "test log available at {} ({} bytes)",
                        self.path.display(),
                        size
                    );
                }
            }
        }

        fn bootstrap_token(identity: &BootstrapTokenIdentity) -> String {
            use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};

            let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256","typ":"JWT"}"#);
            let payload = URL_SAFE_NO_PAD.encode(
                serde_json::to_vec(&serde_json::json!({
                    "iss": "ah-enrollment",
                    "aud": "ah-executors-enroll",
                    "exp": 2_000_000_000_i64,
                    "iat": 1_999_999_000_i64,
                    "jti": identity.jti,
                    "vm_id": identity.vm_id,
                    "org_id": identity.org_id,
                    "project_id": identity.project_id,
                }))
                .expect("serialize bootstrap claims"),
            );
            format!("{header}.{payload}.test-signature")
        }

        fn token_identity() -> BootstrapTokenIdentity {
            BootstrapTokenIdentity {
                vm_id: "byo-9f80f2fc51521691-gha-32583074998-1".to_string(),
                org_id: "org-production".to_string(),
                project_id: Some("project-from-server".to_string()),
                jti: "single-use-http-test".to_string(),
            }
        }

        fn valid_enrollment_response(identity: &BootstrapTokenIdentity) -> serde_json::Value {
            serde_json::json!({
                "cert_pem": "test-cert",
                "key_pem": "test-key",
                "ca_cert_pem": "test-ca",
                "spiffe_id": format!("spiffe://exec.agent-harbor.test/ah/executor/{}", identity.vm_id),
                "org_id": identity.org_id,
                "project_id": "project-from-server",
                "vm_id": identity.vm_id,
            })
        }

        #[test]
        #[serial_test::parallel(env)]
        fn bootstrap_redeemed_identity_dir_uses_enrollment_state_tree() {
            let dir =
                identity_dir_for_bootstrap_source(Path::new("/var/lib/ah/bootstrap.json"), "vm-1")
                    .expect("identity dir");
            assert_eq!(dir, Path::new("/var/lib/ah/enrollment-daemon/vm-1"));

            let custom = identity_dir_for_bootstrap_source(
                Path::new("/tmp/ah/enrollment-daemon/bootstrap.json"),
                "vm-2",
            )
            .expect("custom identity dir");
            assert_eq!(custom, Path::new("/tmp/ah/enrollment-daemon/vm-2"));

            let custom_state_dir = identity_dir_for_bootstrap_source(
                Path::new("/srv/ah-state/bootstrap.json"),
                "vm-3",
            )
            .expect("custom stateDir identity dir");
            assert_eq!(custom_state_dir, Path::new("/srv/ah-state/vm-3"));
        }

        #[tokio::test]
        #[serial_test::parallel(env)]
        async fn redeemed_bootstrap_atomically_persists_inside_service_state_directory() {
            let tmp = tempfile::tempdir().expect("tempdir");
            let state_dir = tmp.path().join("var-lib-ah").join("enrollment-daemon");
            tokio::fs::create_dir_all(&state_dir)
                .await
                .expect("create service state directory");
            let path = state_dir.join("bootstrap.json");
            let original = serde_json::json!({
                "schema_version": 1,
                "vm_id": "byo-physical-id",
                "tenant_id": "tenant-from-carrier",
                "project_id": "project-from-carrier",
                "creator": {
                    "ssh_authorized_key": "",
                    "ssh_user": "agent",
                    "purpose": "test"
                },
                "enrollment": {
                    "server_url": "https://access-point.example.com",
                    "server_spiffe_id": "spiffe://example.test/ah/server",
                    "server_tls_pin_sha256": "00",
                    "method": "jwt_token",
                    "token": "single-use-secret"
                }
            });
            tokio::fs::write(&path, serde_json::to_vec(&original).unwrap()).await.unwrap();

            persist_authoritative_bootstrap_identity(
                &path,
                &original,
                "byo-authoritative-id",
                "tenant-from-server",
                Some("project-from-server"),
                true,
            )
            .await
            .expect("persist identity");

            remove_consumed_bootstrap_token_if_present(&path)
                .await
                .expect("scrub consumed token after identity is durable");

            let persisted: serde_json::Value = serde_json::from_slice(
                &tokio::fs::read(&path).await.expect("read persisted bootstrap"),
            )
            .expect("parse persisted bootstrap");
            assert_eq!(persisted["vm_id"], "byo-authoritative-id");
            assert_eq!(persisted["tenant_id"], "tenant-from-server");
            assert!(
                persisted.get("org_id").is_none(),
                "mutable state must retain only the canonical tenant_id spelling"
            );
            assert_eq!(persisted["project_id"], "project-from-server");
            assert!(persisted["enrollment"].get("token").is_none());
            let typed: ah_cloud_bootstrap::BootstrapPayload =
                serde_json::from_value(persisted.clone())
                    .expect("authoritative state remains readable as a bootstrap payload");
            assert_eq!(typed.org_id, "tenant-from-server");
            assert_eq!(typed.project_id, "project-from-server");
            assert!(typed.enrollment.token.is_none());
            assert_eq!(path.parent(), Some(state_dir.as_path()));
            let mut entries = tokio::fs::read_dir(&state_dir).await.expect("read state dir");
            let mut names = Vec::new();
            while let Some(entry) = entries.next_entry().await.expect("read state entry") {
                names.push(entry.file_name());
            }
            assert_eq!(
                names,
                vec![std::ffi::OsString::from("bootstrap.json")],
                "atomic persistence must not leave sibling temporary files behind"
            );

            // Idempotent reconnect repair: a post-SVID/pre-scrub crash can run
            // cleanup again without changing the authoritative identity.
            remove_consumed_bootstrap_token_if_present(&path)
                .await
                .expect("idempotent token cleanup");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(
                    tokio::fs::metadata(&path).await.unwrap().permissions().mode() & 0o777,
                    0o600
                );
            }
        }

        #[tokio::test]
        #[serial_test::parallel(env)]
        async fn consumed_bootstrap_migrates_legacy_dual_tenant_spelling() {
            let tmp = tempfile::tempdir().expect("tempdir");
            let path = tmp.path().join("bootstrap.json");
            tokio::fs::write(
                &path,
                serde_json::to_vec(&serde_json::json!({
                    "schema_version": 1,
                    "vm_id": "vm-legacy",
                    "tenant_id": "untrusted-carrier-tenant",
                    "org_id": "authoritative-server-tenant",
                    "project_id": "project-a",
                    "enrollment": {}
                }))
                .expect("serialize legacy state"),
            )
            .await
            .expect("write legacy state");

            remove_consumed_bootstrap_token_if_present(&path)
                .await
                .expect("normalize legacy state");

            let persisted: serde_json::Value = serde_json::from_slice(
                &tokio::fs::read(&path).await.expect("read normalized state"),
            )
            .expect("parse normalized state");
            assert_eq!(
                persisted["tenant_id"], "authoritative-server-tenant",
                "the server-authoritative legacy alias must win migration"
            );
            assert!(persisted.get("org_id").is_none());
        }

        #[test]
        #[serial_test::parallel(env)]
        fn enrollment_response_identity_rejects_unrelated_tenant_qualified_ids() {
            let mut log =
                TestLog::new("enrollment_response_identity_rejects_unrelated_tenant_qualified_ids");
            let identity = token_identity();
            let valid = valid_enrollment_response(&identity);
            assert_eq!(
                validate_enrollment_response_identity(&valid, &identity).unwrap().vm_id,
                identity.vm_id
            );

            let mut unrelated_executor = valid.clone();
            unrelated_executor["vm_id"] =
                serde_json::json!("byo-aaaaaaaaaaaaaaaa-gha-32583074998-1");
            unrelated_executor["spiffe_id"] = serde_json::json!(
                "spiffe://exec.agent-harbor.test/ah/executor/byo-aaaaaaaaaaaaaaaa-gha-32583074998-1"
            );
            let error =
                validate_enrollment_response_identity(&unrelated_executor, &identity).unwrap_err();
            log.record(format!("unrelated_executor_error={error:#}"));
            assert!(error.to_string().contains("token bound"), "{error:#}");

            let mut unrelated_org = valid.clone();
            unrelated_org["org_id"] = serde_json::json!("org-hostile");
            let error =
                validate_enrollment_response_identity(&unrelated_org, &identity).unwrap_err();
            log.record(format!("unrelated_org_error={error:#}"));
            assert!(
                error.to_string().contains("organization mismatch"),
                "{error:#}"
            );

            let mut unrelated_spiffe = valid.clone();
            unrelated_spiffe["spiffe_id"] = serde_json::json!(
                "spiffe://exec.agent-harbor.test/ah/executor/byo-bbbbbbbbbbbbbbbb-gha-32583074998-1"
            );
            let error =
                validate_enrollment_response_identity(&unrelated_spiffe, &identity).unwrap_err();
            log.record(format!("unrelated_spiffe_error={error:#}"));
            assert!(error.to_string().contains("not bound"), "{error:#}");

            let mut unrelated_project = valid.clone();
            unrelated_project["project_id"] = serde_json::json!("project-hostile");
            let error =
                validate_enrollment_response_identity(&unrelated_project, &identity).unwrap_err();
            log.record(format!("unrelated_project_error={error:#}"));
            assert!(error.to_string().contains("project mismatch"), "{error:#}");

            let mut org_scoped_identity = identity.clone();
            org_scoped_identity.project_id = None;
            let mut org_scoped_response = valid.clone();
            org_scoped_response["project_id"] = serde_json::Value::Null;
            assert!(
                validate_enrollment_response_identity(&org_scoped_response, &org_scoped_identity)
                    .is_ok(),
                "an explicitly null response project must match a token with no project scope"
            );

            let mut legacy_response = valid.clone();
            legacy_response.as_object_mut().expect("response object").remove("org_id");
            legacy_response["tenant_id"] = serde_json::json!("org-production");
            assert!(
                validate_enrollment_response_identity(&legacy_response, &identity).is_ok(),
                "the deployed tenant_id response spelling remains compatible"
            );

            let mut matching_aliases = valid.clone();
            matching_aliases["tenant_id"] = serde_json::json!("org-production");
            assert!(
                validate_enrollment_response_identity(&matching_aliases, &identity).is_ok(),
                "matching current and compatibility organization spellings are unambiguous"
            );

            let mut conflicting_alias = valid.clone();
            conflicting_alias["tenant_id"] = serde_json::json!("org-hostile");
            let error =
                validate_enrollment_response_identity(&conflicting_alias, &identity).unwrap_err();
            log.record(format!("conflicting_alias_error={error:#}"));
            assert!(
                error.to_string().contains("conflicting `org_id`"),
                "{error:#}"
            );

            let mut empty_current_alias = valid;
            empty_current_alias["org_id"] = serde_json::json!("");
            empty_current_alias["tenant_id"] = serde_json::json!("org-production");
            let error =
                validate_enrollment_response_identity(&empty_current_alias, &identity).unwrap_err();
            log.record(format!("empty_current_alias_error={error:#}"));
            assert!(error.to_string().contains("must be non-empty"), "{error:#}");
        }

        #[tokio::test]
        #[serial_test::parallel(env)]
        async fn staged_vm_id_mismatch_does_not_consume_token() {
            use std::sync::{
                Arc,
                atomic::{AtomicUsize, Ordering},
            };

            let mut log = TestLog::new("staged_vm_id_mismatch_does_not_consume_token");
            let identity = token_identity();
            let request_count = Arc::new(AtomicUsize::new(0));
            let captured_count = Arc::clone(&request_count);
            let app = axum::Router::new().route(
                "/api/v1/executors/enroll",
                axum::routing::post(move || {
                    let captured_count = Arc::clone(&captured_count);
                    async move {
                        captured_count.fetch_add(1, Ordering::SeqCst);
                        axum::Json(serde_json::json!({}))
                    }
                }),
            );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind non-consumption test server");
            let base_url = format!("http://{}", listener.local_addr().expect("server address"));
            let server = tokio::spawn(async move {
                axum::serve(listener, app).await.expect("serve non-consumption test response");
            });

            let tmp = tempfile::tempdir().expect("tempdir");
            let bootstrap_path = tmp.path().join("bootstrap.json");
            let token = bootstrap_token(&identity);
            let original = serde_json::json!({
                "vm_id": "production-smoke",
                "enrollment": { "token": token }
            });
            tokio::fs::write(
                &bootstrap_path,
                serde_json::to_vec(&original).expect("serialize bootstrap"),
            )
            .await
            .expect("write bootstrap");
            let identity_dir = tmp.path().join("identity");
            let cert_path = identity_dir.join("cert.pem");
            let key_path = identity_dir.join("key.pem");
            let ca_path = identity_dir.join("ca.pem");

            let error = redeem_bootstrap_jwt(
                &bootstrap_path,
                &base_url,
                &identity_dir,
                &cert_path,
                &key_path,
                &ca_path,
            )
            .await
            .unwrap_err();
            log.record(format!("error={error:#}"));
            assert!(
                error.to_string().contains("bootstrap vm_id mismatch"),
                "{error:#}"
            );
            assert_eq!(
                request_count.load(Ordering::SeqCst),
                0,
                "identity mismatch must fail before the single-use POST"
            );
            let persisted: serde_json::Value = serde_json::from_slice(
                &tokio::fs::read(&bootstrap_path).await.expect("read bootstrap"),
            )
            .expect("parse bootstrap");
            log.record(format!("persisted={persisted}"));
            assert_eq!(persisted, original);
            assert!(persisted["enrollment"].get("token").is_some());
            assert!(!identity_dir.exists(), "no SVID path may be published");

            server.abort();
        }

        #[tokio::test]
        #[serial_test::parallel(env)]
        async fn redemption_uses_token_identity_not_local_enrollment_profile() {
            use std::sync::{Arc, Mutex};

            let mut log =
                TestLog::new("redemption_uses_token_identity_not_local_enrollment_profile");
            let identity = token_identity();
            let response_identity = identity.clone();
            let request = Arc::new(Mutex::new(None));
            let captured_request = Arc::clone(&request);
            let app = axum::Router::new().route(
                "/api/v1/executors/enroll",
                axum::routing::post(move |axum::Json(body): axum::Json<serde_json::Value>| {
                    let captured_request = Arc::clone(&captured_request);
                    let response_identity = response_identity.clone();
                    async move {
                        *captured_request.lock().expect("request capture lock") = Some(body);
                        axum::Json(valid_enrollment_response(&response_identity))
                    }
                }),
            );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind enrollment test server");
            let base_url = format!("http://{}", listener.local_addr().expect("server address"));
            let server = tokio::spawn(async move {
                axum::serve(listener, app).await.expect("serve enrollment response");
            });

            let tmp = tempfile::tempdir().expect("tempdir");
            let local_profile_dir = tmp.path().join("production-smoke");
            tokio::fs::create_dir_all(&local_profile_dir)
                .await
                .expect("create local profile dir");
            let bootstrap_path = local_profile_dir.join("bootstrap.json");
            let token = bootstrap_token(&identity);
            tokio::fs::write(
                &bootstrap_path,
                serde_json::to_vec(&serde_json::json!({
                    "vm_id": identity.vm_id,
                    "enrollment": { "token": token }
                }))
                .expect("serialize bootstrap"),
            )
            .await
            .expect("write bootstrap");
            let identity_dir = local_profile_dir.join("identity");
            let cert_path = identity_dir.join("cert.pem");
            let key_path = identity_dir.join("key.pem");
            let ca_path = identity_dir.join("ca.pem");

            redeem_bootstrap_jwt(
                &bootstrap_path,
                &base_url,
                &identity_dir,
                &cert_path,
                &key_path,
                &ca_path,
            )
            .await
            .expect("token-bound tenant-qualified identity should complete redemption");

            let sent = request
                .lock()
                .expect("request capture lock")
                .clone()
                .expect("captured enrollment request");
            log.record(format!("request={sent}"));
            assert_eq!(sent["vm_id"], identity.vm_id);
            let persisted: serde_json::Value = serde_json::from_slice(
                &tokio::fs::read(&bootstrap_path).await.expect("read bootstrap"),
            )
            .expect("parse bootstrap");
            log.record(format!("persisted={persisted}"));
            assert_eq!(persisted["vm_id"], identity.vm_id);
            assert_eq!(persisted["tenant_id"], identity.org_id);
            assert_eq!(persisted["project_id"], "project-from-server");
            assert!(persisted["enrollment"].get("token").is_none());
            assert_eq!(
                tokio::fs::read_to_string(cert_path).await.unwrap(),
                "test-cert"
            );
            assert_eq!(
                tokio::fs::read_to_string(key_path).await.unwrap(),
                "test-key"
            );
            assert_eq!(tokio::fs::read_to_string(ca_path).await.unwrap(), "test-ca");

            server.abort();
        }

        #[tokio::test]
        #[serial_test::parallel(env)]
        async fn hostile_enrollment_response_keeps_token_and_publishes_no_svid() {
            let mut log =
                TestLog::new("hostile_enrollment_response_keeps_token_and_publishes_no_svid");
            let identity = token_identity();
            let response_identity = identity.clone();
            let app = axum::Router::new().route(
                "/api/v1/executors/enroll",
                axum::routing::post(move || {
                    let response_identity = response_identity.clone();
                    async move {
                        let mut response = valid_enrollment_response(&response_identity);
                        response["vm_id"] =
                            serde_json::json!("byo-aaaaaaaaaaaaaaaa-gha-32583074998-1");
                        response["spiffe_id"] = serde_json::json!(
                            "spiffe://exec.agent-harbor.test/ah/executor/byo-aaaaaaaaaaaaaaaa-gha-32583074998-1"
                        );
                        axum::Json(response)
                    }
                }),
            );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind hostile enrollment test server");
            let base_url = format!("http://{}", listener.local_addr().expect("server address"));
            let server = tokio::spawn(async move {
                axum::serve(listener, app).await.expect("serve hostile enrollment response");
            });

            let tmp = tempfile::tempdir().expect("tempdir");
            let bootstrap_path = tmp.path().join("bootstrap.json");
            let token = bootstrap_token(&identity);
            let original = serde_json::json!({
                "vm_id": identity.vm_id,
                "enrollment": { "token": token }
            });
            tokio::fs::write(
                &bootstrap_path,
                serde_json::to_vec(&original).expect("serialize bootstrap"),
            )
            .await
            .expect("write bootstrap");
            let identity_dir = tmp.path().join("identity");
            let cert_path = identity_dir.join("cert.pem");
            let key_path = identity_dir.join("key.pem");
            let ca_path = identity_dir.join("ca.pem");

            let error = redeem_bootstrap_jwt(
                &bootstrap_path,
                &base_url,
                &identity_dir,
                &cert_path,
                &key_path,
                &ca_path,
            )
            .await
            .unwrap_err();
            log.record(format!("error={error:#}"));
            assert!(error.to_string().contains("token bound"), "{error:#}");

            let persisted: serde_json::Value = serde_json::from_slice(
                &tokio::fs::read(&bootstrap_path).await.expect("read bootstrap"),
            )
            .expect("parse bootstrap");
            log.record(format!("persisted={persisted}"));
            assert_eq!(
                persisted, original,
                "a rejected response must not rewrite bootstrap state"
            );
            assert!(persisted["enrollment"].get("token").is_some());
            assert!(
                !identity_dir.exists(),
                "a rejected response must publish no SVID files"
            );

            server.abort();
        }

        // ---------------------------------------------------------------
        // Identity-material permission regressions.
        //
        // The redemption path persists a PEM *private key* into a directory
        // under the service state tree. Two properties are security-relevant
        // and neither is observable from the happy path's final bytes alone,
        // so these tests drive the real `redeem_bootstrap_jwt` boundary and
        // inspect inodes:
        //
        // 1. The key inode must never exist with group/other permission bits,
        //    not even transiently. `write()`-then-`chmod()` creates it with
        //    the process umask first, so the whole window between the two
        //    syscalls is readable by any local user.
        // 2. The temporary paths must be created exclusively. A plain
        //    `write()` follows symlinks, so a pre-planted `key.pem.tmp` sends
        //    key material wherever the planter chose.
        // ---------------------------------------------------------------

        /// RAII `umask(2)` override.
        ///
        /// Redemption's inode modes must not depend on the caller's umask, so
        /// these tests run under the most permissive umask there is (`0o000`)
        /// — the setting under which a create-loose-then-tighten sequence is
        /// most visibly wrong.
        ///
        /// `umask` is process-global, and a plain `cargo test` runs every
        /// test of the crate in one process (`#[serial]` only orders the
        /// tests that carry it): an override there would change the modes of
        /// whatever every other test creates meanwhile. So the override is
        /// only ever made in a child copy of the test binary that runs the
        /// one test; see [`UmaskGuard::permissive_in_child`].
        #[cfg(unix)]
        struct UmaskGuard {
            previous: libc::mode_t,
            done_marker: PathBuf,
        }

        #[cfg(unix)]
        const PERMISSIVE_UMASK_CHILD_ENV: &str = "AH_CLI_ENROLLMENT_PERMISSIVE_UMASK_TEST";
        #[cfg(unix)]
        const PERMISSIVE_UMASK_DONE_ENV: &str = "AH_CLI_ENROLLMENT_PERMISSIVE_UMASK_TEST_DONE";

        #[cfg(unix)]
        impl UmaskGuard {
            /// In the child running `test` alone (`test` is its path within
            /// the crate), set the umask `0o000` and return the guard; the
            /// test body then runs under it. In the parent, run that child,
            /// require that the body completed, and return `None`: the
            /// caller returns at once.
            fn permissive_in_child(test: &str) -> Option<Self> {
                let test_path =
                    format!("server::enrollment_pool::production_connector::tests::{test}");
                if std::env::var(PERMISSIVE_UMASK_CHILD_ENV).as_deref() == Ok(test_path.as_str()) {
                    let done_marker = PathBuf::from(
                        std::env::var_os(PERMISSIVE_UMASK_DONE_ENV)
                            .expect("the parent names the done marker"),
                    );
                    // SAFETY: `umask` only swaps a per-process value, cannot
                    // fail, and has no memory safety implications. This
                    // process runs this one test only.
                    let previous = unsafe { libc::umask(0o000) };
                    return Some(Self {
                        previous,
                        done_marker,
                    });
                }
                let marker_dir = tempfile::tempdir().expect("marker dir");
                let done = marker_dir.path().join("done");
                let output =
                    std::process::Command::new(std::env::current_exe().expect("current_exe"))
                        .args(["--exact", &test_path, "--nocapture", "--test-threads=1"])
                        .env(PERMISSIVE_UMASK_CHILD_ENV, &test_path)
                        .env(PERMISSIVE_UMASK_DONE_ENV, &done)
                        .reliable_output()
                        .expect("spawn the permissive-umask child");
                assert!(
                    output.status.success() && done.exists(),
                    "the permissive-umask child for {test_path} failed (status {:?}, ran to completion: {}):\nstdout:\n{}\nstderr:\n{}",
                    output.status,
                    done.exists(),
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr),
                );
                None
            }
        }

        #[cfg(unix)]
        impl Drop for UmaskGuard {
            fn drop(&mut self) {
                // SAFETY: as above; restores whatever the harness had set.
                unsafe { libc::umask(self.previous) };
                if !std::thread::panicking() {
                    std::fs::write(&self.done_marker, b"done").expect("write the done marker");
                }
            }
        }

        #[cfg(unix)]
        fn mode_of(path: &Path) -> u32 {
            use std::os::unix::fs::PermissionsExt as _;

            std::fs::symlink_metadata(path)
                .unwrap_or_else(|err| panic!("stat {}: {err}", path.display()))
                .permissions()
                .mode()
                & 0o7777
        }

        /// Mock access point plus a staged bootstrap payload, wired exactly
        /// the way the daemon wires them, so the tests exercise the real
        /// redemption code path rather than a transcription of it.
        #[cfg(unix)]
        struct RedemptionFixture {
            _tmp: tempfile::TempDir,
            base_url: String,
            server: tokio::task::JoinHandle<()>,
            bootstrap_path: PathBuf,
            identity_dir: PathBuf,
        }

        #[cfg(unix)]
        impl RedemptionFixture {
            async fn new() -> Self {
                let identity = token_identity();
                let response_identity = identity.clone();
                let app = axum::Router::new().route(
                    "/api/v1/executors/enroll",
                    axum::routing::post(move || {
                        let response_identity = response_identity.clone();
                        async move { axum::Json(valid_enrollment_response(&response_identity)) }
                    }),
                );
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                    .await
                    .expect("bind enrollment permission test server");
                let base_url = format!("http://{}", listener.local_addr().expect("server address"));
                let server = tokio::spawn(async move {
                    axum::serve(listener, app).await.expect("serve enrollment response");
                });

                let tmp = tempfile::tempdir().expect("tempdir");
                let profile_dir = tmp.path().join("enrollment-daemon");
                tokio::fs::create_dir_all(&profile_dir).await.expect("create profile dir");
                let bootstrap_path = profile_dir.join("bootstrap.json");
                tokio::fs::write(
                    &bootstrap_path,
                    serde_json::to_vec(&serde_json::json!({
                        "vm_id": identity.vm_id,
                        "enrollment": { "token": bootstrap_token(&identity) }
                    }))
                    .expect("serialize bootstrap"),
                )
                .await
                .expect("write bootstrap");

                Self {
                    identity_dir: profile_dir.join("identity"),
                    _tmp: tmp,
                    base_url,
                    server,
                    bootstrap_path,
                }
            }

            fn cert_path(&self) -> PathBuf {
                self.identity_dir.join("cert.pem")
            }

            fn key_path(&self) -> PathBuf {
                self.identity_dir.join("key.pem")
            }

            fn ca_path(&self) -> PathBuf {
                self.identity_dir.join("ca.pem")
            }

            fn tmp_key_path(&self) -> PathBuf {
                self.key_path().with_extension("pem.tmp")
            }

            fn tmp_ca_path(&self) -> PathBuf {
                self.ca_path().with_extension("pem.tmp")
            }

            async fn redeem(&self) -> Result<(), anyhow::Error> {
                redeem_bootstrap_jwt(
                    &self.bootstrap_path,
                    &self.base_url,
                    &self.identity_dir,
                    &self.cert_path(),
                    &self.key_path(),
                    &self.ca_path(),
                )
                .await
            }

            /// Wedge the *last* of the three temp writes so redemption aborts
            /// after the private key's temp inode has been created. A
            /// directory at the CA temp path makes `open(O_WRONLY|O_CREAT)`
            /// fail with `EISDIR`, which is the cheapest deterministic stand-in
            /// for "the daemon died mid-sequence" — and it is exactly the
            /// instant at which the pre-fix code has the key on disk with
            /// umask permissions and has not yet run its `chmod`.
            async fn block_ca_write(&self) {
                tokio::fs::create_dir_all(self.tmp_ca_path()).await.expect("block ca temp path");
            }
        }

        #[cfg(unix)]
        impl Drop for RedemptionFixture {
            fn drop(&mut self) {
                self.server.abort();
            }
        }

        /// Defect 1: the key inode must carry its final `0600` from creation.
        ///
        /// Pre-fix this observes `0666` (umask `0o000`) because
        /// `tokio::fs::write` creates the inode before the `chmod` that
        /// tightens it, and the `chmod` never runs when the sequence aborts.
        #[cfg(unix)]
        #[tokio::test]
        #[serial_test::serial(env)]
        async fn interrupted_redemption_never_exposes_the_private_key_to_other_users() {
            let mut log = TestLog::new("interrupted_redemption_never_exposes_the_private_key");
            let Some(_umask) = UmaskGuard::permissive_in_child(
                "interrupted_redemption_never_exposes_the_private_key_to_other_users",
            ) else {
                return;
            };
            let fixture = RedemptionFixture::new().await;
            tokio::fs::create_dir_all(&fixture.identity_dir)
                .await
                .expect("pre-create identity dir");
            fixture.block_ca_write().await;

            let err =
                fixture.redeem().await.expect_err("blocked CA temp path must abort redemption");
            log.record(format!("redemption_error={err:#}"));

            let tmp_key = fixture.tmp_key_path();
            assert!(
                tmp_key.exists(),
                "the abort must happen after the key temp inode exists, otherwise this test proves nothing"
            );
            let mode = mode_of(&tmp_key);
            log.record(format!("tmp_key_mode={mode:#o}"));
            assert_eq!(
                mode & 0o077,
                0,
                "private key temp {} was left readable to group/other: observed mode {:#o} (want no bits in 0o077)",
                tmp_key.display(),
                mode
            );
            assert_eq!(
                mode,
                0o600,
                "private key temp {} must be created as 0600, observed {:#o}",
                tmp_key.display(),
                mode
            );
        }

        /// Defect 2: a pre-planted symlink at a temp path must be refused,
        /// never followed.
        ///
        /// Pre-fix `tokio::fs::write` follows it, so the victim file is
        /// overwritten with the executor's private key (and `chmod`ed to
        /// `0600` through the link), and redemption reports success.
        #[cfg(unix)]
        #[tokio::test]
        #[serial_test::serial(env)]
        async fn redemption_refuses_a_pre_planted_symlink_at_the_key_temp_path() {
            let mut log = TestLog::new("redemption_refuses_a_pre_planted_symlink");
            let Some(_umask) = UmaskGuard::permissive_in_child(
                "redemption_refuses_a_pre_planted_symlink_at_the_key_temp_path",
            ) else {
                return;
            };
            let fixture = RedemptionFixture::new().await;
            tokio::fs::create_dir_all(&fixture.identity_dir)
                .await
                .expect("pre-create identity dir");

            // Stand-in for any path the planter can reach — in the real
            // attack this is a file under the attacker's control, or a file
            // whose contents they want to replace.
            let victim = fixture.identity_dir.join("victim.txt");
            tokio::fs::write(&victim, "attacker-owned contents").await.expect("seed victim");
            let victim_mode_before = mode_of(&victim);
            let tmp_key = fixture.tmp_key_path();
            std::os::unix::fs::symlink(&victim, &tmp_key).expect("plant symlink at key temp path");

            let outcome = fixture.redeem().await;
            log.record(format!("redemption_outcome={outcome:?}"));

            // The load-bearing property is checked first so a regression
            // reports the actual leak rather than a missing error.
            let victim_contents =
                tokio::fs::read_to_string(&victim).await.expect("victim must still be readable");
            log.record(format!("victim_contents={victim_contents}"));
            assert_eq!(
                victim_contents,
                "attacker-owned contents",
                "key material was written through the planted symlink into {}",
                victim.display()
            );
            assert_eq!(
                mode_of(&victim),
                victim_mode_before,
                "the symlink target's mode was changed through the link"
            );

            let err = outcome.expect_err("a symlink at the key temp path must abort redemption");
            log.record(format!("redemption_error={err:#}"));
            assert!(
                format!("{err:#}").contains("symlink"),
                "the refusal must name the symlink it declined to follow, got: {err:#}"
            );
            assert!(
                std::fs::symlink_metadata(&tmp_key)
                    .expect("planted symlink must still be there")
                    .file_type()
                    .is_symlink(),
                "the planted symlink must be left alone, not replaced or renamed"
            );
            assert!(
                !fixture.key_path().exists(),
                "no SVID key may be published when the temp path was hostile"
            );
        }

        /// Deterministic temp names mean a crashed run leaves real leftovers.
        /// Redemption must reclaim them instead of wedging forever on
        /// `EEXIST` — this is the guard on the recovery half of the fix, and
        /// it is why the exclusive create is paired with a regular-file
        /// unlink rather than used bare.
        #[cfg(unix)]
        #[tokio::test]
        #[serial_test::serial(env)]
        async fn redemption_recovers_from_temp_files_left_by_a_crashed_run() {
            let mut log = TestLog::new("redemption_recovers_from_crashed_run_temp_files");
            let Some(_umask) = UmaskGuard::permissive_in_child(
                "redemption_recovers_from_temp_files_left_by_a_crashed_run",
            ) else {
                return;
            };
            let fixture = RedemptionFixture::new().await;
            tokio::fs::create_dir_all(&fixture.identity_dir)
                .await
                .expect("pre-create identity dir");

            // First attempt dies partway through, exactly as a killed daemon
            // would, leaving cert+key temps behind.
            fixture.block_ca_write().await;
            let err = fixture.redeem().await.expect_err("first attempt must abort");
            log.record(format!("first_attempt_error={err:#}"));
            let tmp_key = fixture.tmp_key_path();
            assert!(
                tmp_key.exists(),
                "the crashed run must leave a stale key temp to reclaim"
            );

            // The operator (or the next boot) clears whatever wedged the run;
            // the stale temps stay.
            tokio::fs::remove_dir_all(fixture.tmp_ca_path())
                .await
                .expect("unblock ca temp path");

            fixture
                .redeem()
                .await
                .expect("a stale temp file must not wedge redemption forever");

            assert_eq!(
                tokio::fs::read_to_string(fixture.key_path()).await.expect("read key"),
                "test-key"
            );
            let key_mode = mode_of(&fixture.key_path());
            log.record(format!("recovered_key_mode={key_mode:#o}"));
            assert_eq!(
                key_mode, 0o600,
                "the reclaimed key must still land at 0600, observed {key_mode:#o}"
            );
            assert!(
                !tmp_key.exists(),
                "the temp path must be consumed by the rename, not left behind"
            );
        }

        /// The happy path still yields a usable identity, and every inode it
        /// publishes has the mode the product intends regardless of umask.
        ///
        /// The directory assertion is defect 3: `create_dir_all` applies the
        /// umask too, so pre-fix this observes `0777` for the directory that
        /// holds the private key.
        #[cfg(unix)]
        #[tokio::test]
        #[serial_test::serial(env)]
        async fn redeemed_identity_modes_do_not_depend_on_the_process_umask() {
            let mut log = TestLog::new("redeemed_identity_modes_ignore_umask");
            let Some(_umask) = UmaskGuard::permissive_in_child(
                "redeemed_identity_modes_do_not_depend_on_the_process_umask",
            ) else {
                return;
            };
            let fixture = RedemptionFixture::new().await;

            fixture.redeem().await.expect("redemption should succeed");

            let (cert, key, ca) = (fixture.cert_path(), fixture.key_path(), fixture.ca_path());
            assert_eq!(
                tokio::fs::read_to_string(&cert).await.expect("read cert"),
                "test-cert"
            );
            assert_eq!(
                tokio::fs::read_to_string(&key).await.expect("read key"),
                "test-key"
            );
            assert_eq!(
                tokio::fs::read_to_string(&ca).await.expect("read ca"),
                "test-ca"
            );

            let dir_mode = mode_of(&fixture.identity_dir);
            let key_mode = mode_of(&key);
            let cert_mode = mode_of(&cert);
            let ca_mode = mode_of(&ca);
            log.record(format!(
                "dir={dir_mode:#o} key={key_mode:#o} cert={cert_mode:#o} ca={ca_mode:#o}"
            ));

            assert_eq!(
                dir_mode,
                0o700,
                "identity dir {} holds a private key and must be 0700, observed {:#o}",
                fixture.identity_dir.display(),
                dir_mode
            );
            assert_eq!(
                key_mode,
                0o600,
                "published key {} must be 0600, observed {:#o}",
                key.display(),
                key_mode
            );
            assert_eq!(
                key_mode & 0o077,
                0,
                "published key must have no group/other bits"
            );
            assert_eq!(
                cert_mode, 0o644,
                "published cert must be 0644, observed {cert_mode:#o}"
            );
            assert_eq!(
                ca_mode, 0o644,
                "published CA must be 0644, observed {ca_mode:#o}"
            );
        }
    }
}

// =============================================================================
// Local IPC router shim
// =============================================================================

/// Decision returned by [`IpcRouter::route`]. M10 doesn't actually
/// forward bytes to the QUIC stream (the AHR push path is QC1's
/// deliverable); the router just resolves the target handle and
/// returns it so the caller can decide what to do next.
pub enum RouteOutcome {
    /// The request matched a live enrollment; the caller may now hand
    /// the frame off to the per-enrollment AHR push uploader.
    Routed {
        enrollment: String,
        handle: Arc<EnrollmentHandle>,
    },
    /// The request named an enrollment that isn't registered, and the
    /// fallback default also isn't registered. The IPC server should
    /// surface this as a 4xx-equivalent error.
    Unknown { enrollment: String },
    /// The request omitted the header AND there is no default
    /// configured. M10 treats this as a 4xx-equivalent error.
    NoDefault,
}

impl std::fmt::Debug for RouteOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RouteOutcome::Routed { enrollment, .. } => {
                f.debug_struct("Routed").field("enrollment", enrollment).finish()
            }
            RouteOutcome::Unknown { enrollment } => {
                f.debug_struct("Unknown").field("enrollment", enrollment).finish()
            }
            RouteOutcome::NoDefault => f.debug_struct("NoDefault").finish(),
        }
    }
}

/// Routing shim used by the local IPC server.
///
/// Holds borrows of the pool's [`SharedHandleMap`] and the default
/// slot so that reloads which swap one or the other are observable
/// without restarting the router.
pub struct IpcRouter {
    handles: SharedHandleMap,
    default: Arc<RwLock<Option<String>>>,
}

impl IpcRouter {
    pub fn new(handles: SharedHandleMap, default: Arc<RwLock<Option<String>>>) -> Self {
        Self { handles, default }
    }

    /// Resolve `header` (the value of `X-AH-Enrollment` from the
    /// caller, or `None` if the caller didn't set the header) to a
    /// concrete enrollment handle.
    pub async fn route(&self, header: Option<&str>) -> RouteOutcome {
        let target_name = match header {
            Some(name) if !name.is_empty() => name.to_string(),
            _ => match self.default.read().await.clone() {
                Some(name) => name,
                None => return RouteOutcome::NoDefault,
            },
        };

        let map = self.handles.read().await;
        match map.get(&target_name) {
            Some(handle) => RouteOutcome::Routed {
                enrollment: target_name,
                handle: handle.clone(),
            },
            None => RouteOutcome::Unknown {
                enrollment: target_name,
            },
        }
    }
}

// =============================================================================
// Convenience: test/in-process channel-based AHR placeholder
// =============================================================================

/// M15 / Fleet Connect M2: announce `Goodbye{reason}` for every
/// currently-connected enrollment.
///
/// Called from the daemon's shutdown path right before tearing down the pool.
/// Two things happen per enrollment:
///
/// * A `ControlMessage::Goodbye` frame is written on a fresh bidi stream of the
///   live QUIC connection. The access point's
///   `handle_executor_connection` reads it, stops servicing the connection,
///   releases the gateway claim and forgets the presence row — so the executor
///   goes offline at once instead of after the heartbeat timeout
///   (Auto-Daemonization.md §_Automatic fleet enrollment_ step 4). This is the
///   load-bearing half; before M2 it did not happen at all.
/// * A structured log line is emitted for journald / the operator dashboard.
///   The existing LR1 idle-shutdown coverage asserts on that line, so it stays.
///
/// Best-effort by construction: a connection that has already gone away cannot
/// be told anything, and failing shutdown over it would be worse than the
/// heartbeat timeout it is trying to avoid. A send failure is logged and the
/// enrollment is still counted as announced only if the frame actually went
/// out.
///
/// Returns the number of enrollments the daemon delivered a Goodbye for.
pub async fn broadcast_goodbye(handles: SharedHandleMap, reason: &str) -> usize {
    use ah_connectivity::control_messages::{AuthzContext, ControlMessage, Goodbye};

    let map = handles.read().await;
    let mut announced = 0usize;
    for (name, handle) in map.iter() {
        let st = handle.status.read().await.clone();
        // Skip enrollments that never reached `Available` — there's no
        // useful Goodbye to emit and the log line would clutter the
        // tail of the daemon's journal.
        if !matches!(st.state, RuntimeState::Available | RuntimeState::Degraded) {
            continue;
        }
        let Some(live) = handle.live_connection().await else {
            warn!(
                component = "ah-enrollment-pool",
                enrollment = %name,
                reason = %reason,
                "enrollment reports a connection but published none; skipping Goodbye"
            );
            continue;
        };

        let mut authz = AuthzContext::new(live.org_id.clone());
        if let Some(project) = live.project_id.as_deref() {
            authz = authz.with_project(project);
        }
        let frame = ControlMessage::Goodbye(Goodbye::new(authz, reason));
        match send_goodbye_frame(&live.conn, &frame).await {
            Ok(()) => {
                info!(
                    component = "ah-enrollment-pool",
                    enrollment = %name,
                    executor_id = %live.executor_id,
                    reason = %reason,
                    "executor goodbye announced"
                );
                announced += 1;
            }
            Err(err) => {
                warn!(
                    component = "ah-enrollment-pool",
                    enrollment = %name,
                    executor_id = %live.executor_id,
                    reason = %reason,
                    error = %err,
                    "failed to deliver executor goodbye; the server will fall back to the heartbeat timeout"
                );
            }
        }
    }
    announced
}

/// Write one control frame on a fresh bidi stream and flush it.
///
/// The access point reads a follow-up control message per bidi stream until
/// EOF, so the send half must be finished — and, critically, the data must have
/// actually left this process before the daemon exits. `finish()` only marks
/// the stream complete locally; `stopped()` waits for the peer's acknowledgement
/// of the reset/finish, which is what makes "the server saw our Goodbye" true
/// rather than hopeful.
async fn send_goodbye_frame(
    conn: &quinn::Connection,
    frame: &ah_connectivity::control_messages::ControlMessage,
) -> Result<()> {
    use anyhow::Context as _;

    let bytes = serde_json::to_vec(frame).context("serialize Goodbye")?;
    let (mut send, _recv) = conn.open_bi().await.context("open Goodbye control stream")?;
    send.write_all(&bytes).await.context("write Goodbye frame")?;
    send.finish().context("finish Goodbye send half")?;
    // Bounded: a peer that is itself going away must not hold the daemon's
    // shutdown open. The frame is already queued by this point, and QUIC will
    // deliver it with the connection close that follows.
    let _ = tokio::time::timeout(Duration::from_secs(2), send.stopped()).await;
    Ok(())
}

/// A `(name, frame_count)` accounting receiver used by the integration
/// tests in lieu of a real AHR push uploader.
///
/// M10 doesn't forward IPC frames to QUIC — that's QC1. The
/// `routing_directs_records_to_named_enrollment` test instead inspects
/// which enrollment the router *would* have selected, so it doesn't
/// need this channel for M10. The type is kept here so subsequent
/// milestones can plug their uploader in without resizing the pool's
/// public surface.
pub type RoutedFrameSender = mpsc::UnboundedSender<RoutedFrame>;

#[derive(Debug, Clone)]
pub struct RoutedFrame {
    pub enrollment: String,
    pub frame_count: usize,
}
