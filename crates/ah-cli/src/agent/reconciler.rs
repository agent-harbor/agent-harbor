// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable-Execution-State-and-HA M3: the tag-based reconciler / reaper.
//!
//! A control loop that closes the gap between each instance lease's
//! `desired` goal and its observed `state`
//! (`specs/Durable-Execution-State-and-HA.md` §3). It runs:
//!
//! - on **startup** (cold start, crash restart, post-upgrade), BEFORE the
//!   server admits new launches, so the fleet's durable state is
//!   re-established; and
//! - on a **periodic** interval (and on adapter exit `47` "state unknown").
//!
//! # Inventory once per (provider, account, region)
//!
//! For every orchestrator the deployment uses, the reconciler runs the
//! adapter's tagged [`CloudOrchestrator::list_tagged`] **once**, filtered by
//! `ah-owner=<deployment-id>` — NOT per lease — so it never hammers a
//! provider's list API. It then diffs the discovered resources (matched
//! back to a lease by the `ah-lease-id` tag, invariant I2) against the
//! durable [`LeaseStore`] and drives each lease toward its goal.
//!
//! # Per-lease rules (§3)
//!
//! - **lease present, resource present, session alive** → renew
//!   `last_seen_at`; ensure `state=running`.
//! - **lease `desired=terminated`** → delete the resource, then mark
//!   `terminated` only once a later inventory confirms it is gone (I3).
//! - **lease `creating` past TTL, no matching resource** → `failed`.
//! - **lease `running`, session gone/abandoned** (no live executor within
//!   the salvage window §6) → `desired=terminated`; reap.
//! - **`managed_executor_host` with `desired=stopped`** → drive to observed
//!   `stopped` (NEVER terminated/reaped); a later `desired=running` (start)
//!   returns it to `running`.
//! - **`session_instance` past its hard deadline** (Executor-Enrollment
//!   §3.1.1, K2, decision D5) → `desired=terminated` and every SVID issued for
//!   the lease revoked, before any inventory, so the session's identity ends
//!   even when the provider cannot be listed; the resource is then reaped by
//!   the `desired=terminated` rule.
//!
//! # Unknown-resource quarantine (§3)
//!
//! A tagged resource with our `ah-owner` tag but no matching lease is NEVER
//! deleted on first sight (it can be a DB-restore artifact, eventual
//! consistency, a partial tag write, an in-progress migration, or a
//! deliberate recovery). It is recorded in the durable
//! [`QuarantineStore`], must persist across **>= 2 successful inventory
//! scans** AND meet a **minimum age**, must have no restore/migration
//! marker set, and must have had an operator **alert** emitted, before the
//! reconciler deletes it.
//!
//! # Salvage window / liveness
//!
//! "Session alive" is decided by the [`SessionLiveness`] policy. Production
//! wraps the one canonical executor-liveness policy
//! ([`ExecutorPresenceRegistry`]); the reconciler's `salvage_window` is
//! constrained to be **>= `reattach_window`** (§6) so the reaper can never
//! destroy an executor the presence subsystem still considers reattachable.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use ah_cloud_vm::{CloudOrchestrator, ListFilter, TaggedResource};
use ah_local_db::{
    AH_LEASE_TAG, AH_OWNER_TAG, AnyPool, DesiredState, InstanceLease, LeaseKind, LeaseState,
    LeaseStore, ObservedUnknown, OperationsStore, QuarantineStore, owner_tags,
};
use ah_vm::{VmError, VmState};
use async_trait::async_trait;
use tracing::{info, warn};

/// Liveness policy the reconciler consults to decide whether a `running`
/// lease's executor is still alive (within the salvage window §6). This is
/// the one canonical executor-liveness signal — production wraps
/// `ExecutorPresenceRegistry`; tests provide a deterministic stub.
#[async_trait]
pub trait SessionLiveness: Send + Sync {
    /// Returns `true` when the lease's session/executor is still considered
    /// alive — reachable / re-heartbeating within `salvage_window`, the
    /// EFFECTIVE window for this pass (the configured window, or the longer
    /// coordinated-upgrade extension §6). So the lease must be renewed rather
    /// than reaped while the executor re-heartbeats within that window.
    async fn is_live(&self, lease: &InstanceLease, salvage_window: Duration) -> bool;
}

/// Configuration thresholds for one reconcile pass (§3 / §6).
#[derive(Debug, Clone)]
pub struct ReconcileConfig {
    /// Deployment id stamped as `ah-owner` (I2); the inventory filter.
    pub deployment_id: String,
    /// A `creating` lease older than this with no matching resource is
    /// marked `failed` (§3). Measured against `created_at`.
    pub creating_ttl: Duration,
    /// Salvage window (§6): a `running` lease whose executor re-heartbeats
    /// within this window is NOT reaped. MUST be >= the presence
    /// `reattach_window`; [`ReconcileConfig::new`] clamps it up.
    pub salvage_window: Duration,
    /// Minimum age before an unknown resource may be deleted (§3 step 2).
    pub quarantine_min_age: Duration,
    /// Distinct successful inventory scans an unknown resource must persist
    /// across before deletion (§3 step 2; spec minimum is 2).
    pub quarantine_min_scans: i64,
    /// When set, destructive reconciliation is disabled (quarantine-only
    /// mode) — the DB-restore runbook (§3) brings the server up like this.
    /// This is the deletion kill-switch the [`RestoreRunbook`] toggles: it
    /// stays `true` for the entire runbook and only flips to `false` (resuming
    /// normal reaping) once reconciliation completes AND the operator has
    /// approved the remaining unknown set.
    pub quarantine_only: bool,
    /// When `Some`, the reconciler is operating the DB-restore runbook (§3):
    /// it came up after a PITR/restore, so a tagged resource with no lease can
    /// legitimately be live work the restore rewound. Destructive reconcile is
    /// force-disabled while this is set regardless of `quarantine_only`, and
    /// the runbook drives the explicit inventory→compare→reconstruct→approve→
    /// resume sequence.
    pub restore: Option<RestoreMode>,
    /// The maximum session lifetime (Executor-Enrollment §3.1.1, K2,
    /// decision D5): the deadline of a `session_instance` lease recorded
    /// without one is its `created_at` plus this. A lease that records its
    /// `expires_at` is held to that. Defaults to
    /// [`ah_local_db::DEFAULT_MAX_SESSION_LIFETIME_SECS`].
    pub max_session_lifetime: Duration,
}

/// DB-restore runbook state (Durable-Execution-State-and-HA §3 / M8d).
///
/// Realizes the operational restore procedure as a switchable MODE rather than
/// an automatic reap:
///
/// 1. bring up in **quarantine-only mode** — destructive reconciliation is
///    disabled (enforced by [`Reconciler`] whenever `restore.is_some()`);
/// 2. **inventory every provider account/region** before re-enabling deletion;
/// 3. compare each resource's **creation time against the restored DB
///    horizon** — resources newer than the horizon are EXPECTED to be unknown;
/// 4. **reconstruct leases** wherever ownership can be proven from tags
///    (`ah-lease-id`) / recorded handles;
/// 5. require **operator approval** for the remaining unknown set;
/// 6. resume normal reaping **only after** reconciliation completes.
#[derive(Debug, Clone)]
pub struct RestoreMode {
    /// The restored database horizon (RFC-3339 UTC): the point-in-time the DB
    /// was restored to. A resource created strictly after this is the expected
    /// kind of "unknown" — work the restore rewound — and must NOT be reaped.
    pub db_horizon: String,
    /// Operator approval for the remaining unknown set (resources that are
    /// older than the horizon AND could not be lease-reconstructed). Deletion
    /// stays disabled until this is `true` — the human gate in step 5.
    pub operator_approved_unknown_set: bool,
    /// Set to `true` by [`Reconciler::run_restore_runbook`] once a full
    /// inventory + compare + reconstruct pass has completed. Normal reaping may
    /// only resume when this AND `operator_approved_unknown_set` are both true.
    pub reconciliation_complete: bool,
}

impl RestoreMode {
    /// Start a restore runbook at the given restored DB horizon. Approval and
    /// completion both start `false` — the runbook must run + the operator must
    /// approve before normal reaping resumes.
    pub fn new(db_horizon: impl Into<String>) -> Self {
        Self {
            db_horizon: db_horizon.into(),
            operator_approved_unknown_set: false,
            reconciliation_complete: false,
        }
    }

    /// Whether normal destructive reaping is allowed to resume: reconciliation
    /// has completed AND the operator approved the remaining unknown set.
    pub fn may_resume_reaping(&self) -> bool {
        self.reconciliation_complete && self.operator_approved_unknown_set
    }
}

/// The disposition of one tagged-but-unleased resource under the restore
/// runbook (§3 step 3/4/5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestoreDisposition {
    /// Created strictly after the restored DB horizon → EXPECTED unknown (work
    /// the restore rewound). Never reaped; recorded + alerted, left running.
    NewerThanHorizon,
    /// Ownership proven from the `ah-lease-id` tag (or recorded vm_id handle):
    /// the lease can be reconstructed, so the resource is adopted, not reaped.
    LeaseReconstructable,
    /// Older than the horizon AND not lease-reconstructable: goes into the
    /// operator-approval set. Deletion requires explicit approval.
    RequiresOperatorApproval,
}

/// One entry in the restore-runbook report: a tagged resource and how the
/// runbook classified it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreFinding {
    pub orchestrator: String,
    pub vm_id: String,
    pub lease_id: Option<String>,
    pub created_at: Option<String>,
    pub disposition: RestoreDisposition,
}

/// Summary of one restore-runbook pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RestoreRunbookReport {
    /// Orchestrators whose inventory returned "state unknown" (exit 47) — the
    /// runbook cannot complete while any account is un-inventoried.
    pub deferred_orchestrators: Vec<String>,
    /// Why each of [`Self::deferred_orchestrators`] was deferred, by
    /// orchestrator: the adapter's or the lease store's error (M20 records it
    /// on the restore barrier's row, where `status` shows it).
    pub deferral_reasons: BTreeMap<String, String>,
    /// Every tagged-but-unleased resource and its disposition.
    pub findings: Vec<RestoreFinding>,
    /// Leases reconstructed (adopted) from proven ownership this pass.
    pub reconstructed_leases: Vec<String>,
    /// The remaining unknown set requiring operator approval before deletion.
    pub requires_operator_approval: Vec<String>,
    /// `true` once a full inventory completed with no deferred orchestrator —
    /// the precondition for resuming reaping (with operator approval).
    pub reconciliation_complete: bool,
}

impl ReconcileConfig {
    /// Build a config, clamping `salvage_window` up to `reattach_window`
    /// (§6: the reaper must never destroy a still-reattachable executor).
    pub fn new(deployment_id: impl Into<String>, reattach_window: Duration) -> Self {
        let salvage_window = reattach_window;
        Self {
            deployment_id: deployment_id.into(),
            creating_ttl: Duration::from_secs(600),
            salvage_window,
            quarantine_min_age: Duration::from_secs(3600),
            quarantine_min_scans: 2,
            quarantine_only: false,
            restore: None,
            max_session_lifetime: Duration::from_secs(
                ah_local_db::DEFAULT_MAX_SESSION_LIFETIME_SECS,
            ),
        }
    }

    /// Set the maximum session lifetime ([`Self::max_session_lifetime`]).
    pub fn with_max_session_lifetime(mut self, lifetime: Duration) -> Self {
        self.max_session_lifetime = lifetime;
        self
    }

    /// Enter the DB-restore runbook mode at the given restored DB horizon. This
    /// force-disables destructive reconciliation (sets `quarantine_only`) until
    /// the runbook completes and the operator approves the unknown set.
    pub fn with_restore_mode(mut self, restore: RestoreMode) -> Self {
        self.quarantine_only = true;
        self.restore = Some(restore);
        self
    }

    /// Whether destructive reaping is currently permitted. Reaping is disabled
    /// while `quarantine_only` is set OR while a restore runbook is active and
    /// not yet cleared to resume (reconciliation complete + operator approval).
    pub fn destructive_reaping_allowed(&self) -> bool {
        if let Some(restore) = &self.restore {
            if !restore.may_resume_reaping() {
                return false;
            }
        }
        !self.quarantine_only
    }

    /// Set the salvage window, clamped up to `reattach_window` so it can
    /// never be shorter than the presence subsystem's reattach grace.
    pub fn with_salvage_window(mut self, want: Duration, reattach_window: Duration) -> Self {
        self.salvage_window = want.max(reattach_window);
        self
    }
}

