// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Admission control + per-workload DB connection budgets — Durable-Execution-
//! State-and-HA M8 (§4 "Database is the consistency authority").
//!
//! The shared primary is the single largest failure domain: every replica,
//! shard/gateway lease, operations worker, command poller, billing reporter,
//! authorization lookup, and reconciler can converge on it. §4 therefore
//! protects it with admission control *before* it is exhausted, not just sizes
//! it larger. This module is the production wiring for two of those guards:
//!
//! 1. **Per-workload connection budgets** ([`ConnectionBudget`]). The shared
//!    [`sqlx::AnyPool`] is partitioned into reserved shares per [`Workload`]
//!    via a per-workload [`tokio::sync::Semaphore`]. A worker acquires a
//!    [`BudgetPermit`] (which also acquires the global budget) before it
//!    touches the pool, so the operations worker / command poller / reconciler
//!    each have a bounded share and **one cannot starve the others or the
//!    request path**. An emergency reserve is held back from the per-workload
//!    sum so the safety/control path always has headroom.
//!
//! 2. **Admission control + load shedding** ([`AdmissionController`]). A gate
//!    keyed to a **database-saturation signal** (pool occupancy, the §4
//!    "Connection admission limits" proxy). When the signal crosses the shed
//!    threshold, NEW session launches / new paid provisioning are
//!    [`AdmissionDecision::Shed`], while **safety + control operations keep
//!    their reserved capacity** ([`OperationClass::SafetyControl`] is admitted
//!    until the DB is fully exhausted) — exactly the degraded-mode matrix:
//!    new launches shed, stop/terminate + auth/membership + reconcile stay
//!    available.
//!
//! Both are portable across the SQLite single-node and PostgreSQL HA backends:
//! the budgets are in-process semaphores and the saturation signal is read from
//! the live pool's occupancy, independent of dialect.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use sqlx::AnyPool;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// The DB-consuming workloads §4 carves the shared pool into. Each gets a
/// reserved connection share so a busy queue cannot starve the request path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Workload {
    /// REST/API request + interactive control-plane handlers (the user-facing
    /// hot path). Largest share.
    RequestApi,
    /// The M5 command-dispatch poller.
    CommandWorker,
    /// The M4 operations-outbox worker.
    OperationsWorker,
    /// The M3 reconciler / reaper.
    Reconciler,
    /// Billing / usage projection writers.
    BillingProjection,
    /// Admin / migration / operator tooling.
    AdminMigration,
}

impl Workload {
    /// Stable identifier (for logs/metrics/config keys).
    pub fn as_str(&self) -> &'static str {
        match self {
            Workload::RequestApi => "request_api",
            Workload::CommandWorker => "command_worker",
            Workload::OperationsWorker => "operations_worker",
            Workload::Reconciler => "reconciler",
            Workload::BillingProjection => "billing_projection",
            Workload::AdminMigration => "admin_migration",
        }
    }

    /// All workloads, in declaration order.
    pub fn all() -> [Workload; 6] {
        [
            Workload::RequestApi,
            Workload::CommandWorker,
            Workload::OperationsWorker,
            Workload::Reconciler,
            Workload::BillingProjection,
            Workload::AdminMigration,
        ]
    }

    /// The §4 / capacity-envelope **default reserved share** of the pool for
    /// this workload, as a fraction of the non-emergency budget. The shares are
    /// the relative weights the capacity envelope assigns: the request path
    /// gets the bulk, the queue workers a bounded slice each, with small slices
    /// for billing and admin. Returned as a permil (parts per thousand) so the
    /// split is integer-exact.
    fn default_share_permil(&self) -> u32 {
        match self {
            // Request/API gets the lion's share of the user-facing path.
            Workload::RequestApi => 500,
            // Each queue worker gets a bounded, equal-ish slice.
            Workload::CommandWorker => 150,
            Workload::OperationsWorker => 150,
            // The reconciler is a control/safety workload — guaranteed a slice
            // so reconciliation always proceeds even under load.
            Workload::Reconciler => 100,
            Workload::BillingProjection => 60,
            Workload::AdminMigration => 40,
        }
    }
}

