// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M10: per-enrollment QUIC connection pool.
//!
//! Each enrollment row in `enrollments.toml` is owned by exactly one
//! tokio task spawned under the pool's [`tokio::task::JoinSet`]. The
//! task drives one [`ConnectionContext`]: identity-provider load →
//! QUIC connect → `Hello` → heartbeat loop. Failures (disconnect,
//! identity error, panic) are isolated to the affected task and
//! surfaced via the shared [`Status`] map so `ah enroll status` shows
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

use ah_enroll_config::{EnrollmentEntry, EnrollmentRegistry, EnrollmentState};

/// Per-enrollment runtime telemetry surfaced via `ah enroll status`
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
    /// QUIC connection up; `Hello` has been sent and heartbeats are
    /// flowing.
    Available,
    /// QUIC connection is up but heartbeats / streams are failing; we
    /// stay in this state during the reconnect backoff.
    Degraded,
    /// We have given up on the current backoff round; will retry on
    /// the next attempt boundary.
    Lost,
    /// Operator paused this enrollment via `ah enroll pause`.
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
    abort: AbortHandle,
    spawned_at: Instant,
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
    async fn connect(&self, entry: &EnrollmentEntry) -> Result<quinn::Connection>;
}

/// Backoff policy used by the per-enrollment task between reconnect
/// attempts. Kept tiny in tests via [`BackoffPolicy::tight_for_tests`].
#[derive(Debug, Clone, Copy)]
pub struct BackoffPolicy {
    pub initial: Duration,
    pub max: Duration,
    pub factor: u32,
}

impl BackoffPolicy {
    pub const fn production() -> Self {
        Self {
            initial: Duration::from_millis(500),
            max: Duration::from_secs(30),
            factor: 2,
        }
    }

    /// Aggressive backoff for integration tests so a `Degraded` →
    /// `Lost` cycle completes inside the test's deadline.
    pub const fn tight_for_tests() -> Self {
        Self {
            initial: Duration::from_millis(20),
            max: Duration::from_millis(200),
            factor: 2,
        }
    }

    fn next(self, current: Duration) -> Duration {
        let next = current.checked_mul(self.factor).unwrap_or(self.max);
        next.min(self.max)
    }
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
}

impl PoolConfig {
    pub fn new(connector: Arc<dyn Connector>) -> Self {
        Self {
            connector,
            backoff: BackoffPolicy::production(),
            heartbeat: HeartbeatPolicy::production(),
        }
    }

    pub fn with_backoff(mut self, backoff: BackoffPolicy) -> Self {
        self.backoff = backoff;
        self
    }

    pub fn with_heartbeat(mut self, heartbeat: HeartbeatPolicy) -> Self {
        self.heartbeat = heartbeat;
        self
    }
}

/// Type alias for the routing table the IPC router consults. Wrapped
/// in `Arc<RwLock<…>>` so [`EnrollmentPool::reload`] can swap entries
/// atomically while clients are mid-lookup.
pub type SharedHandleMap = Arc<RwLock<HashMap<String, Arc<EnrollmentHandle>>>>;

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
        }));
        let notify_reload = Arc::new(Notify::new());

        let task_status = status.clone();
        let task_notify = notify_reload.clone();
        let task_entry = entry.clone();
        let task_config = self.config.clone();
        let task_name = entry.name.clone();

        let mut join_set = self.join_set.lock().await;
        let abort = join_set.spawn(async move {
            // Catch panics here so a bad provider doesn't crash the
            // whole daemon. `JoinSet` itself surfaces panics as
            // `JoinError::is_panic`, but driving an explicit
            // `AssertUnwindSafe` boundary lets us log a clean exit
            // reason and lets the supervisor restart cleanly.
            use futures_util::FutureExt;
            let task_name_inner = task_name.clone();
            let inner = run_enrollment_task(
                task_name.clone(),
                task_entry,
                task_status.clone(),
                task_notify,
                task_config,
            );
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
                    s.last_error = Some(format!("panic: {msg}"));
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
    }
}