/// Counters/gauges the reconciler exports via the existing metrics facility.
/// Plain atomics + a [`ReconcileMetrics::snapshot`] read, matching the
/// `tray_metrics` style (no external prometheus dependency in this tree).
#[derive(Debug, Default)]
pub struct ReconcileMetrics {
    /// Resources discovered with our owner tag but no live, reconciled lease
    /// (orphans + quarantined unknowns) at the end of the last pass. Trends
    /// to 0 as the reaper cleans up.
    leaked_resources: AtomicU64,
    /// Total resources reaped (orphan-after-crash + abandoned `running`).
    reaps_total: AtomicU64,
    /// Sum of reap latencies in milliseconds (paired with `reaps_total` for
    /// a mean; `reap_latency_max_ms` gives the tail).
    reap_latency_ms_sum: AtomicU64,
    /// Maximum observed reap latency in milliseconds.
    reap_latency_max_ms: AtomicU64,
    /// `creating` leases past TTL marked `failed`.
    failed_creates: AtomicU64,
    /// Unknown resources currently held in quarantine (not yet deleted).
    quarantined: AtomicU64,
    /// Unknown resources deleted after the quarantine threshold elapsed.
    quarantine_deletes: AtomicU64,
}

/// Immutable view of [`ReconcileMetrics`] for export/inspection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReconcileMetricsSnapshot {
    pub leaked_resources: u64,
    pub reaps_total: u64,
    pub reap_latency_ms_sum: u64,
    pub reap_latency_max_ms: u64,
    pub failed_creates: u64,
    pub quarantined: u64,
    pub quarantine_deletes: u64,
}

impl ReconcileMetrics {
    fn record_reap(&self, latency: Duration) {
        let ms = latency.as_millis() as u64;
        self.reaps_total.fetch_add(1, Ordering::Relaxed);
        self.reap_latency_ms_sum.fetch_add(ms, Ordering::Relaxed);
        self.reap_latency_max_ms.fetch_max(ms, Ordering::Relaxed);
    }

    fn set_leaked(&self, n: u64) {
        self.leaked_resources.store(n, Ordering::Relaxed);
    }
    fn set_quarantined(&self, n: u64) {
        self.quarantined.store(n, Ordering::Relaxed);
    }
    fn inc_failed_create(&self) {
        self.failed_creates.fetch_add(1, Ordering::Relaxed);
    }
    fn inc_quarantine_delete(&self) {
        self.quarantine_deletes.fetch_add(1, Ordering::Relaxed);
    }

    /// Read every counter/gauge.
    pub fn snapshot(&self) -> ReconcileMetricsSnapshot {
        ReconcileMetricsSnapshot {
            leaked_resources: self.leaked_resources.load(Ordering::Relaxed),
            reaps_total: self.reaps_total.load(Ordering::Relaxed),
            reap_latency_ms_sum: self.reap_latency_ms_sum.load(Ordering::Relaxed),
            reap_latency_max_ms: self.reap_latency_max_ms.load(Ordering::Relaxed),
            failed_creates: self.failed_creates.load(Ordering::Relaxed),
            quarantined: self.quarantined.load(Ordering::Relaxed),
            quarantine_deletes: self.quarantine_deletes.load(Ordering::Relaxed),
        }
    }
}

/// The horizon a `latest` restore compares creation times with: no resource
/// is newer than it (M20).
const LATEST_HORIZON: &str = "9999-12-31T23:59:59Z";

/// The singleton job the periodic reconciler runs under (FHA-M8 G5).
pub const RECONCILER_JOB: &str = "reconciler";

/// What a fenced pass checks its term against ([`Reconciler::with_fence`]).
struct ReconcileFence {
    job: &'static str,
    leases: ah_local_db::SingletonLeaseStore,
    node_id: String,
}

/// Summary of one reconcile pass (for logs/tests).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReconcileReport {
    /// The pass stopped because this replica no longer held its singleton
    /// lease at the term it started with (FHA-M8 G5): the effects listed here
    /// were taken under that term, the rest are the new holder's. The fence is
    /// check-then-act ([`Reconciler::reconcile_once_as`]): the last effect
    /// listed may have completed after the lease moved.
    pub fenced_out: bool,
    /// M20: the durable restore barrier was closed, so the pass reconciled the
    /// restore (or stopped) and took no destructive effect.
    pub restore_barrier_closed: bool,
    /// Orchestrators whose inventory returned "state unknown" (exit `47`):
    /// destructive action was deferred for them.
    pub deferred_orchestrators: Vec<String>,
    /// Leases reaped (orphan-after-crash + abandoned `running`).
    pub reaped: Vec<String>,
    /// Leases renewed (resource present + session live).
    pub renewed: Vec<String>,
    /// `session_instance` leases found past their hard deadline this pass
    /// (K2, decision D5): their goal set to `terminated` and their SVIDs
    /// revoked. Reaping the resource follows the `desired=terminated` rule.
    pub deadline_expired: Vec<String>,
    /// Hosted sessions found past their hard deadline this pass whose
    /// executor was told the session ended (`EndSession`; Batch K2c-2, D5
    /// and D8), whether or not they have a `session_instance` lease.
    pub sessions_ended_at_deadline: Vec<String>,
    /// `creating` leases marked `failed`.
    pub failed: Vec<String>,
    /// Hosts driven to observed `stopped`.
    pub stopped_hosts: Vec<String>,
    /// Hosts (re)driven to `running` after a start.
    pub started_hosts: Vec<String>,
    /// Unknown resources recorded in quarantine this pass (not deleted).
    pub quarantined: Vec<String>,
    /// Unknown resources deleted after the quarantine threshold.
    pub quarantine_deleted: Vec<String>,
    /// §4/§5: lingering `uncertain` operation rows resolved this pass by
    /// consulting their owning lease's reconciled state — `operation_id`s
    /// transitioned to `succeeded` (the tagged resource was adopted-by-tag).
    pub uncertain_ops_succeeded: Vec<String>,
    /// §4/§5: lingering `uncertain` operation rows resolved to `failed` this
    /// pass because their owning lease reconciled to a terminal failure.
    pub uncertain_ops_failed: Vec<String>,
    /// M6 (§6): the EFFECTIVE salvage window this pass used, in seconds — the
    /// configured window, or the longer coordinated-upgrade extension while one
    /// is durably active. Surfaced so a hot-upgrade test can prove the window
    /// was actually widened across the bounce.
    pub salvage_window_secs: u64,
}

/// The reconciler. One per deployment; holds the lease pool, the set of
/// `(orchestrator, adapter)` to inventory, the liveness policy, the config,
/// and the metrics handle.
pub struct Reconciler {
    pool: AnyPool,
    orchestrators: HashMap<String, Arc<dyn CloudOrchestrator>>,
    /// Orchestrators inventoried only once the lease store holds a lease for
    /// them (see [`Self::with_lease_gated_orchestrators`]).
    lease_gated: std::collections::HashSet<String>,
    liveness: Arc<dyn SessionLiveness>,
    config: ReconcileConfig,
    metrics: Arc<ReconcileMetrics>,
    /// FHA-M8 (G5): the singleton job whose lease the pass runs under, the
    /// lease store and this replica's node id its effects are fenced with
    /// ([`Self::reconcile_once_as`]); `None` on a single node.
    fence: Option<ReconcileFence>,
}

impl Reconciler {
    /// Construct a reconciler.
    pub fn new(
        pool: AnyPool,
        orchestrators: HashMap<String, Arc<dyn CloudOrchestrator>>,
        liveness: Arc<dyn SessionLiveness>,
        config: ReconcileConfig,
    ) -> Self {
        Self {
            pool,
            orchestrators,
            lease_gated: std::collections::HashSet::new(),
            liveness,
            config,
            metrics: Arc::new(ReconcileMetrics::default()),
            fence: None,
        }
    }

    /// Fence every effect of a pass on the term this replica holds singleton
    /// `job`'s lease at (FHA-AREQ8, FHA-M8 G5): see
    /// [`Self::reconcile_once_as`]. The periodic reconciler runs under
    /// [`RECONCILER_JOB`]; crash recovery's reconcile under its own job.
    pub fn with_fence(
        mut self,
        job: &'static str,
        leases: ah_local_db::SingletonLeaseStore,
        node_id: String,
    ) -> Self {
        self.fence = Some(ReconcileFence {
            job,
            leases,
            node_id,
        });
        self
    }

    /// M20: while the durable restore barrier is closed, a pass runs the
    /// restore runbook's steps 2-4 instead of reconciling destructively: it
    /// inventories every account, records each one's progress in the barrier
    /// row, and marks the restore reconciled once every account is
    /// inventoried (`specs/Durable-Execution-State-and-HA.md` § 3, "The
    /// barrier row and its lifecycle"). It deletes and stops nothing.
    async fn reconcile_under_barrier(&self, report: &mut ReconcileReport) {
        report.restore_barrier_closed = true;
        let barrier = ah_local_db::RestoreBarrierStore::new(&self.pool);
        let closed = match barrier.closed().await {
            Ok(closed) => closed,
            Err(error) => {
                warn!(%error, "M20: reading the restore barrier failed; nothing destructive this pass");
                return;
            }
        };
        // The earliest restored horizon governs; `latest` (every archived
        // change replayed) makes no resource newer than the horizon.
        let horizon = closed
            .iter()
            .map(|row| {
                if row.restored_horizon == "latest" {
                    LATEST_HORIZON.to_string()
                } else {
                    row.restored_horizon.clone()
                }
            })
            .min()
            .unwrap_or_else(|| LATEST_HORIZON.to_string());
        info!(
            restores = closed.len(),
            horizon = %horizon,
            "M20: the restore barrier is closed; reconciling the restore, deleting nothing"
        );
        let runbook = self.run_restore_runbook_with(&RestoreMode::new(horizon)).await;
        let accounts: Vec<String> = self.orchestrators.keys().cloned().collect();
        let restore_ids: Vec<&str> = closed.iter().map(|row| row.restore_id.as_str()).collect();
        for account in &accounts {
            let outcome = if runbook.deferred_orchestrators.contains(account) {
                let reason = runbook
                    .deferral_reasons
                    .get(account)
                    .map_or("inventory deferred", String::as_str);
                // Every pass, so the hub's log shows what holds the restore.
                warn!(
                    account,
                    reason,
                    restores = ?restore_ids,
                    "M20: an account could not be inventoried; the restore stays unreconciled \
                     until it is, or until an operator who knows the deployment has nothing \
                     there excludes it (`ah server restore-barrier exclude --restore-id <id> \
                     --account <account> --operator <name>`)"
                );
                ah_local_db::restore_barriers::InventoryOutcome::Deferred { reason }
            } else {
                ah_local_db::restore_barriers::InventoryOutcome::Inventoried
            };
            if let Err(error) = barrier.record_inventory(account, outcome).await {
                warn!(account, %error, "M20: recording a restore's inventory progress failed");
            }
        }
        match barrier.mark_reconciled(&accounts).await {
            Ok(marked) if !marked.is_empty() => info!(
                restores = ?marked,
                "M20: every account is inventoried; the restore awaits the operator's approval"
            ),
            Ok(_) => {}
            Err(error) => warn!(%error, "M20: marking a restore reconciled failed"),
        }
        report.deferred_orchestrators = runbook.deferred_orchestrators;
    }

    /// Whether the pass must stop before its next effect: its singleton term
    /// was superseded ([`Self::fenced_out`]), or the restore barrier closed
    /// mid-pass (M20). Records which in `report`. A barrier that cannot be
    /// read counts as closed.
    async fn stop_before_effect(
        &self,
        term: Option<ah_local_db::LeaseTerm>,
        report: &mut ReconcileReport,
    ) -> bool {
        if self.fenced_out(term).await {
            report.fenced_out = true;
            return true;
        }
        let closed = ah_local_db::RestoreBarrierStore::new(&self.pool)
            .is_closed()
            .await
            .unwrap_or_else(|error| {
                warn!(%error, "M20: reading the restore barrier failed; stopping this pass");
                true
            });
        if closed {
            report.restore_barrier_closed = true;
        }
        closed
    }