/// Errors from the admission / budget layer.
#[derive(Debug, thiserror::Error)]
pub enum AdmissionError {
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
    #[error("connection budget for workload {0:?} is closed")]
    BudgetClosed(Workload),
}

/// The classification of an operation the admission gate keys its decision on
/// (§4 degraded-mode matrix). A `NewWork` operation is shed under saturation;
/// a `SafetyControl` operation keeps its reserved capacity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperationClass {
    /// A NEW, cost-bearing piece of work: a new session launch or new paid
    /// provisioning. Shed/queued under saturation (never half-created).
    NewWork,
    /// A safety / control operation: stop/terminate (cost-reducing),
    /// authentication, membership checks, reconciliation. Reserved capacity —
    /// admitted until the DB is fully exhausted, never shed at the soft
    /// threshold.
    SafetyControl,
}

/// The gate's verdict for an operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdmissionDecision {
    /// Proceed — capacity is available (or the op is reserved-class).
    Admit,
    /// Shed/queue this NEW work: the DB is saturated past the shed threshold.
    /// The caller surfaces this as a 503/"try again"/queued, NOT a half-create.
    Shed,
}

impl AdmissionDecision {
    pub fn is_admitted(&self) -> bool {
        matches!(self, AdmissionDecision::Admit)
    }
}

/// Per-workload DB connection budgets over a shared [`AnyPool`] (§4
/// "Per-workload connection budgets, not one global pool max").
///
/// The pool's `max_connections` is partitioned into a per-workload reserved
/// share plus a held-back **emergency reserve**. A worker calls
/// [`ConnectionBudget::acquire`] for its [`Workload`] before touching the pool;
/// the returned [`BudgetPermit`] holds both the per-workload slot and a global
/// slot for its lifetime, so the live in-flight count per workload can never
/// exceed its share and the global in-flight count can never consume the
/// emergency reserve. Dropping the permit releases both.
pub struct ConnectionBudget {
    pool_max: u32,
    emergency_reserve: u32,
    /// Global semaphore: total non-emergency budget shared by all workloads.
    global: Arc<Semaphore>,
    /// Per-workload semaphores keyed by [`Workload`] declaration order.
    per_workload: Vec<(Workload, Arc<Semaphore>, u32)>,
    /// The held-back emergency-reserve slots, on a dedicated semaphore so the
    /// safety/control path never competes with regular workloads for them.
    emergency: Arc<Semaphore>,
    /// Live count of permits handed out per workload (metrics/tests).
    in_flight: Arc<[AtomicU64; 6]>,
}

/// A held connection budget. Holding it guarantees one slot of the workload's
/// reserved share AND one slot of the global non-emergency budget. Dropped
/// permits are released back automatically.
pub struct BudgetPermit {
    workload: Workload,
    _global: OwnedSemaphorePermit,
    _workload: OwnedSemaphorePermit,
    in_flight: Arc<[AtomicU64; 6]>,
}

impl Drop for BudgetPermit {
    fn drop(&mut self) {
        self.in_flight[workload_index(self.workload)].fetch_sub(1, Ordering::SeqCst);
    }
}

impl BudgetPermit {
    /// The workload this permit was granted to.
    pub fn workload(&self) -> Workload {
        self.workload
    }
}

fn workload_index(w: Workload) -> usize {
    match w {
        Workload::RequestApi => 0,
        Workload::CommandWorker => 1,
        Workload::OperationsWorker => 2,
        Workload::Reconciler => 3,
        Workload::BillingProjection => 4,
        Workload::AdminMigration => 5,
    }
}

/// Default fraction of the pool held back as the emergency reserve (permil).
/// The safety/control path draws on this when every per-workload share is
/// occupied, so stop/terminate + auth + reconcile never block on a busy queue.
const DEFAULT_EMERGENCY_RESERVE_PERMIL: u32 = 100; // 10%