/// Per-enrollment task body. Runs an unbounded
/// `connect → hello → heartbeat → (disconnect) → backoff` loop. The
/// only exits are panic (handled in [`EnrollmentPool::spawn_task`])
/// and task-abort (initiated by the supervisor on tear-down).
async fn run_enrollment_task(
    name: String,
    entry: EnrollmentEntry,
    status: Arc<RwLock<EnrollmentRuntimeStatus>>,
    notify_reload: Arc<Notify>,
    config: PoolConfig,
) {
    let mut backoff = config.backoff.initial;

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

        info!(
            component = "ah-enrollment-pool",
            enrollment = %name,
            remote_server = %entry.remote_server,
            "attempting QUIC connect"
        );
        {
            let mut s = status.write().await;
            s.state = RuntimeState::Connecting;
            s.stable_id = None;
        }

        match config.connector.connect(&entry).await {
            Ok(conn) => {
                let stable_id = conn.stable_id();
                {
                    let mut s = status.write().await;
                    s.state = RuntimeState::Available;
                    s.stable_id = Some(stable_id);
                    s.last_error = None;
                }
                info!(
                    component = "ah-enrollment-pool",
                    enrollment = %name,
                    stable_id,
                    "QUIC connection up; entering heartbeat loop"
                );

                backoff = config.backoff.initial;
                drive_connection(&name, &conn, &status, &notify_reload, config.heartbeat).await;

                // drive_connection returned → the connection ended
                // (closed by peer, or the supervisor poked us).
                let mut s = status.write().await;
                s.state = RuntimeState::Degraded;
                s.stable_id = None;
            }
            Err(err) => {
                warn!(
                    component = "ah-enrollment-pool",
                    enrollment = %name,
                    error = %err,
                    "connect attempt failed; will back off"
                );
                let mut s = status.write().await;
                s.state = RuntimeState::Lost;
                s.last_error = Some(err.to_string());
            }
        }

        // Sleep before the next attempt, but wake early on reload.
        tokio::select! {
            _ = tokio::time::sleep(backoff) => {}
            _ = notify_reload.notified() => {}
        }
        backoff = config.backoff.next(backoff);
    }
}

/// Drive a live QUIC connection. M10 keeps this tiny — the spec
/// explicitly puts AHR push (QC1) and pull-RPC dispatch (M15) on
/// separate tracks. The TODOs below mark where they hook in.
async fn drive_connection(
    name: &str,
    conn: &quinn::Connection,
    status: &Arc<RwLock<EnrollmentRuntimeStatus>>,
    notify_reload: &Arc<Notify>,
    heartbeat: HeartbeatPolicy,
) {
    // TODO(QC1): wire the AHR push uploader (channel → uni stream).
    // TODO(M15): wire the pull-RPC dispatcher (bi stream accept loop).
    let mut ticker = tokio::time::interval(heartbeat.interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            _ = ticker.tick() => {
                if conn.close_reason().is_some() {
                    info!(
                        component = "ah-enrollment-pool",
                        enrollment = %name,
                        "peer closed connection; will reconnect"
                    );
                    return;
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
                        return;
                    }
                }
            }
            _ = conn.closed() => {
                info!(
                    component = "ah-enrollment-pool",
                    enrollment = %name,
                    "connection closed by peer"
                );
                return;
            }
            _ = notify_reload.notified() => {
                // Reload poke; check if the parent wants us to pause.
                let s = status.read().await;
                if matches!(s.state, RuntimeState::Paused) {
                    drop(s);
                    return;
                }
            }
        }
    }
}

// =============================================================================
// Production connector skeleton
// =============================================================================

/// Production connector wiring: load identity, build QUIC client
/// config, dial the remote, send `Hello`.
///
/// M10 ships the *shape* of this connector but the full code path
/// (bootstrap-source pickup, SVID write, SAN-allowlist policy) is
/// finished in M14. The compile-time scaffolding here keeps the trait
/// implementations honest while the integration tests use
/// [`super::test_connector_factory`] paths instead.
pub mod production_connector {
    use super::*;
    use ah_enroll_config::EnrollmentEntry;

    /// Stub production connector. Returns an error explaining the
    /// missing wire-up. The M10 daemon installs this so `ah server
    /// enrollment-agent` still starts (and the control socket still
    /// answers `status`); the per-enrollment task simply parks in
    /// the `Lost` state until M14 finishes the connector.
    pub struct StubProductionConnector;

    #[async_trait]
    impl Connector for StubProductionConnector {
        async fn connect(&self, entry: &EnrollmentEntry) -> Result<quinn::Connection> {
            // TODO(M14): replace this with the real connector flow:
            //   1. read $STATE/agent-harbor/enrollment-daemon/<name>/identity.{crt,key}
            //   2. if absent, redeem the bootstrap token via the
            //      M13 endpoint `POST /api/v1/executors/enroll`
            //   3. build `IdentityProvider` (`spiffe` / `files` / …)
            //   4. configure `quinn::ClientConfig` with the trust bundle
            //   5. `quinn::Endpoint::client().connect(...)`.
            //   6. send `ControlMessage::Hello(...)` on a bidi stream.
            anyhow::bail!(
                "M10: production connector for enrollment '{}' (-> {}) \
                 is not yet wired; M14 finishes this path. \
                 The daemon stays up and surfaces this in `ah enroll status`.",
                entry.name,
                entry.remote_server
            )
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