    /// Whether the pass must stop because this replica no longer holds the
    /// reconciler's lease at `term`: a peer took the job over, or this holder
    /// stalled past its deadline. Checked in the database
    /// (`SingletonLeaseStore::begin_fenced`) before each effect, so an effect
    /// is taken only under a current term. A cloud call cannot join that
    /// transaction; it is idempotent and reconciled (§ "Fencing external side
    /// effects"), and a stale holder stops before its next one. A failed check
    /// counts as lost: the holder cannot prove its term.
    ///
    /// This is check-then-act, not G5's in-transaction fence: the check's
    /// transaction is rolled back before the effect, and a VM or resource
    /// delete cannot share a database transaction. A pass can therefore still
    /// finish the one effect it began before its lease moved; that window is
    /// bounded by one effect's duration, and the M3 reapers stay idempotent
    /// across replicas so a second holder repeating it does no harm.
    async fn fenced_out(&self, term: Option<ah_local_db::LeaseTerm>) -> bool {
        let (Some(fence), Some(term)) = (&self.fence, term) else {
            return false;
        };
        let token = ah_local_db::FencingToken {
            job: fence.job.to_string(),
            node_id: fence.node_id.clone(),
            term,
        };
        match fence.leases.begin_fenced(&token).await {
            Ok(Some(tx)) => {
                // Only the check: nothing to write, so release the row lock.
                if let Err(error) = tx.rollback().await {
                    warn!(%error, "M3: releasing the reconciler's fence check failed");
                }
                false
            }
            Ok(None) => {
                warn!(
                    job = fence.job,
                    node_id = %fence.node_id,
                    term = term.0,
                    "M3: the reconcile's singleton lease moved to a peer or expired; stopping \
                     this pass"
                );
                true
            }
            Err(error) => {
                warn!(%error, "M3: the reconciler's fence check failed; stopping this pass");
                true
            }
        }
    }

    /// Inventory the orchestrators `ids` in the periodic pass only once the
    /// lease store holds a lease for them, in any state, deciding afresh on
    /// every pass (so a lease a launch writes after startup brings its
    /// orchestrator in on the next pass, and it stays in from then on).
    ///
    /// For an orchestrator that resolved only because of a built-in default
    /// endpoint ([`crate::agent::cloud_vm_session_launcher::cloud_orchestrator_endpoint_is_default`]):
    /// nothing configured it, so if this deployment never launched on it
    /// there is nothing of ours to find there, and polling an endpoint the
    /// host may not even run would fail and warn every pass
    /// (`specs/Durable-Execution-State-and-HA.md` §3). Terminal leases keep
    /// the gate open because a `failed` create can still leave a resource
    /// that only the inventory finds. Once open, the orchestrator is
    /// inventoried exactly as an ungated one, and a failure is reported and
    /// deferred as usual. The DB-restore runbook ignores the gate: a restored
    /// database lacks exactly the leases the gate would consult.
    pub fn with_lease_gated_orchestrators(mut self, ids: impl IntoIterator<Item = String>) -> Self {
        self.lease_gated.extend(ids);
        self
    }

    /// The lease gate of [`Self::with_lease_gated_orchestrators`]: whether
    /// this pass should inventory `orchestrator_id`. `Ok(true)` for an ungated
    /// orchestrator without touching the store; `Err` carries a lease-store
    /// failure, which the caller handles as its own lease-list error.
    async fn passes_lease_gate(
        &self,
        orchestrator_id: &str,
    ) -> Result<bool, ah_local_db::LeaseError> {
        if !self.lease_gated.contains(orchestrator_id) {
            return Ok(true);
        }
        if LeaseStore::new(&self.pool).any_for_orchestrator(orchestrator_id).await? {
            return Ok(true);
        }
        tracing::debug!(
            orchestrator = %orchestrator_id,
            "M3: orchestrator resolved only to its built-in default endpoint and no lease has \
             ever named it; not inventoried this pass"
        );
        Ok(false)
    }

    /// Shared metrics handle (exported via the existing metrics facility).
    pub fn metrics(&self) -> Arc<ReconcileMetrics> {
        self.metrics.clone()
    }

    /// The startup pass: a single reconcile run the server invokes BEFORE
    /// admitting new launches. Identical mechanism to the periodic pass.
    pub async fn run_startup_pass(&self) -> ReconcileReport {
        info!("M3: running reconciler startup pass before admitting new launches");
        self.reconcile_once().await
    }

    /// Run the **DB-restore runbook** (Durable-Execution-State-and-HA §3 /
    /// M8d). Requires the reconciler to be in restore mode
    /// ([`ReconcileConfig::with_restore_mode`]); returns an error report
    /// otherwise so this can never run destructively by accident.
    ///
    /// The runbook performs, as a single switchable mode:
    ///
    /// 1. **quarantine-only**: destructive reconcile is force-disabled for the
    ///    whole pass (`quarantine_only` is set by `with_restore_mode`);
    /// 2. **inventory every provider account/region** — a `StateUnknown`
    ///    (exit 47) or list error on ANY orchestrator leaves it deferred and
    ///    blocks `reconciliation_complete`;
    /// 3. **compare creation time vs the restored DB horizon** — a resource
    ///    created strictly after the horizon is the EXPECTED unknown
    ///    ([`RestoreDisposition::NewerThanHorizon`]) and is never reaped;
    /// 4. **reconstruct leases** for resources whose ownership is provable from
    ///    the `ah-lease-id` tag (or recorded vm_id handle)
    ///    ([`RestoreDisposition::LeaseReconstructable`]);
    /// 5. the remaining unknowns (older than the horizon, not reconstructable)
    ///    go into the operator-approval set
    ///    ([`RestoreDisposition::RequiresOperatorApproval`]) — deletion is
    ///    withheld until the operator approves.
    ///
    /// It records every unknown resource in the durable quarantine store +
    /// alerts (reusing the §3 quarantine path) and NEVER deletes — even past
    /// the normal threshold — so a restore can never reap live cloud work.
    pub async fn run_restore_runbook(&self) -> RestoreRunbookReport {
        let restore = match &self.config.restore {
            Some(r) => r.clone(),
            None => {
                warn!(
                    "M8d: run_restore_runbook called without restore mode active; refusing to run"
                );
                return RestoreRunbookReport::default();
            }
        };
        self.run_restore_runbook_with(&restore).await
    }

    /// [`Self::run_restore_runbook`] under `restore`: the durable restore
    /// barrier's reconciliation runs it with the barrier's horizon (M20).
    async fn run_restore_runbook_with(&self, restore: &RestoreMode) -> RestoreRunbookReport {
        let mut report = RestoreRunbookReport::default();
        let restore = restore.clone();

        info!(
            db_horizon = %restore.db_horizon,
            "M8d: running DB-restore runbook (quarantine-only; will not reap live cloud resources)"
        );

        let scan_id = ah_local_db::instance_leases::now_iso8601_pub();
        let mut all_inventoried = true;

        for (orchestrator_id, adapter) in &self.orchestrators {
            // No lease gate here: the runbook must inventory every provider
            // account (§3 "Database restore"), and a restored database lacks
            // precisely the post-horizon leases the gate would consult.
            // Step 2: inventory THIS provider account/region.
            let filter = ListFilter {
                tags: owner_tags(&self.config.deployment_id).into_iter().collect(),
            };
            let discovered = match list_tagged_resource_inventory(adapter, filter).await {
                Ok(v) => v,
                Err(e) => {
                    warn!(
                        orchestrator = %orchestrator_id,
                        error = %e,
                        "M8d: restore-runbook inventory failed; cannot complete reconciliation while an account is un-inventoried"
                    );
                    report
                        .deferral_reasons
                        .insert(orchestrator_id.clone(), format!("inventory failed: {e}"));
                    report.deferred_orchestrators.push(orchestrator_id.clone());
                    all_inventoried = false;
                    continue;
                }
            };

            let store = LeaseStore::new(&self.pool);
            let leases = match store.list_active_by_orchestrator(orchestrator_id).await {
                Ok(l) => l,
                Err(e) => {
                    warn!(orchestrator = %orchestrator_id, error = %e, "M8d: restore-runbook lease list failed");
                    report
                        .deferral_reasons
                        .insert(orchestrator_id.clone(), format!("lease list failed: {e}"));
                    report.deferred_orchestrators.push(orchestrator_id.clone());
                    all_inventoried = false;
                    continue;
                }
            };
            let known_lease_ids: std::collections::HashSet<String> =
                leases.iter().map(|l| l.lease_id.clone()).collect();
            let known_vm_ids: std::collections::HashSet<String> = leases
                .iter()
                .filter_map(|l| l.vm_id.clone())
                .filter(|id| !id.is_empty())
                .collect();

            for r in &discovered {
                let lease_tag = r.tags.get(AH_LEASE_TAG).cloned();
                // A resource that maps to a live lease is already tracked —
                // nothing for the runbook to classify.
                let is_known =
                    lease_tag.as_ref().map(|lid| known_lease_ids.contains(lid)).unwrap_or(false)
                        || known_vm_ids.contains(&r.vm_id);
                if is_known {
                    continue;
                }

                // Record + alert in the durable quarantine store (NEVER delete
                // in restore mode), reusing the §3 discipline.
                let mut total_quarantined = 0u64;
                self.handle_unknown(
                    adapter,
                    orchestrator_id,
                    r,
                    &scan_id,
                    &mut ReconcileReport::default(),
                    &mut total_quarantined,
                )
                .await;

                // Step 3/4/5: classify this unknown resource.
                let disposition = if created_after_horizon(&r.created_at, &restore.db_horizon) {
                    RestoreDisposition::NewerThanHorizon
                } else if lease_tag.is_some() {
                    // Ownership provable from the I2 tag → reconstruct the lease.
                    if let Some(lid) = &lease_tag {
                        if self.reconstruct_lease_from_tag(orchestrator_id, r, lid).await {
                            report.reconstructed_leases.push(lid.clone());
                        }
                    }
                    RestoreDisposition::LeaseReconstructable
                } else {
                    // Older than horizon (or creation time unknown) AND no
                    // provable ownership → the operator-approval set.
                    report.requires_operator_approval.push(r.vm_id.clone());
                    RestoreDisposition::RequiresOperatorApproval
                };

                report.findings.push(RestoreFinding {
                    orchestrator: orchestrator_id.clone(),
                    vm_id: r.vm_id.clone(),
                    lease_id: lease_tag,
                    created_at: r.created_at.clone(),
                    disposition,
                });
            }
        }

        // Step 6 precondition: reconciliation is only "complete" when every
        // account was inventoried. Normal reaping additionally requires the
        // operator to have approved the unknown set (checked by
        // `RestoreMode::may_resume_reaping`).
        report.reconciliation_complete = all_inventoried;

        info!(
            findings = report.findings.len(),
            reconstructed = report.reconstructed_leases.len(),
            requires_approval = report.requires_operator_approval.len(),
            deferred = report.deferred_orchestrators.len(),
            reconciliation_complete = report.reconciliation_complete,
            "M8d: DB-restore runbook pass complete (no resources reaped)"
        );
        report
    }

    /// Reconstruct (adopt) a durable lease for a tagged-but-unleased resource
    /// whose ownership is proven by its `ah-lease-id` tag — §3 step 4. Records
    /// the lease in `creating`/`running` so the next normal reconcile renews it
    /// instead of quarantining it. Returns `true` on a successful adopt.
    async fn reconstruct_lease_from_tag(
        &self,
        orchestrator_id: &str,
        resource: &TaggedResource,
        lease_id: &str,
    ) -> bool {
        let store = LeaseStore::new(&self.pool);
        // If the lease already exists (e.g. partial restore), nothing to do.
        if matches!(store.get(lease_id).await, Ok(Some(_))) {
            return true;
        }
        let tenant = resource
            .tags
            .get("ah-tenant")
            .cloned()
            .unwrap_or_else(|| ah_local_db::DEFAULT_TENANT_ID.to_string());
        // The real team from the resource's `ah-team` tag, when present; NULL
        // (org-level) otherwise. We no longer fall back to the org id — team_id is
        // a nullable sub-scope, never an org placeholder (OT5 follow-up).
        let team = resource.tags.get("ah-team").cloned();
        let params = ah_local_db::IntendParams {
            lease_id: lease_id.to_string(),
            org_id: tenant,
            team_id: team,
            orchestrator: orchestrator_id.to_string(),
            lease_kind: LeaseKind::SessionInstance,
            session_id: resource.session_group_id.clone(),
            session_group_id: resource.session_group_id.clone(),
            shard_id: None,
            region: None,
            attributes: None,
            expires_at: None,
        };
        if let Err(e) = store.intend(&params).await {
            warn!(orchestrator = %orchestrator_id, lease_id = %lease_id, error = %e, "M8d: lease reconstruction (intend) failed");
            return false;
        }
        // Adopt the substrate id + drive to running so the next normal pass
        // renews rather than re-quarantines it.
        let _ = store
            .record_substrate_id(
                lease_id,
                Some(resource.vm_id.as_str()),
                resource.cloud_resource_uri.as_deref(),
            )
            .await;
        let _ = store.mark_running(lease_id, None).await;
        info!(
            orchestrator = %orchestrator_id,
            lease_id = %lease_id,
            vm_id = %resource.vm_id,
            "M8d: reconstructed lease from proven ownership tag (adopted, not reaped)"
        );
        true
    }