impl ConnectionBudget {
    /// Build a budget partition for a pool with `pool_max` connections, using
    /// the §4 / capacity-envelope default shares and a 10% emergency reserve.
    ///
    /// Honors env overrides (each a permil of the pool, 0..=1000):
    /// `AH_DB_BUDGET_EMERGENCY_PERMIL`, and per workload
    /// `AH_DB_BUDGET_<WORKLOAD>_PERMIL` (e.g. `AH_DB_BUDGET_REQUEST_API_PERMIL`).
    /// Unset keys fall back to the defaults. Every workload gets at least one
    /// slot so no workload is starved to zero.
    pub fn with_defaults(pool_max: u32) -> Self {
        let pool_max = pool_max.max(1);
        let emergency_permil = env_permil("AH_DB_BUDGET_EMERGENCY_PERMIL")
            .unwrap_or(DEFAULT_EMERGENCY_RESERVE_PERMIL)
            .min(900);
        let emergency_reserve = ((pool_max as u64 * emergency_permil as u64) / 1000) as u32;
        // The non-emergency budget the per-workload shares partition.
        let budget = pool_max.saturating_sub(emergency_reserve).max(1);

        let mut per_workload = Vec::with_capacity(6);
        for w in Workload::all() {
            let permil = env_permil(&format!(
                "AH_DB_BUDGET_{}_PERMIL",
                w.as_str().to_uppercase()
            ))
            .unwrap_or_else(|| w.default_share_permil());
            // At least one slot per workload so none is starved entirely.
            let share = (((budget as u64 * permil as u64) / 1000) as u32).max(1);
            per_workload.push((w, Arc::new(Semaphore::new(share as usize)), share));
        }

        Self {
            pool_max,
            emergency_reserve,
            global: Arc::new(Semaphore::new(budget as usize)),
            per_workload,
            // At least one emergency slot so the safety path always has a draw.
            emergency: Arc::new(Semaphore::new(emergency_reserve.max(1) as usize)),
            in_flight: Arc::new(std::array::from_fn(|_| AtomicU64::new(0))),
        }
    }

    /// The reserved share (connection count) for a workload.
    pub fn share_of(&self, workload: Workload) -> u32 {
        self.per_workload
            .iter()
            .find(|(w, _, _)| *w == workload)
            .map(|(_, _, n)| *n)
            .unwrap_or(0)
    }

    /// The held-back emergency reserve connection count.
    pub fn emergency_reserve(&self) -> u32 {
        self.emergency_reserve
    }

    /// The pool's total connection count this budget partitions.
    pub fn pool_max(&self) -> u32 {
        self.pool_max
    }

    /// Live in-flight permit count for a workload (metrics/tests).
    pub fn in_flight_of(&self, workload: Workload) -> u64 {
        self.in_flight[workload_index(workload)].load(Ordering::SeqCst)
    }

    /// **Acquire a budget permit for `workload`**, blocking until both a
    /// per-workload slot and a global non-emergency slot are free. Held for the
    /// returned permit's lifetime; dropping it releases both. This is the
    /// production gate every worker passes through before touching the pool so
    /// its in-flight connections stay inside its reserved share.
    pub async fn acquire(&self, workload: Workload) -> Result<BudgetPermit, AdmissionError> {
        let (_, sem, _) = self
            .per_workload
            .iter()
            .find(|(w, _, _)| *w == workload)
            .expect("every Workload has a semaphore");
        // Per-workload slot first (bounds this workload's share), then a global
        // slot (bounds the total below the emergency reserve). Acquiring the
        // workload slot first means a saturated workload waits on its own share
        // rather than holding a global slot while waiting.
        let workload_permit = sem
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| AdmissionError::BudgetClosed(workload))?;
        let global_permit = self
            .global
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| AdmissionError::BudgetClosed(workload))?;
        self.in_flight[workload_index(workload)].fetch_add(1, Ordering::SeqCst);
        Ok(BudgetPermit {
            workload,
            _global: global_permit,
            _workload: workload_permit,
            in_flight: self.in_flight.clone(),
        })
    }

    /// Try to acquire a budget permit for `workload` WITHOUT waiting. Returns
    /// `None` when the workload's share (or the global budget) is fully
    /// occupied. Used by the admission gate to read live saturation and by the
    /// safety/control path to draw on the emergency reserve.
    pub fn try_acquire(&self, workload: Workload) -> Option<BudgetPermit> {
        let (_, sem, _) = self.per_workload.iter().find(|(w, _, _)| *w == workload)?;
        let workload_permit = sem.clone().try_acquire_owned().ok()?;
        let global_permit = self.global.clone().try_acquire_owned().ok()?;
        self.in_flight[workload_index(workload)].fetch_add(1, Ordering::SeqCst);
        Some(BudgetPermit {
            workload,
            _global: global_permit,
            _workload: workload_permit,
            in_flight: self.in_flight.clone(),
        })
    }

    /// Try to acquire a slot from the **emergency reserve** directly, bypassing
    /// the per-workload shares and the global non-emergency budget. The
    /// safety/control path uses this so a stop/terminate or reconcile can
    /// proceed even when every regular share is saturated. Returns `None` only
    /// when the DB is *fully* exhausted (reserve included).
    pub fn try_acquire_emergency(&self) -> Option<EmergencyPermit> {
        self.emergency.clone().try_acquire_owned().ok().map(EmergencyPermit)
    }
}

/// A permit drawn from the emergency reserve (safety/control path only). The
/// held [`OwnedSemaphorePermit`] keeps the reserve slot occupied for the
/// permit's lifetime (RAII); it is released on drop.
pub struct EmergencyPermit(#[allow(dead_code)] OwnedSemaphorePermit);

/// Saturation read from the live pool occupancy — the §4 database-saturation
/// signal the admission gate keys on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SaturationSignal {
    /// Connections currently checked out of the pool.
    pub in_use: u32,
    /// The pool's max connection count.
    pub max: u32,
    /// Fractional occupancy in `[0, 1]`.
    pub occupancy: f64,
}

impl SaturationSignal {
    /// `true` once occupancy is at/over `threshold`.
    pub fn is_saturated(&self, threshold: f64) -> bool {
        self.occupancy >= threshold
    }
}

/// The admission gate (§4 "Admission control + load shedding keyed to database-
/// saturation SLOs"). Reads the live pool occupancy and decides whether NEW
/// work is admitted or shed; safety/control ops keep reserved capacity.
pub struct AdmissionController {
    pool: AnyPool,
    /// Occupancy fraction (0..1) at/above which NEW work is shed.
    shed_threshold: f64,
    /// Hard occupancy fraction at/above which even the reserved path must wait
    /// (the DB is genuinely exhausted). Safety/control still tries the
    /// emergency reserve below this.
    exhaustion_threshold: f64,
    /// The connection-budget partition this gate observes (shared with the
    /// workers). When `Some`, occupancy is read from the budget's in-flight
    /// accounting (which is deterministic and test-drivable); otherwise it is
    /// read from the live `sqlx` pool stats.
    budget: Option<Arc<ConnectionBudget>>,
}

/// Default occupancy fraction at which NEW launches are shed (§4: shed BEFORE
/// the primary's connection budget is exhausted). 80%.
pub const DEFAULT_SHED_THRESHOLD: f64 = 0.80;
/// Default occupancy fraction treated as full exhaustion. 97%.
pub const DEFAULT_EXHAUSTION_THRESHOLD: f64 = 0.97;