    /// M6 (§6): the EFFECTIVE salvage window for the current pass. It is the
    /// configured `salvage_window` (already clamped `>= reattach_window` at
    /// construction), widened to the durable coordinated-upgrade extension while
    /// one is active for this deployment. The extension lives in the
    /// `salvage_window_extensions` table (DB-time deadline), so a successor
    /// daemon that just bounced reads the still-active window and salvages
    /// in-flight sessions instead of reaping them.
    async fn effective_salvage_window(&self) -> Duration {
        let configured = self.config.salvage_window;
        let store = ah_local_db::SalvageWindowStore::new(&self.pool);
        match store.active_window_secs(&self.config.deployment_id).await {
            Ok(Some(secs)) if secs > 0 => {
                let extended = Duration::from_secs(secs as u64);
                if extended > configured {
                    info!(
                        deployment = %self.config.deployment_id,
                        configured_secs = configured.as_secs(),
                        extended_secs = extended.as_secs(),
                        "M6: coordinated-upgrade salvage-window extension is active; \
                         widening the salvage window for this reconcile pass"
                    );
                    return extended;
                }
                configured
            }
            Ok(_) => configured,
            Err(e) => {
                warn!(
                    deployment = %self.config.deployment_id,
                    error = %e,
                    "M6: could not read salvage-window extension; using configured window"
                );
                configured
            }
        }
    }

    /// Run one full reconcile pass over every orchestrator.
    pub async fn reconcile_once(&self) -> ReconcileReport {
        self.reconcile_once_as(None).await
    }

    /// [`Self::reconcile_once`] as the holder of the reconciler's singleton
    /// lease at `term` (FHA-M8 G5). With a fence ([`Self::with_fence`]) and a
    /// term, the pass checks the term before each of its effects (the deadline
    /// enforcement, each lease it reconciles, each unknown resource, the
    /// operation-ledger hygiene) and stops at the first check a peer's
    /// takeover fails, leaving the rest to the new holder; the report says so
    /// ([`ReconcileReport::fenced_out`]). The check is check-then-act (see
    /// `Self::fenced_out`): an effect begun before the lease moved can still
    /// complete, so every effect of the pass stays idempotent across
    /// replicas. Every `db-claimed` caller passes `Some(term)`;
    /// [`Self::reconcile_once`] (no term) is for a single node.
    pub async fn reconcile_once_as(&self, term: Option<ah_local_db::LeaseTerm>) -> ReconcileReport {
        let mut report = ReconcileReport::default();
        // A monotonic per-pass token so the quarantine store counts this as
        // exactly one distinct scan even across paginated/duplicate sightings.
        let scan_id = ah_local_db::instance_leases::now_iso8601_pub();
        let mut total_leaked: u64 = 0;
        let mut total_quarantined: u64 = 0;

        // --- M6 (§6): compute the EFFECTIVE salvage window for this pass. ---
        // It is the configured `salvage_window` (>= reattach_window, clamped at
        // construction), widened to a coordinated-upgrade extension while one is
        // durably active for this deployment. The extension is durable so a
        // bounced successor's startup pass honours the longer window before it
        // admits new launches: a `running` lease whose executor re-heartbeats
        // within this window is salvaged, not reaped, across the upgrade.
        let salvage_window = self.effective_salvage_window().await;
        report.salvage_window_secs = salvage_window.as_secs();

        if self.fenced_out(term).await {
            report.fenced_out = true;
            return report;
        }
        // M20: a closed restore barrier turns the pass into the restore's
        // reconciliation, which deletes and stops nothing. A barrier that
        // cannot be read counts as closed.
        match ah_local_db::RestoreBarrierStore::new(&self.pool).is_closed().await {
            Ok(false) => {}
            Ok(true) => {
                self.reconcile_under_barrier(&mut report).await;
                return report;
            }
            Err(error) => {
                warn!(%error, "M20: reading the restore barrier failed; nothing destructive this pass");
                report.restore_barrier_closed = true;
                return report;
            }
        }
        // --- K2, decision D5: a session instance ends. Past its deadline a
        //     `session_instance` lease is torn down and its SVIDs revoked,
        //     before (and whatever) the inventory below finds. ---
        self.enforce_session_deadlines(&mut report).await;
        self.end_hosted_sessions_past_deadline(&mut report).await;

        for (orchestrator_id, adapter) in &self.orchestrators {
            // --- Lease gate for an orchestrator nobody configured (§3). ---
            // The gate only decides WHETHER to inventory; the leases this pass
            // reconciles are still read after the inventory below, so a lease
            // and resource created between the two reads are matched rather
            // than the resource looking unknown.
            match self.passes_lease_gate(orchestrator_id).await {
                Ok(true) => {}
                Ok(false) => continue,
                Err(e) => {
                    warn!(orchestrator = %orchestrator_id, error = %e, "M3: lease list failed");
                    report.deferred_orchestrators.push(orchestrator_id.clone());
                    continue;
                }
            }

            // --- Inventory ONCE per (provider, account, region), filtered by
            //     ah-owner (§3). ---
            let filter = ListFilter {
                tags: owner_tags(&self.config.deployment_id).into_iter().collect(),
            };
            let discovered = match list_tagged_resource_inventory(adapter, filter).await {
                Ok(v) => v,
                Err(VmError::StateUnknown(msg)) => {
                    // Adapter exit 47: treat as unknown, reconcile next time —
                    // do NOT take destructive action for this orchestrator.
                    warn!(
                        orchestrator = %orchestrator_id,
                        reason = %msg,
                        "M3: inventory state unknown (exit 47); deferring destructive reconcile for this orchestrator"
                    );
                    report.deferred_orchestrators.push(orchestrator_id.clone());
                    // Still surface live leases as not-yet-confirmed-leaked.
                    continue;
                }
                Err(e) => {
                    warn!(
                        orchestrator = %orchestrator_id,
                        error = %e,
                        "M3: inventory list failed; deferring this orchestrator's reconcile"
                    );
                    report.deferred_orchestrators.push(orchestrator_id.clone());
                    continue;
                }
            };

            // Index discovered resources by their ah-lease-id tag (I2) and by
            // vm_id, so per-lease rules are O(1) lookups. The vm_id index is the
            // fallback for tagless providers (OVH has no instance-tag surface,
            // so its `list_tagged` returns resources WITHOUT an `ah-lease-id`
            // tag; those are matched to a lease by the lease's recorded `vm_id`
            // — the OVH instance id the create returned — instead).
            let mut by_lease: HashMap<String, &TaggedResource> = HashMap::new();
            let mut by_vm_id: HashMap<String, &TaggedResource> = HashMap::new();
            for r in &discovered {
                if let Some(lid) = r.tags.get(AH_LEASE_TAG) {
                    by_lease.insert(lid.clone(), r);
                }
                by_vm_id.insert(r.vm_id.clone(), r);
            }

            // --- Deterministic-name reconciliation (§3, I2 weak-idempotency
            //     clause) for tagless, deterministic-naming providers (OVH). ---
            //
            // OVH advertises `deterministic_naming && !lookup_by_tag` and has no
            // instance-tag surface, so a discovered instance carries NO
            // `ah-lease-id` tag. On a LOST-RESPONSE create the worker marks the
            // op `uncertain` WITHOUT recording a `vm_id`, so a `Creating` lease
            // can be matched by NEITHER tag NOR recorded vm_id — yet the real
            // instance is live under its deterministic NAME. Without a name match
            // it would fail via creating-TTL and the instance would LEAK.
            //
            // The provider-canonical instance NAME is not on `TaggedResource`
            // (the tagless `list_tagged` omits it); it IS on the `list_vms()`
            // `VmInfo` surface. Build a name→vm_id map from `list_vms()` ONCE per
            // pass, but ONLY for adapters that need it, so taggable providers are
            // completely unaffected (no extra list call, no behavior change).
            let name_to_vm_id: HashMap<String, String> =
                if adapter_uses_deterministic_naming(adapter) {
                    match adapter.list_vms() {
                        Ok(vms) => vms
                            .into_iter()
                            .filter(|v| !v.name.is_empty())
                            .map(|v| (v.name, v.id))
                            .collect(),
                        Err(e) => {
                            warn!(
                                orchestrator = %orchestrator_id,
                                error = %e,
                                "M3: list_vms for deterministic-name reconciliation failed; \
                                 skipping name-match this pass for this orchestrator"
                            );
                            HashMap::new()
                        }
                    }
                } else {
                    HashMap::new()
                };

            let store = LeaseStore::new(&self.pool);
            let leases = match store.list_active_by_orchestrator(orchestrator_id).await {
                Ok(l) => l,
                Err(e) => {
                    warn!(orchestrator = %orchestrator_id, error = %e, "M3: lease list failed");
                    report.deferred_orchestrators.push(orchestrator_id.clone());
                    continue;
                }
            };

            let mut matched_lease_ids: Vec<String> = Vec::new();
            // Track which discovered resources got matched to a lease (by tag or
            // by the vm_id fallback) so the unknown-resource sweep below doesn't
            // re-quarantine a tagless resource we already reconciled by vm_id.
            let mut matched_vm_ids: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            for lease in &leases {
                matched_lease_ids.push(lease.lease_id.clone());
                // Prefer the I2 tag match; fall back to the recorded vm_id for
                // tagless providers (OVH).
                let mut resource = by_lease.get(lease.lease_id.as_str()).copied().or_else(|| {
                    lease
                        .vm_id
                        .as_deref()
                        .filter(|id| !id.is_empty())
                        .and_then(|id| by_vm_id.get(id).copied())
                });

                // --- Deterministic-NAME fallback (lost-response OVH create). ---
                // Only when the lease matched NEITHER a tag NOR a recorded vm_id,
                // it is still un-provisioned (`Creating`/`Intended`), and the
                // adapter is deterministic-naming/tagless. Recompute the expected
                // name from the lease's create-op idempotency token and match it
                // EXACTLY against an instance name in this orchestrator's owned
                // inventory. A hit means the create DID take effect (the
                // lost-response instance); adopt it so future passes match by id.
                if resource.is_none()
                    && !name_to_vm_id.is_empty()
                    && matches!(lease.state, LeaseState::Creating | LeaseState::Intended)
                    && lease.vm_id.as_deref().filter(|id| !id.is_empty()).is_none()
                {
                    if let Some(expected) = self.expected_deterministic_name(lease).await {
                        if let Some(vm_id) = name_to_vm_id.get(&expected) {
                            if let Some(r) = by_vm_id.get(vm_id.as_str()).copied() {
                                info!(
                                    orchestrator = %orchestrator_id,
                                    lease_id = %lease.lease_id,
                                    vm_id = %vm_id,
                                    deterministic_name = %expected,
                                    "M3: adopting lost-response instance by deterministic name \
                                     (tagless provider; matched neither tag nor recorded vm_id)"
                                );
                                resource = Some(r);
                            }
                        }
                    }
                }

                if let Some(r) = resource {
                    matched_vm_ids.insert(r.vm_id.clone());
                }
                if self.stop_before_effect(term, &mut report).await {
                    return report;
                }
                self.reconcile_lease(
                    adapter,
                    lease,
                    resource,
                    salvage_window,
                    &mut report,
                    &mut total_leaked,
                )
                .await;
            }

            // --- Unknown resources: tagged with our owner but no matching
            //     lease → quarantine (NEVER delete on first sight, §3). ---
            for r in &discovered {
                let lease_tag = r.tags.get(AH_LEASE_TAG).cloned();
                let is_known = lease_tag
                    .as_ref()
                    .map(|lid| matched_lease_ids.iter().any(|m| m == lid))
                    .unwrap_or(false)
                    // A tagless resource (OVH) already matched to a lease by its
                    // recorded vm_id is known too, and must not be quarantined.
                    || matched_vm_ids.contains(&r.vm_id);
                if is_known {
                    continue;
                }
                if self.stop_before_effect(term, &mut report).await {
                    return report;
                }
                self.handle_unknown(
                    adapter,
                    orchestrator_id,
                    r,
                    &scan_id,
                    &mut report,
                    &mut total_quarantined,
                )
                .await;
            }

            // --- §4/§5 op-ledger hygiene: resolve lingering `uncertain`
            //     operation rows for THIS orchestrator's owned leases. An
            //     ambiguous create timeout leaves the op `uncertain`
            //     (operations_worker.rs); the lease half recovers above
            //     (adopt-by-tag → running, or failed/terminated), but the op
            //     ROW would otherwise linger forever. Consult the owning
            //     lease's NOW-reconciled state and close the op out. Scoped by
            //     the owning lease's `orchestrator` so we only resolve ops this
            //     orchestrator pass owns — never ops fenced to another
            //     orchestrator/shard. (Scoping by orchestrator rather than the
            //     active-lease set means a just-failed/terminated lease's op is
            //     still resolved this pass.) ---
            if self.stop_before_effect(term, &mut report).await {
                return report;
            }
            self.resolve_uncertain_ops(orchestrator_id, &mut report).await;
        }

        self.metrics.set_leaked(total_leaked + total_quarantined);
        self.metrics.set_quarantined(total_quarantined);
        self.forget_reaped_routes(&report).await;
        info!(
            reaped = report.reaped.len(),
            renewed = report.renewed.len(),
            failed = report.failed.len(),
            stopped = report.stopped_hosts.len(),
            started = report.started_hosts.len(),
            quarantined = report.quarantined.len(),
            quarantine_deleted = report.quarantine_deleted.len(),
            deferred = report.deferred_orchestrators.len(),
            "M3: reconcile pass complete"
        );
        report
    }

    /// FHA-M9 (G2): a session whose lease this pass reaped loses its executor
    /// route row, so a route never outlives its session
    /// (`specs/Durable-Execution-State-and-HA.md` § 4, "Route rows name a
    /// session's executor"). Best effort: a row left behind names an executor
    /// with no live gateway row, which is answered unreachable at once.
    async fn forget_reaped_routes(&self, report: &ReconcileReport) {
        let leases = LeaseStore::new(&self.pool);
        let routes = ah_local_db::ExecutorSessionRouteStore::new(&self.pool);
        for lease_id in &report.reaped {
            let Ok(Some(lease)) = leases.get(lease_id).await else {
                continue;
            };
            if let Some(session_id) = lease.session_id.as_deref() {
                if let Err(error) = routes.delete(session_id).await {
                    warn!(lease_id, session_id, %error, "M3: deleting a reaped session's route failed");
                }
            }
        }
    }

    /// Executor-Enrollment §3.1.1, K2, decision D5: end every
    /// `session_instance` lease past its hard deadline
    /// ([`ah_local_db::session_instance_deadline`], measured in database time).
    ///
    /// The lease's goal becomes `terminated`, so the per-orchestrator pass
    /// deletes its resource and confirms it gone (I3), and every SVID issued
    /// for the lease is revoked, which the gateway's live re-check turns into
    /// a closed connection within seconds. Revocation does not wait for the
    /// provider: an inventory that cannot be listed defers the delete, never
    /// the end of the session's identity. Quarantine-only mode defers nothing
    /// here: neither step deletes a resource.
    async fn enforce_session_deadlines(&self, report: &mut ReconcileReport) {
        let store = LeaseStore::new(&self.pool);
        let leases = match store.list_active().await {
            Ok(leases) => leases,
            Err(error) => {
                warn!(error = %error, "K2b: listing leases for the session deadline failed");
                return;
            }
        };
        let now = match ah_local_db::db_now(&self.pool).await.map(|now| {
            chrono::DateTime::parse_from_rfc3339(&now).map(|at| at.with_timezone(&chrono::Utc))
        }) {
            Ok(Ok(now)) => now,
            other => {
                warn!(result = ?other.map(|r| r.map(|t| t.to_rfc3339())), "K2b: reading database time failed");
                return;
            }
        };
        let max_lifetime = self.config.max_session_lifetime.as_secs();
        for lease in leases {
            if lease.lease_kind != LeaseKind::SessionInstance {
                continue;
            }
            let Some(deadline) = ah_local_db::session_instance_deadline(&lease, max_lifetime)
            else {
                warn!(
                    lease_id = %lease.lease_id,
                    created_at = %lease.created_at,
                    expires_at = ?lease.expires_at,
                    "K2b: the session instance's deadline does not parse; not reaping on a guess"
                );
                continue;
            };
            if now < deadline {
                continue;
            }
            let goal_was_set = lease.desired == DesiredState::Terminated;
            if !goal_was_set {
                if let Err(error) = store.mark_desired_terminated(&lease.lease_id).await {
                    warn!(lease_id = %lease.lease_id, error = %error, "K2b: ending a session instance past its deadline failed");
                    continue;
                }
            }
            let revoked = match self.revoke_lease_identities(&lease.lease_id, now.timestamp()).await
            {
                Ok(revoked) => revoked,
                Err(error) => {
                    warn!(lease_id = %lease.lease_id, error = %error, "K2b: revoking a session instance's SVIDs failed");
                    0
                }
            };
            // Batch K2c-1 (D8): the session's executor, if the session was
            // placed on one, is told the session ended, so a guest-mode host
            // destroys its guest. Idempotent: one command per session.
            if let Some(session_id) = lease.session_id.as_deref() {
                if let Err(error) = ah_local_db::HostedExecutorAssignmentStore::new(&self.pool)
                    .end_session(session_id)
                    .await
                {
                    warn!(lease_id = %lease.lease_id, session_id, error = %error, "K2c: telling the session's executor it ended failed");
                }
            }
            if !goal_was_set || revoked > 0 {
                info!(
                    lease_id = %lease.lease_id,
                    session_id = ?lease.session_id,
                    deadline = %deadline.to_rfc3339(),
                    revoked_svids = revoked,
                    "K2b: session instance reached its deadline; terminating it and revoking its SVIDs"
                );
                report.deadline_expired.push(lease.lease_id.clone());
            }
        }
    }

    /// Batch K2c-2 (D5, D8): tell the executor of every hosted session past
    /// its hard deadline ([`ah_local_db::hosted_session_deadline`]: placed plus
    /// the maximum session lifetime, the deadline the server sent in its
    /// `ExecuteAgent`) that the session ended, so a guest-mode host destroys
    /// its guest. A session needs no `session_instance` lease for this: a
    /// session placed on a managed host has none. Idempotent: one
    /// `EndSession` per session, and a session whose end is already enqueued
    /// is not listed again. The executor's own deadline sweep is the backstop
    /// when no command reaches it.
    async fn end_hosted_sessions_past_deadline(&self, report: &mut ReconcileReport) {
        let now = match ah_local_db::db_now(&self.pool).await {
            Ok(now) => now,
            Err(error) => {
                warn!(error = %error, "K2c: reading database time for the session deadline failed");
                return;
            }
        };
        let store = ah_local_db::HostedExecutorAssignmentStore::new(&self.pool);
        let max_lifetime = self.config.max_session_lifetime.as_secs();
        let past = match store.list_past_deadline(&now, max_lifetime).await {
            Ok(past) => past,
            Err(error) => {
                warn!(error = %error, "K2c: listing hosted sessions past their deadline failed");
                return;
            }
        };
        for placement in past {
            match store.end_session(&placement.session_id).await {
                Ok(true) => {
                    info!(
                        session_id = %placement.session_id,
                        executor_id = %placement.executor_id,
                        assigned_at = %placement.assigned_at,
                        "K2c: hosted session reached its deadline; telling its executor it ended"
                    );
                    report.sessions_ended_at_deadline.push(placement.session_id);
                }
                Ok(false) => {}
                Err(error) => {
                    warn!(session_id = %placement.session_id, error = %error, "K2c: telling the session's executor it ended failed");
                }
            }
        }
    }

    /// Revoke every SVID issued for `lease_id`, in one transaction.
    async fn revoke_lease_identities(&self, lease_id: &str, now_unix: i64) -> anyhow::Result<u64> {
        let mut tx = self.pool.begin().await?;
        let revoked =
            ah_local_db::IssuedSvidStore::revoke_by_lease_on(&mut tx, None, lease_id, now_unix)
                .await?;
        tx.commit().await?;
        Ok(revoked)
    }