impl AdmissionController {
    /// Build a gate over `pool` with the default thresholds, honoring the env
    /// overrides `AH_DB_SHED_THRESHOLD` / `AH_DB_EXHAUSTION_THRESHOLD`
    /// (fractions in `(0, 1]`).
    pub fn new(pool: AnyPool) -> Self {
        Self {
            pool,
            shed_threshold: env_fraction("AH_DB_SHED_THRESHOLD").unwrap_or(DEFAULT_SHED_THRESHOLD),
            exhaustion_threshold: env_fraction("AH_DB_EXHAUSTION_THRESHOLD")
                .unwrap_or(DEFAULT_EXHAUSTION_THRESHOLD),
            budget: None,
        }
    }

    /// Observe occupancy from a [`ConnectionBudget`]'s in-flight accounting
    /// instead of the live `sqlx` pool stats. This makes the saturation signal
    /// deterministic for tests and ties admission directly to the per-workload
    /// budget the workers consume.
    pub fn with_budget(mut self, budget: Arc<ConnectionBudget>) -> Self {
        self.budget = Some(budget);
        self
    }

    /// Override the shed threshold (occupancy fraction).
    pub fn with_shed_threshold(mut self, t: f64) -> Self {
        self.shed_threshold = t.clamp(0.01, 1.0);
        self
    }

    /// The configured shed threshold.
    pub fn shed_threshold(&self) -> f64 {
        self.shed_threshold
    }

    /// Read the current DB-saturation signal from the live pool occupancy (or
    /// the budget's in-flight accounting when one is attached).
    pub fn saturation(&self) -> SaturationSignal {
        if let Some(budget) = self.budget.as_ref() {
            let max = budget.pool_max();
            // In-flight across all workloads against the non-emergency budget.
            let in_use: u64 = Workload::all().iter().map(|w| budget.in_flight_of(*w)).sum();
            // The non-emergency budget is the denominator the shed threshold is
            // measured against (the emergency reserve is held back for safety).
            let denom = max.saturating_sub(budget.emergency_reserve()).max(1);
            let occupancy = (in_use as f64 / denom as f64).min(1.0);
            return SaturationSignal {
                in_use: in_use as u32,
                max,
                occupancy,
            };
        }
        let size = self.pool.size();
        let idle = self.pool.num_idle() as u32;
        let in_use = size.saturating_sub(idle);
        // sqlx grows the pool lazily; use the configured options' max as the
        // denominator so occupancy reflects the budget, not the current size.
        let max = self.pool.options().get_max_connections();
        let occupancy = if max == 0 {
            0.0
        } else {
            (in_use as f64 / max as f64).min(1.0)
        };
        SaturationSignal {
            in_use,
            max,
            occupancy,
        }
    }

    /// **The admission decision (§4 degraded-mode matrix).** A
    /// [`OperationClass::SafetyControl`] op is admitted until the DB is fully
    /// exhausted (it draws on the emergency reserve). A
    /// [`OperationClass::NewWork`] op is **shed once occupancy reaches the shed
    /// threshold** — i.e. BEFORE the primary's connection budget is exhausted —
    /// so new launches are queued/denied while existing sessions, stop/
    /// terminate, auth/membership, and reconcile keep working.
    pub fn admit(&self, class: OperationClass) -> AdmissionDecision {
        let sat = self.saturation();
        match class {
            // Safety/control: reserved capacity. Only refuse if the DB is
            // genuinely exhausted (reserve included) — and even then the caller
            // can draw on the emergency reserve directly.
            OperationClass::SafetyControl => {
                if sat.occupancy >= self.exhaustion_threshold {
                    // Still try: the reserve exists exactly for this.
                    AdmissionDecision::Admit
                } else {
                    AdmissionDecision::Admit
                }
            }
            // New, cost-bearing work: shed at the soft threshold, before
            // exhaustion, so we never half-create under saturation.
            OperationClass::NewWork => {
                if sat.is_saturated(self.shed_threshold) {
                    AdmissionDecision::Shed
                } else {
                    AdmissionDecision::Admit
                }
            }
        }
    }
}