    /// §4/§5 op-ledger resolution: close out lingering `uncertain` operation
    /// rows by consulting the NOW-reconciled state of the lease they belong to.
    ///
    /// On an ambiguous create timeout the operations worker marks the op
    /// `uncertain` (the provider call may or may not have taken effect) and the
    /// reconciler recovers the LEASE half above (adopt-by-tag → `running`, or
    /// `failed`/`terminated`). Without this sweep the op ROW would linger in
    /// `uncertain` forever. For each uncertain op whose owning lease belongs to
    /// `orchestrator_id` (the orchestrator this pass owns — the reconciler's
    /// fencing scope), we:
    ///
    /// - mark the op `succeeded` once the lease reconciled to a live state
    ///   (`running`/`stopping`/`stopped` — the tagged resource was adopted);
    /// - mark the op `failed` once the lease reconciled to `failed`/`terminated`;
    /// - LEAVE the op `uncertain` while the lease is still `creating`/`intended`
    ///   (unresolved) — never force a terminal state prematurely.
    ///
    /// Per-op errors are logged and skipped; an uncertain op whose lease is
    /// owned by a DIFFERENT orchestrator (or has no `lease_id`) is left for the
    /// orchestrator that owns it. The op's `op_type` is not constrained here —
    /// the lease state is the source of truth — but in practice these are the
    /// `create` ops the worker marks uncertain.
    async fn resolve_uncertain_ops(&self, orchestrator_id: &str, report: &mut ReconcileReport) {
        let ops = OperationsStore::new(&self.pool);
        let uncertain = match ops.list_uncertain().await {
            Ok(v) => v,
            Err(e) => {
                warn!(error = %e, "M4: listing uncertain ops for ledger resolution failed; skipping this pass");
                return;
            }
        };
        if uncertain.is_empty() {
            return;
        }
        let store = LeaseStore::new(&self.pool);
        for op in &uncertain {
            let Some(lease_id) = op.lease_id.as_deref().filter(|id| !id.is_empty()) else {
                // No owning lease to consult — leave it for whoever owns it.
                continue;
            };
            // Re-read the lease's CURRENT (post-reconcile) state.
            let lease = match store.get(lease_id).await {
                Ok(Some(l)) => l,
                Ok(None) => {
                    // The lease row is absent: nothing in scope to resolve
                    // against. Leave the op for the owner; a missing lease is
                    // not proof the op belongs to THIS orchestrator.
                    continue;
                }
                Err(e) => {
                    warn!(operation_id = %op.operation_id, lease_id = %lease_id, error = %e, "M4: lease lookup for uncertain-op resolution failed; skipping op");
                    continue;
                }
            };
            // Scope: only resolve ops whose lease this orchestrator pass owns,
            // so we never touch ops fenced to another orchestrator.
            if lease.orchestrator != orchestrator_id {
                continue;
            }
            match lease.state {
                // Adopted-by-tag / live: the ambiguous create did take effect.
                LeaseState::Running | LeaseState::Stopping | LeaseState::Stopped => {
                    // Unfenced (owner = None): the reconciler resolves an
                    // `uncertain` op (not `running`, no live claim), so the
                    // claim-owner fence must NOT apply here.
                    if let Err(e) = ops
                        .mark_succeeded(
                            &op.operation_id,
                            lease.vm_id.as_deref(),
                            Some(r#"{"resolved":"lease reconciled running (adopt-by-tag)"}"#),
                            None,
                        )
                        .await
                    {
                        warn!(operation_id = %op.operation_id, lease_id = %lease_id, error = %e, "M4: failed to mark uncertain op succeeded");
                    } else {
                        info!(operation_id = %op.operation_id, lease_id = %lease_id, "M4: resolved uncertain op → succeeded (owning lease reconciled to running)");
                        report.uncertain_ops_succeeded.push(op.operation_id.clone());
                    }
                }
                // Reconciled to a terminal failure: the create did not yield a
                // live, adopted resource.
                LeaseState::Failed | LeaseState::Terminated => {
                    // Unfenced (owner = None): resolving an `uncertain` op.
                    if let Err(e) = ops
                        .mark_failed(
                            &op.operation_id,
                            Some(r#"{"resolved":"lease reconciled terminal failure"}"#),
                            None,
                        )
                        .await
                    {
                        warn!(operation_id = %op.operation_id, lease_id = %lease_id, error = %e, "M4: failed to mark uncertain op failed");
                    } else {
                        info!(operation_id = %op.operation_id, lease_id = %lease_id, "M4: resolved uncertain op → failed (owning lease reconciled to terminal)");
                        report.uncertain_ops_failed.push(op.operation_id.clone());
                    }
                }
                // Still unresolved (create may still complete / be adopted on a
                // later pass): LEAVE the op uncertain — never force a terminal
                // state prematurely.
                LeaseState::Creating
                | LeaseState::Intended
                | LeaseState::Draining
                | LeaseState::Terminating => {}
            }
        }
    }

    /// Apply the §3 per-lease rules to a single lease given the resource (if
    /// any) the inventory matched to it by tag.
    async fn reconcile_lease(
        &self,
        adapter: &Arc<dyn CloudOrchestrator>,
        lease: &InstanceLease,
        resource: Option<&TaggedResource>,
        salvage_window: Duration,
        report: &mut ReconcileReport,
        total_leaked: &mut u64,
    ) {
        let store = LeaseStore::new(&self.pool);
        let recorded_vm_id = lease.vm_id.as_deref().filter(|id| !id.is_empty());
        let matched_vm_id = resource.map(|r| r.vm_id.as_str()).filter(|id| !id.is_empty());
        let vm_id = recorded_vm_id.or(matched_vm_id).unwrap_or("");

        if recorded_vm_id.is_none() {
            if let Some(r) = resource {
                if !r.vm_id.is_empty() {
                    if let Err(e) = store
                        .record_substrate_id(
                            &lease.lease_id,
                            Some(&r.vm_id),
                            r.cloud_resource_uri.as_deref(),
                        )
                        .await
                    {
                        warn!(
                            lease_id = %lease.lease_id,
                            vm_id = %r.vm_id,
                            error = %e,
                            "M3: failed to persist matched substrate id during reconcile"
                        );
                    }
                }
            }
        }

        // --- managed_executor_host stop/start lifecycle (§2/§3): a host is
        //     NEVER reaped; it is driven between running and stopped. ---
        if lease.lease_kind == LeaseKind::ManagedExecutorHost {
            match lease.desired {
                DesiredState::Stopped => {
                    if let Some(r) = resource {
                        if matches!(r.state, VmState::Stopped) {
                            // Already stopped at the substrate → record observed stopped.
                            if lease.state != LeaseState::Stopped
                                && store.mark_stopped(&lease.lease_id).await.is_ok()
                            {
                                report.stopped_hosts.push(lease.lease_id.clone());
                            }
                        } else if !self.config.quarantine_only {
                            // Issue the stop and record observed `stopping`,
                            // then `stopped` once the substrate reports stopped.
                            let _ = mark_stopping_if_needed(&store, lease, report).await;
                            if stop_resource(adapter, vm_id).await
                                && store.mark_stopped(&lease.lease_id).await.is_ok()
                            {
                                report.stopped_hosts.push(lease.lease_id.clone());
                            }
                        }
                    }
                    return;
                }
                DesiredState::Running => {
                    // Start a stopped host back up (§3): desired=running on a
                    // host that is stopped/stopping → bring it to running.
                    if let Some(r) = resource {
                        if matches!(lease.state, LeaseState::Stopped | LeaseState::Stopping)
                            || matches!(r.state, VmState::Stopped)
                        {
                            if !self.config.quarantine_only
                                && start_resource(adapter, vm_id).await
                                && store.mark_running(&lease.lease_id, None).await.is_ok()
                            {
                                report.started_hosts.push(lease.lease_id.clone());
                            }
                            return;
                        }
                    }
                    // else fall through to the generic running rules below.
                }
                DesiredState::Terminated => { /* fall through to terminate rules */ }
            }
        }

        match (lease.state, lease.desired, resource) {
            // desired=terminated → delete + confirm gone (I3).
            (_, DesiredState::Terminated, _) => {
                if self.config.quarantine_only {
                    return;
                }
                let start = Instant::now();
                if reap_resource(adapter, vm_id).await {
                    if store.mark_terminated(&lease.lease_id, true).await.is_ok() {
                        self.metrics.record_reap(start.elapsed());
                        report.reaped.push(lease.lease_id.clone());
                    }
                } else {
                    // Could not confirm gone → leave non-terminal, count as a
                    // still-tracked-but-leaked resource for this pass.
                    *total_leaked += 1;
                }
            }

            // creating past TTL, no matching resource → failed (§3).
            // (Within TTL: leave it; the next inventory may adopt it by tag.)
            (LeaseState::Creating | LeaseState::Intended, _, None) => {
                if self.is_past_creating_ttl(lease)
                    && store.mark_failed(&lease.lease_id).await.is_ok()
                {
                    self.metrics.inc_failed_create();
                    report.failed.push(lease.lease_id.clone());
                }
            }

            // creating WITH a matching resource. Two sub-cases (§3):
            //   * session alive  → the create succeeded and the executor is
            //     reachable: ADOPT it by tag and advance to `running`.
            //   * session dead/abandoned (no live executor) past the create
            //     TTL → this is the create-then-CRASH orphan: the resource
            //     came up but nothing is driving it. REAP the leaked resource.
            (LeaseState::Creating | LeaseState::Intended, desired, Some(_)) => {
                if desired == DesiredState::Terminated {
                    // Teardown was requested before enrollment completed.
                    if !self.config.quarantine_only {
                        let start = Instant::now();
                        if reap_resource(adapter, vm_id).await
                            && store.mark_terminated(&lease.lease_id, true).await.is_ok()
                        {
                            self.metrics.record_reap(start.elapsed());
                            report.reaped.push(lease.lease_id.clone());
                        } else {
                            *total_leaked += 1;
                        }
                    }
                } else if self.liveness.is_live(lease, salvage_window).await {
                    // Adopt the freshly-created resource.
                    let _ = store.mark_running(&lease.lease_id, lease.executor_id.as_deref()).await;
                    report.renewed.push(lease.lease_id.clone());
                } else if self.is_past_creating_ttl(lease) && !self.config.quarantine_only {
                    // create-then-crash orphan: reap the leaked resource.
                    let start = Instant::now();
                    let _ = store.mark_desired_terminated(&lease.lease_id).await;
                    if reap_resource(adapter, vm_id).await
                        && store.mark_terminated(&lease.lease_id, true).await.is_ok()
                    {
                        self.metrics.record_reap(start.elapsed());
                        report.reaped.push(lease.lease_id.clone());
                    } else {
                        *total_leaked += 1;
                    }
                } else {
                    // Within TTL and not yet live: leave it for the next pass
                    // (enrollment may still complete).
                    *total_leaked += 1;
                }
            }

            // running with a resource → renew if alive; else reap (§3, §6).
            (LeaseState::Running | LeaseState::Stopping | LeaseState::Stopped, _, Some(_)) => {
                if self.liveness.is_live(lease, salvage_window).await {
                    if store.set_last_seen(&lease.lease_id).await.is_ok() {
                        let _ =
                            store.mark_running(&lease.lease_id, lease.executor_id.as_deref()).await;
                        report.renewed.push(lease.lease_id.clone());
                    }
                } else if !self.config.quarantine_only {
                    // Abandoned: no live executor within the salvage window →
                    // desired=terminated, then reap.
                    let start = Instant::now();
                    let _ = store.mark_desired_terminated(&lease.lease_id).await;
                    if reap_resource(adapter, vm_id).await
                        && store.mark_terminated(&lease.lease_id, true).await.is_ok()
                    {
                        self.metrics.record_reap(start.elapsed());
                        report.reaped.push(lease.lease_id.clone());
                    } else {
                        *total_leaked += 1;
                    }
                }
            }

            // running but the resource is gone from inventory → the lease is
            // stale; mark terminated (the resource is confirmed absent, I3).
            (LeaseState::Running | LeaseState::Stopping | LeaseState::Stopped, _, None) => {
                // Only when the executor is also not live — a live executor
                // whose resource didn't show this scan (eventual consistency)
                // must NOT be reaped within the salvage window.
                if self.liveness.is_live(lease, salvage_window).await {
                    let _ = store.set_last_seen(&lease.lease_id).await;
                    report.renewed.push(lease.lease_id.clone());
                } else if !self.config.quarantine_only {
                    let start = Instant::now();
                    let _ = store.mark_desired_terminated(&lease.lease_id).await;
                    if store.mark_terminated(&lease.lease_id, true).await.is_ok() {
                        self.metrics.record_reap(start.elapsed());
                        report.reaped.push(lease.lease_id.clone());
                    }
                }
            }

            // draining/terminating with a resource still present → finish the
            // delete + confirm.
            (LeaseState::Draining | LeaseState::Terminating, _, _) => {
                if self.config.quarantine_only {
                    return;
                }
                let start = Instant::now();
                if reap_resource(adapter, vm_id).await
                    && store.mark_terminated(&lease.lease_id, true).await.is_ok()
                {
                    self.metrics.record_reap(start.elapsed());
                    report.reaped.push(lease.lease_id.clone());
                } else {
                    *total_leaked += 1;
                }
            }

            // terminal states are filtered out by list_active_by_orchestrator.
            (LeaseState::Terminated | LeaseState::Failed, _, _) => {}
        }
    }

    /// §3 unknown-resource quarantine discipline. Records (or re-confirms)
    /// the resource, then deletes ONLY after the threshold (>= N distinct
    /// scans + min-age + alerted) and never in quarantine-only mode.
    async fn handle_unknown(
        &self,
        adapter: &Arc<dyn CloudOrchestrator>,
        orchestrator_id: &str,
        resource: &TaggedResource,
        scan_id: &str,
        report: &mut ReconcileReport,
        total_quarantined: &mut u64,
    ) {
        let q = QuarantineStore::new(&self.pool);
        let obs = ObservedUnknown {
            orchestrator: orchestrator_id.to_string(),
            vm_id: resource.vm_id.clone(),
            owner: resource
                .tags
                .get(AH_OWNER_TAG)
                .cloned()
                .unwrap_or_else(|| self.config.deployment_id.clone()),
            lease_id: resource.tags.get(AH_LEASE_TAG).cloned(),
            cloud_resource_uri: resource.cloud_resource_uri.clone(),
            session_group_id: resource.session_group_id.clone(),
        };
        let record = match q.record_seen(&obs, scan_id).await {
            Ok(r) => r,
            Err(e) => {
                warn!(orchestrator = %orchestrator_id, vm_id = %resource.vm_id, error = %e, "M3: quarantine record failed");
                return;
            }
        };
        if record.deleted_at.is_some() {
            // Already deleted in a prior pass and re-appeared as eventual
            // consistency; do not re-count or re-delete this pass.
            return;
        }

        // §3 step 4: alert the operator before any delete.
        if record.alerted_at.is_none() {
            warn!(
                orchestrator = %orchestrator_id,
                vm_id = %resource.vm_id,
                owner = %obs.owner,
                lease_id = ?obs.lease_id,
                scan_count = record.scan_count,
                "M3 ALERT: unknown ah-owned resource quarantined (no matching lease); will delete after threshold"
            );
            let _ = q.mark_alerted(orchestrator_id, &resource.vm_id).await;
        }

        // §3 steps 2,3,5: delete ONLY after >= N distinct scans AND min-age,
        // not in quarantine-only mode (the DB-restore runbook keeps that on).
        let age = age_since(&record.first_seen_at);
        let eligible = record.scan_count >= self.config.quarantine_min_scans
            && age.map(|a| a >= self.config.quarantine_min_age).unwrap_or(false)
            && !self.config.quarantine_only;

        if eligible {
            if reap_resource(adapter, &resource.vm_id).await {
                let _ = q.mark_deleted(orchestrator_id, &resource.vm_id).await;
                self.metrics.inc_quarantine_delete();
                report.quarantine_deleted.push(resource.vm_id.clone());
            } else {
                *total_quarantined += 1;
                report.quarantined.push(resource.vm_id.clone());
            }
        } else {
            *total_quarantined += 1;
            report.quarantined.push(resource.vm_id.clone());
        }
    }

    /// Recompute the expected deterministic resource NAME for a lease whose
    /// substrate was provisioned by a deterministic-naming adapter (OVH).
    ///
    /// The name is `deterministic_vm_name(token)` where `token` is the stable
    /// `provider_idempotency_key` of the lease's `create` op (the SAME token the
    /// operations worker fed to `create_vm_with_idempotency`). Reading it from
    /// the durable operations ledger means the reconciler never has to persist a
    /// redundant deterministic-name column. Returns `None` when the lease has no
    /// create op recorded (e.g. an externally-reconstructed lease).
    async fn expected_deterministic_name(&self, lease: &InstanceLease) -> Option<String> {
        let ops = OperationsStore::new(&self.pool);
        match ops.create_idempotency_key_for_lease(&lease.lease_id).await {
            Ok(Some(token)) if !token.is_empty() => {
                Some(ah_cloud_vm::deterministic_vm_name(&token))
            }
            Ok(_) => None,
            Err(e) => {
                warn!(
                    lease_id = %lease.lease_id,
                    error = %e,
                    "M3: could not read create-op idempotency key for deterministic-name match"
                );
                None
            }
        }
    }

    fn is_past_creating_ttl(&self, lease: &InstanceLease) -> bool {
        match age_since(&lease.created_at) {
            Some(age) => age >= self.config.creating_ttl,
            None => false,
        }
    }
}

/// Capability gate for deterministic-name reconciliation (§3, I2
/// weak-idempotency clause). It is enabled ONLY for adapters that advertise
/// `deterministic_naming && !lookup_by_tag` for `Create` — i.e. a provider with
/// no tag surface to adopt by (OVH). Taggable providers return `false` and are
/// completely unaffected: no extra `list_vms` call, no name-match path.
fn adapter_uses_deterministic_naming(adapter: &Arc<dyn CloudOrchestrator>) -> bool {
    let cap = adapter.idempotency_capability(ah_cloud_vm::OpKind::Create);
    cap.deterministic_naming && !cap.lookup_by_tag
}

/// Parse an RFC-3339 / ISO-8601 timestamp to a UTC datetime, tolerating both a
/// `Z`-suffixed `%Y-%m-%dT%H:%M:%S%.fZ` form and a full RFC-3339 with offset.
fn parse_iso8601_utc(iso: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    chrono::DateTime::parse_from_rfc3339(iso)
        .ok()
        .map(|dt| dt.with_timezone(&chrono::Utc))
        .or_else(|| {
            chrono::NaiveDateTime::parse_from_str(iso, "%Y-%m-%dT%H:%M:%S%.fZ")
                .ok()
                .map(|ndt| {
                    chrono::DateTime::<chrono::Utc>::from_naive_utc_and_offset(ndt, chrono::Utc)
                })
        })
}

/// DB-restore runbook (§3 step 3): is the resource's creation time strictly
/// AFTER the restored DB horizon? `true` means it is the EXPECTED kind of
/// unknown — work the restore rewound — and must never be reaped. An absent or
/// unparseable creation time returns `false` (creation-time-unknown is treated
/// conservatively: it does NOT qualify for the safe "newer than horizon"
/// disposition, so it falls through to lease-reconstruction or the
/// operator-approval set).
fn created_after_horizon(created_at: &Option<String>, db_horizon: &str) -> bool {
    let (Some(created), Some(horizon)) = (
        created_at.as_deref().and_then(parse_iso8601_utc),
        parse_iso8601_utc(db_horizon),
    ) else {
        return false;
    };
    created > horizon
}

/// Parse an ISO-8601 timestamp and return the age from now (UTC).
fn age_since(iso: &str) -> Option<Duration> {
    let then = chrono::DateTime::parse_from_rfc3339(iso)
        .ok()
        .map(|dt| dt.with_timezone(&chrono::Utc))
        .or_else(|| {
            chrono::NaiveDateTime::parse_from_str(iso, "%Y-%m-%dT%H:%M:%S%.fZ")
                .ok()
                .map(|ndt| {
                    chrono::DateTime::<chrono::Utc>::from_naive_utc_and_offset(ndt, chrono::Utc)
                })
        })?;
    let now = chrono::Utc::now();
    (now - then).to_std().ok()
}

/// Delete a substrate resource then CONFIRM it is gone via a fresh tagged
/// inventory match by id (I3). Returns `true` only when the resource is
/// confirmed absent. A `StateUnknown` from either call defers (returns
/// `false`, no terminal). Runs the blocking adapter calls on a blocking
/// thread.
async fn reap_resource(adapter: &Arc<dyn CloudOrchestrator>, vm_id: &str) -> bool {
    if vm_id.is_empty() {
        // No substrate id to delete; the orphan (if any) is matched by tag
        // elsewhere. Treat as "nothing live to confirm gone" → confirmed.
        return true;
    }
    let adapter = adapter.clone();
    let vm_id = vm_id.to_string();
    tokio::task::spawn_blocking(move || {
        // Idempotent: a NotFound delete means it is already gone.
        match adapter.delete_vm(&vm_id, true) {
            Ok(()) | Err(VmError::NotFound(_)) => {}
            Err(VmError::StateUnknown(_)) => return false,
            Err(_) => { /* fall through to the confirming list */ }
        }
        // I3: confirm gone via a fresh listing rather than trusting delete.
        match adapter.list_vms() {
            Ok(listed) => !listed.iter().any(|v| v.id == vm_id),
            Err(_) => false,
        }
    })
    .await
    .unwrap_or(false)
}

/// Inventory adapter resources on a blocking worker.
///
/// Cloud adapters expose a synchronous trait and several of them own
/// `reqwest::blocking` clients. Calling them directly from a Tokio worker can
/// panic while constructing, using, or dropping their internal runtimes.
async fn list_tagged_resource_inventory(
    adapter: &Arc<dyn CloudOrchestrator>,
    filter: ListFilter,
) -> Result<Vec<TaggedResource>, VmError> {
    let adapter = adapter.clone();
    tokio::task::spawn_blocking(move || adapter.list_tagged(&filter))
        .await
        .unwrap_or_else(|err| {
            Err(VmError::OperationFailed(format!(
                "tagged inventory task failed: {err}"
            )))
        })
}

/// Stop a substrate resource (managed-executor-host stop). Returns `true`
/// on success.
async fn stop_resource(adapter: &Arc<dyn CloudOrchestrator>, vm_id: &str) -> bool {
    if vm_id.is_empty() {
        return false;
    }
    let adapter = adapter.clone();
    let vm_id = vm_id.to_string();
    tokio::task::spawn_blocking(move || adapter.stop_vm(&vm_id, false).is_ok())
        .await
        .unwrap_or(false)
}

/// Start a substrate resource (managed-executor-host start). Returns `true`
/// on success.
async fn start_resource(adapter: &Arc<dyn CloudOrchestrator>, vm_id: &str) -> bool {
    if vm_id.is_empty() {
        return false;
    }
    let adapter = adapter.clone();
    let vm_id = vm_id.to_string();
    tokio::task::spawn_blocking(move || adapter.start_vm(&vm_id).is_ok())
        .await
        .unwrap_or(false)
}

/// Record observed `stopping` on a host lease before the substrate confirms
/// `stopped` (best-effort; the caller proceeds to drive `stopped`).
async fn mark_stopping_if_needed(
    store: &LeaseStore<'_>,
    lease: &InstanceLease,
    _report: &mut ReconcileReport,
) -> bool {
    if lease.state != LeaseState::Stopping {
        return store.mark_stopping(&lease.lease_id).await.is_ok();
    }
    true
}

/// Production [`SessionLiveness`] backed by the one canonical
/// executor-liveness policy ([`ExecutorPresenceRegistry`]). A lease's
/// session is "alive" when its enrolled executor is present and NOT past the
/// reattach/salvage window — i.e. the presence FSM reports `Available`,
/// `Degraded`, or `Lost` (still within its reattach window). A `Reaped` or
/// absent executor is dead. A lease with no `executor_id` (create never
/// enrolled) is not live.
///
/// The executor is the lease organization's own. Presence is keyed by
/// `(executor_id, org_id)`, and an executor id is not unique across
/// organizations (an attested id is the cloud instance id). In a
/// multi-tenant deployment the lease reads only its own organization's
/// presence row ([`PresenceScope::for_request`]): another organization's row
/// under the same id says nothing about this lease's instance, and any
/// member of an organization can create its organization's row under any
/// executor id through the REST heartbeat, which must not keep another
/// organization's instance from being reaped. A single-user deployment has
/// one organization, whose request tenant need not match the label its local
/// gateway stamps on presence rows, so there the lease reads the id's only
/// row (its unscoped binding).
///
/// [`PresenceScope::for_request`]: ah_rest_server::executor_presence::PresenceScope::for_request
pub struct PresenceLiveness {
    registry: Arc<ah_rest_server::executor_presence::ExecutorPresenceRegistry>,
    deployment_mode: ah_rest_server::config::DeploymentMode,
    /// With peer replicas on the database: the pool whose `executor_gateways`
    /// rows say an executor is connected to a peer ([`Self::with_peers`]).
    peer_leases: Option<AnyPool>,
}

impl PresenceLiveness {
    /// Wrap the shared presence registry of a `deployment_mode` deployment.
    pub fn new(
        registry: Arc<ah_rest_server::executor_presence::ExecutorPresenceRegistry>,
        deployment_mode: ah_rest_server::config::DeploymentMode,
    ) -> Arc<Self> {
        Arc::new(Self {
            registry,
            deployment_mode,
            peer_leases: None,
        })
    }

    /// [`Self::new`] for one replica of several on one database (FHA-M9 G2):
    /// an executor this replica's registry does not see is still live while
    /// its own `executor_gateways` row, `(cell_id, executor_id, org_id)`, is
    /// live in database time on any replica, so a reconciler never reaps an
    /// executor connected to a peer. Another executor's row, even one of the
    /// same organization, says nothing about it.
    pub fn with_peers(
        registry: Arc<ah_rest_server::executor_presence::ExecutorPresenceRegistry>,
        deployment_mode: ah_rest_server::config::DeploymentMode,
        pool: AnyPool,
    ) -> Arc<Self> {
        Arc::new(Self {
            registry,
            deployment_mode,
            peer_leases: Some(pool),
        })
    }

    /// Whether a peer replica holds the lease's executor connected: its own
    /// gateway row is live. A failed read counts as live: a reaper that
    /// cannot tell must not destroy a session a peer may be serving.
    async fn connected_to_a_peer(&self, lease: &InstanceLease, executor_id: &str) -> bool {
        let Some(pool) = &self.peer_leases else {
            return false;
        };
        match ah_local_db::ExecutorGatewayStore::new(pool)
            .lease_is_live(ah_local_db::DEFAULT_CELL_ID, executor_id, &lease.org_id)
            .await
        {
            Ok(live) => live,
            Err(error) => {
                warn!(
                    lease_id = %lease.lease_id,
                    executor_id,
                    %error,
                    "M3: could not read the executor's gateway lease; counting it live"
                );
                true
            }
        }
    }
}

#[async_trait]
impl SessionLiveness for PresenceLiveness {
    async fn is_live(&self, lease: &InstanceLease, salvage_window: Duration) -> bool {
        use ah_rest_server::executor_presence::{ExecutorPresence, PresenceScope};
        let Some(executor_id) = lease.executor_id.as_deref() else {
            return false;
        };
        // Only the lease's own organization's row (see the type's docs).
        let scope = PresenceScope::for_request(self.deployment_mode, &lease.org_id);
        let seen_here =
            self.registry.snapshot_in(executor_id, &scope).await.is_some_and(|record| {
                // The presence FSM declares an executor `Reaped` only after the
                // canonical `reattach_window` elapses. The reconciler's
                // EFFECTIVE salvage window is `>= reattach_window` and may be
                // EXTENDED for a coordinated upgrade (§6), so the executor is
                // salvageable while it re-heartbeated within that (possibly
                // longer) window — even if the FSM has already ticked it to
                // `Reaped` on the shorter reattach window. A re-heartbeat within
                // the salvage window therefore wins, so an in-flight session
                // rides through the upgrade bounce untouched.
                let recently_seen = std::time::Instant::now()
                    .saturating_duration_since(record.state.last_heartbeat)
                    <= salvage_window;
                !matches!(record.state.presence, ExecutorPresence::Reaped) || recently_seen
            });
        seen_here || self.connected_to_a_peer(lease, executor_id).await
    }
}

/// Build the production reconciler from the daemon environment: resolve
/// every cloud orchestrator whose credentials are configured (the same env
/// contract the launcher uses), wrap the shared presence registry as the
/// liveness source, run the **startup pass synchronously** (BEFORE the
/// caller admits new launches), and then spawn the **periodic** loop on
/// `interval`. Returns the metrics handle so the daemon can export it.
///
/// Orchestrators without configured credentials are simply not inventoried;
/// one that resolved only to a built-in default endpoint (`nomad-job` with
/// `NOMAD_ADDR` unset) is inventoried only once a lease has named it.
/// Any resolved adapter that has no tagged-list wired returns `StateUnknown`
/// (exit 47) and is deferred — never treated as "everything is gone".
// The parameters are the daemon's independent knobs for the one reconciler it
// runs; the single caller (`daemon::runtime`) passes each from its own source,
// so a parameter struct would only restate them.
#[allow(clippy::too_many_arguments)]
pub fn spawn_reconciler(
    pool: AnyPool,
    deployment_id: String,
    presence: Arc<ah_rest_server::executor_presence::ExecutorPresenceRegistry>,
    deployment_mode: ah_rest_server::config::DeploymentMode,
    interval: Duration,
    budget: Option<Arc<ah_local_db::ConnectionBudget>>,
    sandbox_jobs: ah_rest_server::state::SandboxJobsSlot,
    max_session_lifetime: Duration,
    gate: crate::daemon::replica::SingletonGate,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Arc<ReconcileMetrics>> + Send + 'static>> {
    Box::pin(async move {
        let reattach_window = presence.cfg().reattach_window;
        // K2, decision D5: the server's maximum session lifetime bounds every
        // session instance recorded without its own deadline.
        let mut config = ReconcileConfig::new(deployment_id, reattach_window)
            .with_max_session_lifetime(max_session_lifetime);
        // M6 (§6): the `salvage_window` is a real config knob feeding the reconciler.
        // It defaults to the canonical presence `reattach_window` and is operator-
        // overridable; whatever is configured is clamped `>= reattach_window` so the
        // reaper can never destroy an executor the presence subsystem still
        // considers reattachable. (A coordinated upgrade further EXTENDS this at
        // runtime via the durable `salvage_window_extensions` store — read per pass
        // by `effective_salvage_window`.)
        if let Some(secs) = std::env::var("AH_SALVAGE_WINDOW_SECS")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|s| *s > 0)
        {
            config = config.with_salvage_window(Duration::from_secs(secs), reattach_window);
            info!(
                salvage_window_secs = config.salvage_window.as_secs(),
                reattach_window_secs = reattach_window.as_secs(),
                "M6: salvage_window configured (clamped >= reattach_window)"
            );
        }

        // AH6: the minimum age before a quarantined unknown resource may be
        // deleted (§3 step 2) is operator-tunable; the default stays 1 h.
        if let Some(secs) = std::env::var("AH_RECONCILE_QUARANTINE_MIN_AGE_SECS")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
        {
            config.quarantine_min_age = Duration::from_secs(secs);
        }

        let orchestrators = resolve_reconciler_orchestrators(
            crate::agent::cloud_vm_session_launcher::CLOUD_ORCHESTRATOR_IDS,
        )
        .await;

        // FHA-M9 (G2): with peers on the database (a fenced gate), an
        // executor connected to a peer is live while its own gateway row is.
        let presence_liveness = if gate.fence().is_some() {
            PresenceLiveness::with_peers(presence, deployment_mode, pool.clone())
        } else {
            PresenceLiveness::new(presence, deployment_mode)
        } as Arc<dyn SessionLiveness>;
        // AH6: a sandbox-job lease is live exactly while the job ledger has its
        // job live (Direct-Sandbox-Launch.md § The `cloud-vm` substrate).
        let liveness =
            crate::sandbox_jobs_cloud_vm::SandboxJobLiveness::new(sandbox_jobs, presence_liveness)
                as Arc<dyn SessionLiveness>;
        // "Orchestrators without configured credentials are simply not
        // inventoried" (Durable-Execution-State-and-HA §3). `nomad-job` with
        // `NOMAD_ADDR` unset resolved to the local agent's default address
        // without anyone configuring it, so it is inventoried only once a
        // lease has named it — not polled every pass on a host that never
        // launched on Nomad.
        let lease_gated: Vec<String> = orchestrators
            .keys()
            .filter(|id| {
                crate::agent::cloud_vm_session_launcher::cloud_orchestrator_endpoint_is_default(id)
            })
            .cloned()
            .collect();
        if !lease_gated.is_empty() {
            info!(
                orchestrators = ?lease_gated,
                "M3: orchestrators on a built-in default endpoint are inventoried only once a \
                 lease has named them"
            );
        }
        let mut reconciler = Reconciler::new(pool, orchestrators, liveness, config)
            .with_lease_gated_orchestrators(lease_gated);
        // FHA-M8 (G5): with peers, every effect of a pass is fenced on the
        // term this replica holds the reconciler's lease at; a single node
        // needs no fence.
        if let Some((leases, node_id)) = gate.fence() {
            reconciler = reconciler.with_fence(gate.job(), leases, node_id);
        }
        let reconciler = Arc::new(reconciler);
        let metrics = reconciler.metrics();

        // --- Startup pass: runs BEFORE the daemon admits new launches. ---
        // FHA-M8 (G5): with peers on the database only the replica holding
        // the reconciler's singleton lease reconciles; a replica that does
        // not hold it at start leaves the pass to the holder, and runs the
        // periodic pass if it takes the lease over later.
        if let Some(term) = gate.held() {
            info!("M3: running reconciler startup pass before admitting new launches");
            let _ = reconciler.reconcile_once_as(Some(term)).await;
        }

        // --- Periodic pass. ---
        let periodic = reconciler.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            // Skip the immediate first tick (the startup pass already ran).
            ticker.tick().await;
            loop {
                ticker.tick().await;
                let Some(term) = gate.held() else {
                    continue;
                };
                // M8 (§4): the reconciler is a CONTROL/SAFETY workload — it holds a
                // permit from its OWN reserved `Reconciler` share, which is
                // independent of the request path and the queue workers, so
                // reconciliation keeps proceeding even when the rest of the DB
                // budget is saturated. (Each workload has its own semaphore; this
                // never waits on another workload's share.)
                let _permit = match budget.as_ref() {
                    Some(b) => b.acquire(ah_local_db::Workload::Reconciler).await.ok(),
                    None => None,
                };
                let _ = periodic.reconcile_once_as(Some(term)).await;
            }
        });

        metrics
    })
}