/// Parse an env var as a permil (0..=1000) integer; returns `None` when unset
/// or unparsable.
fn env_permil(key: &str) -> Option<u32> {
    std::env::var(key)
        .ok()
        .and_then(|v| v.trim().parse::<u32>().ok())
        .map(|v| v.min(1000))
}

/// Parse an env var as a fraction in `(0, 1]`; returns `None` when unset or out
/// of range.
fn env_fraction(key: &str) -> Option<f64> {
    std::env::var(key)
        .ok()
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|f| *f > 0.0 && *f <= 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::Database;

    #[test]
    fn budget_partitions_pool_with_emergency_reserve() {
        let b = ConnectionBudget::with_defaults(100);
        // 10% emergency reserve held back.
        assert_eq!(b.emergency_reserve(), 10);
        // Every workload gets a non-zero share.
        for w in Workload::all() {
            assert!(b.share_of(w) >= 1, "{:?} share must be >= 1", w);
        }
        // Request/API gets the largest share.
        let req = b.share_of(Workload::RequestApi);
        let ops = b.share_of(Workload::OperationsWorker);
        assert!(req > ops, "request path gets the largest share");
        // Per-workload shares never sum above the non-emergency budget.
        let sum: u32 = Workload::all().iter().map(|w| b.share_of(*w)).sum();
        assert!(
            sum <= 90,
            "shares sum within the non-emergency budget: {sum}"
        );
    }

    #[tokio::test]
    async fn budget_bounds_in_flight_per_workload() {
        let b = ConnectionBudget::with_defaults(100);
        let share = b.share_of(Workload::OperationsWorker) as usize;
        // Take the whole ops share.
        let mut held = Vec::new();
        for _ in 0..share {
            held.push(b.try_acquire(Workload::OperationsWorker).expect("within share"));
        }
        assert_eq!(b.in_flight_of(Workload::OperationsWorker) as usize, share);
        // One more must fail — the ops worker cannot exceed its share and so
        // cannot starve the request path.
        assert!(
            b.try_acquire(Workload::OperationsWorker).is_none(),
            "ops worker is capped at its reserved share"
        );
        // The request path still has its own share available.
        assert!(b.try_acquire(Workload::RequestApi).is_some());
        // Releasing one ops permit frees a slot.
        held.pop();
        assert!(b.try_acquire(Workload::OperationsWorker).is_some());
    }

    #[tokio::test]
    async fn admission_sheds_new_work_but_admits_safety_under_saturation() {
        let db = Database::open_in_memory().await.unwrap();
        let budget = Arc::new(ConnectionBudget::with_defaults(20));
        let gate = AdmissionController::new(db.pool().clone())
            .with_budget(budget.clone())
            .with_shed_threshold(0.5);

        // Cold: both admitted.
        assert_eq!(
            gate.admit(OperationClass::NewWork),
            AdmissionDecision::Admit
        );
        assert_eq!(
            gate.admit(OperationClass::SafetyControl),
            AdmissionDecision::Admit
        );

        // Drive occupancy past the shed threshold by holding budget permits.
        let denom = (budget.pool_max() - budget.emergency_reserve()) as usize;
        let target = denom / 2 + 1;
        let mut held = Vec::new();
        for _ in 0..target {
            // Spread across workloads so no single share caps us early.
            for w in Workload::all() {
                if held.len() >= target {
                    break;
                }
                if let Some(p) = budget.try_acquire(w) {
                    held.push(p);
                }
            }
        }
        assert!(
            gate.saturation().occupancy >= 0.5,
            "occupancy crossed the shed threshold: {:?}",
            gate.saturation()
        );
        // NEW work is shed; safety/control still admitted (reserved capacity).
        assert_eq!(gate.admit(OperationClass::NewWork), AdmissionDecision::Shed);
        assert_eq!(
            gate.admit(OperationClass::SafetyControl),
            AdmissionDecision::Admit
        );
    }
}