/// M6 (§6) — the coordinated-upgrade entry point on the REAL hot-upgrade code
/// path. When a hot upgrade is initiated (the successor daemon drains the
/// predecessor), the successor publishes its version in `server_nodes` AND
/// **extends the salvage window for the drain interval** so in-flight agent
/// sessions are not reaped during the bounce.
///
/// Both effects are DURABLE and committed BEFORE the predecessor exits and
/// before the successor's reconciler startup pass runs, so:
///   1. the new version is visible in the replica registry; and
///   2. the successor's startup reconcile reads the still-active extension and
///      uses `max(configured_salvage_window, extended_window)` — a `running`
///      lease whose executor re-heartbeats within that window is SALVAGED, not
///      reaped, while the executor reconnects over fleet QUIC (M5) and the lease
///      is re-adopted (the M3 startup pass).
///
/// The extension window is clamped `>= reattach_window` (it can never be
/// shorter than the presence reattach grace) and `>= drain_interval` (so the
/// whole drain rides through). Best-effort: a failure to publish is logged and
/// the upgrade proceeds (the reconciler still honours the configured window;
/// only the extra extension is lost), so an upgrade is never blocked on it.
pub async fn publish_upgrade_salvage_extension(
    pool: &AnyPool,
    deployment_id: &str,
    node_id: &str,
    version: &str,
    reattach_window: Duration,
    drain_interval: Duration,
) {
    // The extended window must cover BOTH the presence reattach grace and the
    // whole drain interval, so an executor that only returns at the tail of a
    // slow drain is still salvaged.
    let window_secs = reattach_window.max(drain_interval).as_secs().max(1) as i64;
    let drain_secs = drain_interval.as_secs().max(1) as i64;

    // Publish the successor version in the replica registry (M4 ServerNodeStore).
    let node_store = ah_local_db::ServerNodeStore::new(pool);
    if let Err(e) = node_store.register(node_id, version, "internal").await {
        warn!(error = %e, "M6: publishing successor version in server_nodes failed");
    }

    // Extend the salvage window for the drain interval (durable, DB-time).
    let salvage_store = ah_local_db::SalvageWindowStore::new(pool);
    match salvage_store
        .extend(deployment_id, window_secs, drain_secs, node_id, version)
        .await
    {
        Ok(()) => info!(
            deployment = %deployment_id,
            node = %node_id,
            version = %version,
            window_secs,
            drain_secs,
            "M6: coordinated upgrade — published successor version + extended salvage window for the drain interval"
        ),
        Err(e) => warn!(error = %e, "M6: extending salvage window for upgrade failed"),
    }
}

async fn resolve_reconciler_orchestrators(
    ids: &'static [&'static str],
) -> HashMap<String, Arc<dyn CloudOrchestrator>> {
    match tokio::task::spawn_blocking(move || resolve_reconciler_orchestrators_blocking(ids)).await
    {
        Ok(orchestrators) => orchestrators,
        Err(err) => {
            warn!(
                error = %err,
                "M3: orchestrator resolution task failed; reconciler will start with no cloud inventories"
            );
            HashMap::new()
        }
    }
}

fn resolve_reconciler_orchestrators_blocking(
    ids: &[&str],
) -> HashMap<String, Arc<dyn CloudOrchestrator>> {
    let mut orchestrators: HashMap<String, Arc<dyn CloudOrchestrator>> = HashMap::new();
    for id in ids {
        match crate::agent::cloud_vm_session_launcher::resolve_cloud_orchestrator(id) {
            Ok(orch) => {
                orchestrators.insert((*id).to_string(), orch);
            }
            Err(e) => {
                // Credentials for this cloud are not configured on this
                // deployment; nothing to inventory for it.
                tracing::debug!(orchestrator = %id, reason = %e, "M3: orchestrator not configured; skipping in reconciler");
            }
        }
    }
    orchestrators
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `age_since` parses the schema's ISO-8601 millisecond timestamps and
    /// returns a small elapsed duration for a just-minted stamp. The full
    /// reconcile/reaper behaviour is covered by the M3 verification suite in
    /// `crates/ah-cli/tests/reconciler_m3.rs`.
    #[test]
    #[serial_test::parallel(env)]
    fn age_since_parses_schema_timestamps() {
        let now = ah_local_db::instance_leases::now_iso8601_pub();
        let age = age_since(&now).expect("parse");
        assert!(age < Duration::from_secs(5));
    }

    fn lease_of(org_id: &str, executor_id: &str) -> InstanceLease {
        InstanceLease {
            lease_id: format!("lease-{org_id}"),
            org_id: org_id.to_string(),
            session_id: None,
            session_group_id: None,
            orchestrator: "test".to_string(),
            lease_kind: ah_local_db::LeaseKind::SessionInstance,
            state: LeaseState::Running,
            desired: ah_local_db::DesiredState::Running,
            cloud_resource_uri: None,
            vm_id: Some(executor_id.to_string()),
            executor_id: Some(executor_id.to_string()),
            region: None,
            team_id: None,
            shard_id: None,
            last_seen_at: None,
            attributes: None,
            created_at: ah_local_db::instance_leases::now_iso8601_pub(),
            updated_at: ah_local_db::instance_leases::now_iso8601_pub(),
            expires_at: None,
        }
    }

    /// Hosted-Tenant-Isolation Batch 11d: in a multi-tenant deployment a
    /// lease reads only its own organization's presence row. Org B's live
    /// executor under the same instance id says nothing about org A's lease,
    /// whose executor is gone; before, any organization's live row kept org
    /// A's instance from being reaped. A single-user deployment has one
    /// organization and reads the id's only row whatever label it carries.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn presence_liveness_reads_only_the_lease_orgs_row() {
        use ah_rest_server::config::DeploymentMode;
        use ah_rest_server::executor_presence::{
            EnrollmentProvenance, ExecutorPresenceRegistry, PresenceConfig,
        };
        let registry = Arc::new(ExecutorPresenceRegistry::new(PresenceConfig::production()));
        registry
            .register_in_org(
                "i-shared",
                "org-b",
                "i-shared",
                EnrollmentProvenance::Operator,
                std::time::Instant::now(),
            )
            .await;
        let window = registry.cfg().reattach_window;
        let hosted = PresenceLiveness::new(registry.clone(), DeploymentMode::MultiTenant);
        let local = PresenceLiveness::new(registry, DeploymentMode::SingleUser);
        assert_eq!(
            (
                hosted.is_live(&lease_of("org-a", "i-shared"), window).await,
                hosted.is_live(&lease_of("org-b", "i-shared"), window).await,
                local.is_live(&lease_of("tenant-zero", "i-shared"), window).await,
            ),
            (false, true, true),
            "a multi-tenant lease is live only on its own organization's presence row"
        );
    }

    /// `nomad-job` is on its built-in default endpoint exactly while
    /// `NOMAD_ADDR` is unset or blank; no other cloud orchestrator ever is.
    #[test]
    #[serial_test::serial(env)]
    fn nomad_default_endpoint_follows_nomad_addr() {
        use crate::agent::cloud_vm_session_launcher::cloud_orchestrator_endpoint_is_default;
        let _env = crate::test_env::EnvSnapshot::take();
        let observe = || {
            (
                cloud_orchestrator_endpoint_is_default("nomad-job"),
                cloud_orchestrator_endpoint_is_default("kube-pod"),
                cloud_orchestrator_endpoint_is_default("aws-ec2"),
            )
        };

        std::env::remove_var("NOMAD_ADDR");
        assert_eq!(observe(), (true, false, false), "NOMAD_ADDR unset");
        std::env::set_var("NOMAD_ADDR", "  ");
        assert_eq!(observe(), (true, false, false), "NOMAD_ADDR blank");
        std::env::set_var("NOMAD_ADDR", "http://nomad.internal:4646");
        assert_eq!(observe(), (false, false, false), "NOMAD_ADDR configured");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn resolves_nomad_orchestrator_from_tokio_runtime() {
        static IDS: &[&str] = &["nomad-job"];

        let orchestrators = resolve_reconciler_orchestrators(IDS).await;

        let nomad = orchestrators
            .get("nomad-job")
            .expect("nomad-job should resolve with its default local address");
        assert_eq!(nomad.cloud_id(), "nomad-job");
    }
}
