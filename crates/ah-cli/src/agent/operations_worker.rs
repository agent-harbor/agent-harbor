// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable-Execution-State-and-HA M4: the operations-outbox worker.
//!
//! The worker drains the `operations` table written by the §5 launcher (and
//! any other producer of fenced external effects). For each claimed op it:
//!
//! 1. **fences on the shard epoch** — runs the substrate call ONLY while the
//!    op's carried `shard_epoch` still equals the live `shards.epoch` for its
//!    `(cell_id, shard_id)`. A stale-owner op (epoch below current) is failed
//!    without touching the provider — exactly the fencing of external side
//!    effects §4 requires (a paused ex-owner that resumes after losing the
//!    shard cannot provision).
//! 2. runs the op with the **stable** provider idempotency token
//!    ([`ah_local_db::provider_idempotency_key`]) so a duplicate call (e.g.
//!    from a different replica that also claimed a same-token op) is a provider
//!    no-op, not a second resource.
//! 3. on success records the provider handle on the op AND on the lease
//!    (`vm_id`), advancing the lease toward `running`.
//! 4. on an **ambiguous timeout** marks the op `uncertain` — the M3
//!    reconciler then adopts the existing resource by tag (never a blind
//!    re-create).
//!
//! The production loop ([`spawn_operations_worker`]) runs each create on a
//! task of its own ([`drain_once_concurrent`]), at most
//! [`MAX_CONCURRENT_CREATES`] at once, so a create that runs for minutes (an
//! AWS session on the plain base image) does not hold up the operations queued
//! behind it (Durable-Execution-State-and-HA §4 "Weighted fair dispatch across
//! orgs", §5 step 2).
//!
//! The worker is leaderless: any replica may run one. Claiming uses
//! `FOR UPDATE SKIP LOCKED` on PostgreSQL and an atomic conditional `UPDATE`
//! on SQLite, so multiple workers never run the same op concurrently. Even if
//! two workers somehow run the same `operation_id`, the stable provider token
//! makes the second provider call a no-op.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use ah_cloud_bootstrap::{
    BootstrapPayload, CreatorCredential, EnrollmentDetails, EnrollmentMethod,
};
use ah_cloud_vm::CloudOrchestrator;
use ah_local_db::{
    AnyPool, ClaimedOp, ConnectionBudget, DesiredState, LeaseState, LeaseStore, OperationsStore,
    ShardStore, Workload, lease_tags,
};
use ah_vm::{VmCreateOptions, VmError};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tracing::{info, warn};

/// How a substrate create resolved.
enum CreateOutcome {
    /// The provider returned a resource id.
    Created(String),
    /// An ambiguous timeout — the call may or may not have taken effect.
    /// Resolved by the reconciler (adopt-by-tag), never a blind re-create.
    Uncertain(String),
    /// A terminal failure.
    Failed(String),
}

/// Run a single drain pass: claim and process every currently-due queued op.
/// Returns the number of ops processed (for tests/metrics). One worker node id
/// is used for the claim bookkeeping.
pub async fn drain_once(
    pool: &AnyPool,
    orchestrators: &BTreeMap<String, Arc<dyn CloudOrchestrator>>,
    worker_node: &str,
    deployment_id: &str,
) -> usize {
    drain_once_budgeted(pool, orchestrators, worker_node, deployment_id, None).await
}

/// Like [`drain_once`] but acquires a [`Workload::OperationsWorker`] budget
/// permit from the shared [`ConnectionBudget`] (§4 per-workload connection
/// budgets) for the duration of the pass when one is provided, so this worker's
/// concurrent DB use stays inside its reserved share and cannot starve the
/// request path or the other queue workers. When `budget` is `None` (e.g. unit
/// tests, single-node mode) the pass runs unbudgeted.
pub async fn drain_once_budgeted(
    pool: &AnyPool,
    orchestrators: &BTreeMap<String, Arc<dyn CloudOrchestrator>>,
    worker_node: &str,
    deployment_id: &str,
    budget: Option<&ConnectionBudget>,
) -> usize {
    drain_pass(
        pool,
        orchestrators,
        worker_node,
        deployment_id,
        budget,
        OPERATION_CLAIM_TTL_SECS,
        None,
    )
    .await
}

/// How many creates one operations worker runs at once on tasks of their own
/// ([`drain_once_concurrent`]; Durable-Execution-State-and-HA §5 step 2).
///
/// The bound limits the provider work one replica runs in parallel (provider
/// calls and, for an AWS session on the plain base image, an SSH session that
/// copies the static `ah` and provisions the instance), not database
/// connections: a create task holds none while its provider call runs, and it
/// takes an [`Workload::OperationsWorker`] permit only for each claim renewal
/// and for its final writes. Four tasks renew a claim about every 25 s between
/// them ([`claim_renewal_interval`] of [`OPERATION_CLAIM_TTL_SECS`] is 100 s),
/// which the default share (one connection of a 10-connection pool) absorbs
/// with wide margin, leaving it mostly free for the drain pass.
pub const MAX_CONCURRENT_CREATES: usize = 4;

/// The create slots of one operations worker: how many more creates it may
/// start on tasks of their own. They outlive a drain pass, since a create
/// started in one pass runs on through the next ones, so the worker loop owns
/// them and lends them to each [`drain_once_concurrent`].
#[derive(Clone)]
pub struct CreateSlots {
    slots: Arc<Semaphore>,
}

impl CreateSlots {
    /// Slots for at most `bound` creates at once (at least one).
    pub fn new(bound: usize) -> Self {
        Self {
            slots: Arc::new(Semaphore::new(bound.max(1))),
        }
    }

    /// How many more creates may start now.
    pub fn available(&self) -> usize {
        self.slots.available_permits()
    }

    fn try_take(&self) -> Option<OwnedSemaphorePermit> {
        self.slots.clone().try_acquire_owned().ok()
    }
}

impl Default for CreateSlots {
    /// [`MAX_CONCURRENT_CREATES`] slots.
    fn default() -> Self {
        Self::new(MAX_CONCURRENT_CREATES)
    }
}

/// What a concurrent drain pass needs to start creates on tasks of their own.
struct Detach<'a> {
    slots: &'a CreateSlots,
    /// The budget a create task draws its renewal and final-write permits
    /// from; owned, since the task outlives the pass.
    budget: Option<Arc<ConnectionBudget>>,
}

/// One drain pass of the production worker loop
/// ([`spawn_operations_worker`]): like [`drain_once_budgeted`], except that a
/// create runs on a task of its own, holding one of `slots`, so it never
/// holds up the operations queued behind it (Durable-Execution-State-and-HA
/// §5 step 2).
///
/// The pass checks a claimed create's shard epoch and lease itself; the task
/// runs the provider call, renews the op's claim meanwhile and records the
/// outcome. While every slot is taken, the pass claims only operations that
/// are not creates ([`OperationsStore::claim_next_except_creates`]): a queued
/// create stays in the queue, unclaimed, for this worker's next pass or a
/// peer, and the deletes behind it still run. The returned count includes the
/// creates started, which may still be running.
pub async fn drain_once_concurrent(
    pool: &AnyPool,
    orchestrators: &BTreeMap<String, Arc<dyn CloudOrchestrator>>,
    worker_node: &str,
    deployment_id: &str,
    budget: Option<Arc<ConnectionBudget>>,
    slots: &CreateSlots,
) -> usize {
    drain_pass(
        pool,
        orchestrators,
        worker_node,
        deployment_id,
        budget.as_deref(),
        OPERATION_CLAIM_TTL_SECS,
        Some(Detach {
            slots,
            budget: budget.clone(),
        }),
    )
    .await
}

/// How long a worker's claim on an op lasts before a peer may reclaim it,
/// unless the worker renews it (DB time). A live worker renews it every
/// third of this while it runs the op ([`claim_renewal_interval`]), so only
/// a dead worker's claim expires.
pub const OPERATION_CLAIM_TTL_SECS: i64 = 300;

/// [`drain_once`] with ops claimed for `claim_ttl_secs` instead of
/// [`OPERATION_CLAIM_TTL_SECS`]. Tests use a short claim to show that an op
/// which runs longer than its claim keeps it.
pub async fn drain_once_with_claim_ttl(
    pool: &AnyPool,
    orchestrators: &BTreeMap<String, Arc<dyn CloudOrchestrator>>,
    worker_node: &str,
    deployment_id: &str,
    claim_ttl_secs: i64,
) -> usize {
    drain_pass(
        pool,
        orchestrators,
        worker_node,
        deployment_id,
        None,
        claim_ttl_secs,
        None,
    )
    .await
}

/// The interval at which a running op's claim is renewed: a third of the
/// claim's TTL (100 s for [`OPERATION_CLAIM_TTL_SECS`]), so two renewals can
/// fail before a peer may reclaim it. Mirrors the command dispatch worker's.
fn claim_renewal_interval(claim_ttl_secs: i64) -> Duration {
    Duration::from_millis(
        u64::try_from(claim_ttl_secs.saturating_mul(1000) / 3).unwrap_or(0).max(100),
    )
}

async fn drain_pass(
    pool: &AnyPool,
    orchestrators: &BTreeMap<String, Arc<dyn CloudOrchestrator>>,
    worker_node: &str,
    deployment_id: &str,
    budget: Option<&ConnectionBudget>,
    claim_ttl_secs: i64,
    detach: Option<Detach<'_>>,
) -> usize {
    // Hold a per-workload permit for the whole pass: it bounds the operations
    // worker's concurrent claim/process DB connections to its reserved share.
    // A create task started by this pass takes permits of its own, from the
    // same share, only around its DB statements (`Detach::budget`).
    let _permit = match budget {
        Some(b) => match b.acquire(Workload::OperationsWorker).await {
            Ok(p) => Some(p),
            Err(e) => {
                warn!(error = %e, "M8: operations-worker budget acquire failed; skipping pass");
                return 0;
            }
        },
        None => None,
    };
    let ops = OperationsStore::new(pool);
    let mut processed = 0usize;
    // Bound the per-pass work so a flood can't starve the loop; the periodic
    // tick picks up the rest.
    for _ in 0..256 {
        // With every create slot taken, leave queued creates unclaimed. Only
        // this pass takes slots (the loop runs one pass at a time) and tasks
        // only return them, so a slot seen free here is still free below.
        let slots_full = detach.as_ref().is_some_and(|d| d.slots.available() == 0);
        let claim = if slots_full {
            ops.claim_next_except_creates(worker_node, claim_ttl_secs).await
        } else {
            ops.claim_next(worker_node, claim_ttl_secs).await
        };
        let claimed = match claim {
            Ok(Some(op)) => op,
            Ok(None) => break,
            Err(e) => {
                warn!(error = %e, "M4: operations worker claim failed");
                break;
            }
        };
        let slot = match &detach {
            Some(d) if claimed.op_type == "create" => d.slots.try_take(),
            _ => None,
        };
        match (slot, &detach) {
            (Some(slot), Some(d)) => {
                start_detached_create(
                    pool,
                    orchestrators,
                    claimed,
                    deployment_id,
                    worker_node,
                    claim_ttl_secs,
                    d.budget.clone(),
                    slot,
                )
                .await;
            }
            // A delete, any op of a sequential pass, and (defensively) a
            // create that found no slot run here, to their end.
            _ => {
                process_op_renewing_claim(
                    pool,
                    orchestrators,
                    &claimed,
                    deployment_id,
                    worker_node,
                    claim_ttl_secs,
                )
                .await;
            }
        }
        processed += 1;
    }
    processed
}

/// Start a claimed create on a task of its own ([`drain_once_concurrent`]).
/// The shard-epoch fence and the lease checks run here, in the pass, under
/// its budget permit; the task, holding `slot` until it ends, runs the
/// provider call while it renews the op's claim, then records the outcome.
#[allow(clippy::too_many_arguments)]
async fn start_detached_create(
    pool: &AnyPool,
    orchestrators: &BTreeMap<String, Arc<dyn CloudOrchestrator>>,
    op: ClaimedOp,
    deployment_id: &str,
    worker_node: &str,
    claim_ttl_secs: i64,
    budget: Option<Arc<ConnectionBudget>>,
    slot: OwnedSemaphorePermit,
) {
    if !passes_shard_epoch_fence(pool, &op, worker_node).await {
        return;
    }
    let Some(prepared) = prepare_create(pool, orchestrators, &op, deployment_id, worker_node).await
    else {
        return;
    };
    let pool = pool.clone();
    let worker_node = worker_node.to_string();
    tokio::spawn(async move {
        let _slot = slot;
        let work = async {
            let lease_id = prepared.lease_id.clone();
            let outcome = prepared.run().await;
            record_create_outcome(
                &pool,
                &op,
                &lease_id,
                outcome,
                &worker_node,
                budget.as_deref(),
            )
            .await;
        };
        run_renewing_claim(
            &pool,
            &op,
            &worker_node,
            claim_ttl_secs,
            budget.as_deref(),
            work,
        )
        .await;
    });
}

/// The connection-budget permit a create task's claim renewal holds: one
/// of the [`Workload::OperationsWorker`] share, or, when that share stayed
/// taken for [`renewal_permit_wait`], one of the emergency reserve
/// ([`renewal_permit`]). Held only for its RAII release.
#[allow(dead_code)]
enum RenewalPermit {
    Share(ah_local_db::BudgetPermit),
    Emergency(ah_local_db::EmergencyPermit),
}

/// How long a create task's claim renewal waits for a permit of the
/// operations worker's share before it draws on the emergency reserve: half
/// the renewal interval, so the renewal still lands well inside the claim.
fn renewal_permit_wait(claim_ttl_secs: i64) -> Duration {
    claim_renewal_interval(claim_ttl_secs) / 2
}

/// A permit for one claim renewal of a create task
/// (Durable-Execution-State-and-HA §5 step 2).
///
/// The drain pass holds a permit of the same share for its whole length,
/// and with the default share (one connection) a pass that runs a long run
/// of deletes would keep the renewal waiting. A renewal kept waiting past
/// the claim's TTL loses the claim, and a peer then runs the create again
/// although this worker is still running it: the very double effect the
/// renewal exists to prevent. So after `wait` the renewal draws on the
/// emergency reserve, the share the safety and control path keeps for when
/// every regular share is busy (§4); a renewal is one short `UPDATE`.
async fn renewal_permit(
    budget: &ConnectionBudget,
    wait: Duration,
) -> Result<RenewalPermit, String> {
    match tokio::time::timeout(wait, budget.acquire(Workload::OperationsWorker)).await {
        Ok(Ok(permit)) => Ok(RenewalPermit::Share(permit)),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_elapsed) => {
            budget.try_acquire_emergency().map(RenewalPermit::Emergency).ok_or_else(|| {
                format!(
                    "the operations worker's share stayed taken for {wait:?} \
                     and the emergency reserve is exhausted"
                )
            })
        }
    }
}

/// [`process_op`] while renewing the op's claim ([`run_renewing_claim`]).
/// It runs inside a drain pass, which already holds the pass's budget
/// permit, so its renewals take none.
async fn process_op_renewing_claim(
    pool: &AnyPool,
    orchestrators: &BTreeMap<String, Arc<dyn CloudOrchestrator>>,
    op: &ClaimedOp,
    deployment_id: &str,
    worker_node: &str,
    claim_ttl_secs: i64,
) {
    let processing = process_op(pool, orchestrators, op, deployment_id, worker_node);
    run_renewing_claim(pool, op, worker_node, claim_ttl_secs, None, processing).await;
}

/// Run `work` (an op's processing) while renewing the op's claim every
/// [`claim_renewal_interval`], so an op that runs longer than its claim (an
/// AWS create on the plain base image waits for the instance and provisions
/// it over SSH, minutes) is never reclaimed and re-run by a peer while this
/// worker still runs it (Durable-Execution-State-and-HA §4). If this worker
/// dies, renewal stops with it and the claim expires as before. If the claim
/// is lost anyway (renewals failed for a whole TTL), the op still runs to its
/// end here: its terminal writes are fenced on the claim and become no-ops.
///
/// `budget`, when given, is drawn on for one [`Workload::OperationsWorker`]
/// permit per renewal: a create task, which runs outside any pass, passes
/// it; a drain pass, which already holds a permit, passes `None`.
async fn run_renewing_claim<F>(
    pool: &AnyPool,
    op: &ClaimedOp,
    worker_node: &str,
    claim_ttl_secs: i64,
    budget: Option<&ConnectionBudget>,
    work: F,
) where
    F: std::future::Future<Output = ()>,
{
    let renewal = async {
        let ops = OperationsStore::new(pool);
        let mut ticker = tokio::time::interval(claim_renewal_interval(claim_ttl_secs));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // The first tick completes at once; the claim was just taken.
        ticker.tick().await;
        loop {
            ticker.tick().await;
            let _permit = match budget {
                Some(b) => match renewal_permit(b, renewal_permit_wait(claim_ttl_secs)).await {
                    Ok(p) => Some(p),
                    Err(why) => {
                        warn!(
                            operation_id = %op.operation_id,
                            error = %why,
                            "M8: no connection budget for a claim renewal; skipping it"
                        );
                        continue;
                    }
                },
                None => None,
            };
            match ops.renew_claim(&op.operation_id, worker_node, claim_ttl_secs).await {
                Ok(true) => {}
                Ok(false) => {
                    warn!(
                        operation_id = %op.operation_id,
                        "M4: a running op's claim is no longer this worker's; stopping its renewal"
                    );
                    return;
                }
                Err(e) => warn!(
                    operation_id = %op.operation_id,
                    error = %e,
                    "M4: could not renew a running op's claim"
                ),
            }
        }
    };
    tokio::pin!(work);
    tokio::select! {
        () = &mut work => {}
        () = renewal => (&mut work).await,
    }
}

/// Process one claimed op: fence on the shard epoch, then run it with the
/// stable provider idempotency token.
async fn process_op(
    pool: &AnyPool,
    orchestrators: &BTreeMap<String, Arc<dyn CloudOrchestrator>>,
    op: &ClaimedOp,
    deployment_id: &str,
    worker_node: &str,
) {
    if !passes_shard_epoch_fence(pool, op, worker_node).await {
        return;
    }
    let ops = OperationsStore::new(pool);
    match op.op_type.as_str() {
        "create" => process_create(pool, orchestrators, op, deployment_id, worker_node).await,
        "delete" => process_delete(pool, orchestrators, op, worker_node).await,
        other => {
            warn!(operation_id = %op.operation_id, op_type = %other, "M4: unsupported op_type; failing op");
            let _ = ops
                .mark_failed(
                    &op.operation_id,
                    Some(r#"{"error":"unsupported op_type"}"#),
                    Some(worker_node),
                )
                .await;
        }
    }
}

/// The shard-epoch fence (§4): whether `op` may run, i.e. its carried epoch
/// is still current for its `(cell_id, shard_id)` (or no shard row exists:
/// unfenced single-node). A stale-owner op is failed, and an op whose epoch
/// cannot be read is requeued, both WITHOUT touching the provider; `false`
/// then.
async fn passes_shard_epoch_fence(pool: &AnyPool, op: &ClaimedOp, worker_node: &str) -> bool {
    let ops = OperationsStore::new(pool);
    let shards = ShardStore::new(pool);
    // Run ONLY while the carried epoch is still current for this
    // (cell_id, shard_id). A stale-owner op is failed WITHOUT touching the
    // provider.
    match shards.current_epoch(&op.cell_id, &op.shard_id).await {
        Ok(Some(current)) if current != op.shard_epoch => {
            warn!(
                operation_id = %op.operation_id,
                cell_id = %op.cell_id,
                shard_id = %op.shard_id,
                op_epoch = op.shard_epoch,
                current_epoch = current,
                "M4: fencing stale-owner operation (op epoch != current shard epoch); not touching provider"
            );
            let _ = ops
                .mark_failed(
                    &op.operation_id,
                    Some(r#"{"fenced":"stale shard epoch"}"#),
                    Some(worker_node),
                )
                .await;
            false
        }
        Ok(_) => true, // current (or no shard row → unfenced single-node)
        Err(e) => {
            warn!(operation_id = %op.operation_id, error = %e, "M4: shard epoch lookup failed; requeueing op");
            let _ = ops.requeue(&op.operation_id, 5, Some(worker_node)).await;
            false
        }
    }
}

/// Run a claimed create to its end: [`prepare_create`], the provider call
/// ([`PreparedCreate::run`]) and [`record_create_outcome`].
async fn process_create(
    pool: &AnyPool,
    orchestrators: &BTreeMap<String, Arc<dyn CloudOrchestrator>>,
    op: &ClaimedOp,
    deployment_id: &str,
    worker_node: &str,
) {
    let Some(prepared) = prepare_create(pool, orchestrators, op, deployment_id, worker_node).await
    else {
        return;
    };
    let lease_id = prepared.lease_id.clone();
    let outcome = prepared.run().await;
    record_create_outcome(pool, op, &lease_id, outcome, worker_node, None).await;
}

/// A create that passed its checks, with everything its provider call needs
/// and no borrow of the pool: [`drain_once_concurrent`] runs it on a task.
struct PreparedCreate {
    lease_id: String,
    adapter: Arc<dyn CloudOrchestrator>,
    vm_name: String,
    base_image: String,
    payload: BootstrapPayload,
    tags: BTreeMap<String, String>,
    token: String,
    region: Option<String>,
    /// The session the lease names; an AWS launch's STS session is named
    /// after it ([`aws_adapter_for_launch`]).
    session_id: Option<String>,
    /// The session's lifetime deadline (the lease's `expires_at`, as the
    /// launcher recorded it); `None` when it named none. An AWS launch tags
    /// what it creates with it, clamped to `limits.max_deadline`
    /// ([`aws_adapter_for_launch`]).
    deadline: Option<String>,
}

/// Check a claimed create against its lease and gather its provider call's
/// inputs. An op that must not run (no lease, a lease that no longer awaits
/// its create) is failed, and one whose adapter is missing is requeued, here;
/// `None` then.
async fn prepare_create(
    pool: &AnyPool,
    orchestrators: &BTreeMap<String, Arc<dyn CloudOrchestrator>>,
    op: &ClaimedOp,
    deployment_id: &str,
    worker_node: &str,
) -> Option<PreparedCreate> {
    let ops = OperationsStore::new(pool);
    let store = LeaseStore::new(pool);

    let Some(lease_id) = op.lease_id.clone() else {
        let _ = ops
            .mark_failed(
                &op.operation_id,
                Some(r#"{"error":"create op has no lease_id"}"#),
                Some(worker_node),
            )
            .await;
        return None;
    };
    let Ok(Some(lease)) = store.get(&lease_id).await else {
        let _ = ops
            .mark_failed(
                &op.operation_id,
                Some(r#"{"error":"lease not found"}"#),
                Some(worker_node),
            )
            .await;
        return None;
    };
    // A create runs only under a lease that is still waiting for it:
    // `creating` (or `intended`) with goal `running`. The REST handler reserves
    // a session's lease before it mints the token (Batch K2a), so a concurrent
    // stop can flip the goal to `terminated` after the launch checked its
    // reservation but before the launch enqueued this op. That stop's delete
    // op may already have run and found no resource to delete, and the
    // launch's own second teardown is the same (deduplicated) delete op, so a
    // resource created now would be left for the reconciler. A lease that is
    // torn down, failed or already adopted never gets a resource from here
    // (Durable-Execution-State-and-HA §2 I1, I3).
    let awaits_create = matches!(lease.state, LeaseState::Creating | LeaseState::Intended)
        && lease.desired == DesiredState::Running;
    if !awaits_create {
        warn!(
            operation_id = %op.operation_id,
            lease_id = %lease_id,
            state = lease.state.as_str(),
            desired = lease.desired.as_str(),
            "M4: the lease no longer awaits its create (torn down before the create ran); \
             failing the op without touching the provider"
        );
        let _ = ops
            .mark_failed(
                &op.operation_id,
                Some(r#"{"refused":"lease no longer awaits its create"}"#),
                Some(worker_node),
            )
            .await;
        return None;
    }
    let Some(adapter) = orchestrators.get(&lease.orchestrator).cloned() else {
        warn!(operation_id = %op.operation_id, orchestrator = %lease.orchestrator, "M4: no adapter for orchestrator; requeueing");
        let _ = ops.requeue(&op.operation_id, 30, Some(worker_node)).await;
        return None;
    };

    // The I2 tag map (ah-lease-id + ah-owner) the adapter stamps onto the
    // resource, so the reconciler can adopt-by-tag. M10: merge the always-on
    // tenant labeling (tenant label, disk encryption, egress policy, isolation
    // boundary) the launcher recorded on the lease attributes so the
    // worker-created disk/snapshot/instance is tenant-labelled + encrypted and
    // carries its boundary on the substrate, exactly as the inline path does.
    let labeling = labeling_tags_from_attributes(lease.attributes.as_deref());
    let tags = lease_tags(deployment_id, &lease_id, labeling);
    // The STABLE provider idempotency token derived from operation_id — a retry
    // (even from another replica) is a provider no-op.
    let token = op.provider_idempotency_key.clone();
    let vm_name = vm_name_for_lease(&lease);
    // The base image to boot. The launcher records it on the lease
    // `attributes` (`{"base_image": ...}`); when absent we pass the `"default"`
    // sentinel so the adapter resolves its own base image (e.g. AWS
    // `resolve_base_image`). We must NOT pass `vm_name` (a resource name) as the
    // image — that makes GCP/OCI/Hetzner/Azure/DO/OpenStack fail with
    // image-not-found.
    let base_image = base_image_from_attributes(lease.attributes.as_deref())
        .unwrap_or_else(|| "default".to_string());
    // Prefer the REAL BI1 bootstrap payload the launcher committed into the op
    // (server_url, fleet url, JWT + JTI, CA pin) so the worker-created VM can
    // actually enroll. Fall back to a minimal payload only if the op carried
    // none (e.g. an op enqueued by a non-launcher producer).
    let payload = op
        .payload
        .as_deref()
        .and_then(|p| serde_json::from_str::<BootstrapPayload>(p).ok())
        .unwrap_or_else(|| build_bootstrap_payload(&vm_name, &lease.org_id));

    Some(PreparedCreate {
        lease_id,
        adapter,
        vm_name,
        base_image,
        payload,
        tags,
        token,
        region: lease.region.clone(),
        session_id: lease.session_id.clone(),
        deadline: lease.expires_at.clone(),
    })
}

impl PreparedCreate {
    /// The provider call, on the blocking pool (the adapters are synchronous).
    async fn run(self) -> CreateOutcome {
        let PreparedCreate {
            lease_id,
            adapter,
            vm_name,
            base_image,
            payload,
            tags,
            token,
            region,
            session_id,
            deadline,
        } = self;
        tokio::task::spawn_blocking(move || {
            let opts = VmCreateOptions {
                name: Some(vm_name.as_str()),
                image: base_image.as_str(),
                cpus: None,
                memory_mb: None,
                disk_gb: None,
                mounts: Vec::new(),
                ssh_user: None,
                cloud_init: None,
            };
            // AWS decides between the session image and the plain base image
            // by the session image lookup (CVA-AREQ3); every other adapter
            // creates as it always has.
            let created = match adapter.as_aws_ec2() {
                // The daemon shares one adapter between launches; this
                // launch mints its own session, named after its session and
                // narrowed to its run (AWC-AREQ2).
                Some(aws) => parse_launch_deadline(deadline.as_deref())
                    .and_then(|deadline| {
                        aws_adapter_for_launch(aws, &lease_id, session_id.as_deref(), deadline)
                    })
                    .and_then(|launch| {
                        create_aws_session(
                            launch.as_ref().unwrap_or(aws),
                            region.as_deref(),
                            &lease_id,
                            opts,
                            &payload,
                            &tags,
                            &token,
                        )
                    }),
                None => adapter.create_vm_with_idempotency(&opts, &payload, &tags, &token),
            };
            match created {
                Ok(vm_id) => CreateOutcome::Created(vm_id),
                // An ambiguous timeout: the provider may have created the
                // resource but we never saw the response. Mark uncertain →
                // reconcile adopts.
                Err(VmError::StateUnknown(msg)) => CreateOutcome::Uncertain(msg),
                Err(e) => CreateOutcome::Failed(e.to_string()),
            }
        })
        .await
        .unwrap_or_else(|e| CreateOutcome::Failed(format!("join: {e}")))
    }
}

/// Record how a create resolved, on the op and its lease. The writes are
/// fenced on this worker's claim. `budget`, when given, is drawn on for one
/// [`Workload::OperationsWorker`] permit held across the writes: a create
/// task passes it; a drain pass, which already holds one, passes `None`.
async fn record_create_outcome(
    pool: &AnyPool,
    op: &ClaimedOp,
    lease_id: &str,
    outcome: CreateOutcome,
    worker_node: &str,
    budget: Option<&ConnectionBudget>,
) {
    let _permit = match budget {
        Some(b) => match b.acquire(Workload::OperationsWorker).await {
            Ok(p) => Some(p),
            // A closed budget means the process is stopping. Write anyway:
            // losing the outcome would leave a created resource for the
            // reconciler to adopt by tag.
            Err(e) => {
                warn!(
                    operation_id = %op.operation_id,
                    error = %e,
                    "M8: operations-worker budget acquire failed; recording the create's outcome without a permit"
                );
                None
            }
        },
        None => None,
    };
    let ops = OperationsStore::new(pool);
    let store = LeaseStore::new(pool);
    match outcome {
        CreateOutcome::Created(vm_id) => {
            let _ = store.record_substrate_id(lease_id, Some(&vm_id), None).await;
            let _ = ops
                .mark_succeeded(&op.operation_id, Some(&vm_id), None, Some(worker_node))
                .await;
            info!(
                operation_id = %op.operation_id,
                lease_id = %lease_id,
                vm_id = %vm_id,
                "M4: create op succeeded; vm_id recorded on lease (provider idempotency token used)"
            );
        }
        CreateOutcome::Uncertain(msg) => {
            warn!(
                operation_id = %op.operation_id,
                lease_id = %lease_id,
                reason = %msg,
                "M4: create op ambiguous (state unknown) → uncertain; reconciler will adopt-by-tag, never blind re-create"
            );
            let _ = ops
                .mark_uncertain(
                    &op.operation_id,
                    Some(r#"{"reason":"ambiguous create timeout"}"#),
                    Some(worker_node),
                )
                .await;
        }
        CreateOutcome::Failed(msg) => {
            warn!(operation_id = %op.operation_id, lease_id = %lease_id, error = %msg, "M4: create op failed");
            let _ = ops
                .mark_failed(
                    &op.operation_id,
                    Some(r#"{"error":"create failed"}"#),
                    Some(worker_node),
                )
                .await;
            let _ = store.mark_failed(lease_id).await;
        }
    }
}

async fn process_delete(
    pool: &AnyPool,
    orchestrators: &BTreeMap<String, Arc<dyn CloudOrchestrator>>,
    op: &ClaimedOp,
    worker_node: &str,
) {
    let ops = OperationsStore::new(pool);
    let store = LeaseStore::new(pool);
    let Some(lease_id) = op.lease_id.clone() else {
        let _ = ops
            .mark_failed(
                &op.operation_id,
                Some(r#"{"error":"delete op has no lease_id"}"#),
                Some(worker_node),
            )
            .await;
        return;
    };
    let Ok(Some(lease)) = store.get(&lease_id).await else {
        let _ = ops
            .mark_failed(
                &op.operation_id,
                Some(r#"{"error":"lease not found"}"#),
                Some(worker_node),
            )
            .await;
        return;
    };
    let Some(adapter) = orchestrators.get(&lease.orchestrator).cloned() else {
        let _ = ops.requeue(&op.operation_id, 30, Some(worker_node)).await;
        return;
    };
    let vm_id = lease.vm_id.clone().unwrap_or_default();
    if vm_id.is_empty() {
        // Nothing to delete on the substrate; the reconciler resolves by tag.
        let _ = ops.mark_succeeded(&op.operation_id, None, None, Some(worker_node)).await;
        return;
    }
    if is_owning_lease_fence(op.payload.as_deref()) {
        process_fenced_delete(
            pool,
            adapter,
            op,
            &lease_id,
            &vm_id,
            lease.session_id,
            worker_node,
        )
        .await;
        return;
    }
    let adapter_for_blocking = adapter.clone();
    let vm_for_blocking = vm_id.clone();
    let lease_for_blocking = lease_id.clone();
    let session_id = lease.session_id.clone();
    let teardown_session = lease.session_id.clone();
    let confirmed = tokio::task::spawn_blocking(move || -> Result<bool, VmError> {
        // A removal the run's ledger teardown could not make stays open in
        // the ledger, and the op is retried.
        let aws_launch = aws_run_teardown(
            adapter_for_blocking.as_ref(),
            &lease_for_blocking,
            session_id.as_deref(),
            &vm_for_blocking,
        )?;
        let adapter_for_blocking: &dyn CloudOrchestrator = match &aws_launch {
            Some(aws) => aws,
            None => {
                match adapter_for_blocking.delete_vm(&vm_for_blocking, true) {
                    Ok(()) | Err(VmError::NotFound(_)) => {}
                    Err(VmError::StateUnknown(m)) => return Err(VmError::StateUnknown(m)),
                    Err(e) => return Err(e),
                }
                adapter_for_blocking.as_ref()
            }
        };
        let listed = adapter_for_blocking.list_vms()?;
        Ok(!listed.iter().any(|v| v.id == vm_for_blocking))
    })
    .await
    .unwrap_or(Ok(false));

    match confirmed {
        Ok(true) => {
            let _ = store.mark_terminated(&lease_id, true).await;
            // AWC-AREQ5 L1: the run's teardown is finished and proven after
            // the instance's termination, which is recorded first and as it
            // is; what remains is reported in the op's result, apart from it.
            let teardown = {
                let lease_id = lease_id.clone();
                tokio::task::spawn_blocking(move || {
                    aws_teardown_result(
                        adapter.as_ref(),
                        &lease_id,
                        teardown_session.as_deref(),
                        &ah_cloud_vm::aws_teardown::TeardownPolicy::default(),
                    )
                })
                .await
                .unwrap_or(None)
            };
            let _ = ops
                .mark_succeeded(
                    &op.operation_id,
                    Some(&vm_id),
                    teardown.as_deref(),
                    Some(worker_node),
                )
                .await;
        }
        Ok(false) => {
            // Not confirmed gone — leave the lease non-terminal, requeue.
            let _ = ops.requeue(&op.operation_id, 15, Some(worker_node)).await;
        }
        Err(VmError::StateUnknown(_)) => {
            let _ = ops
                .mark_uncertain(
                    &op.operation_id,
                    Some(r#"{"reason":"ambiguous delete timeout"}"#),
                    Some(worker_node),
                )
                .await;
        }
        Err(_) => {
            let _ = ops.requeue(&op.operation_id, 15, Some(worker_node)).await;
        }
    }
}

/// The `fence` value of a `delete` op's payload that makes it the STONITH of
/// a lease's instance (Task-Resource-Management §8.3, "Which instance is the
/// stale one"): the worker deletes the instance under the lease's recorded
/// id only while it carries the lease's own R3 owning-lease tag
/// (`ah-lease-id`), and confirms it gone when no instance under the id
/// carries that tag. [`crate::agent::session_restart::LedgerSubstrateController`]
/// sets it. A `delete` op without it (a teardown) deletes the recorded id as
/// before.
pub const OWNING_LEASE_FENCE: &str = "owning-lease-tag";

/// Whether a `delete` op's payload asks for the owning-lease fence
/// ([`OWNING_LEASE_FENCE`]).
fn is_owning_lease_fence(payload: Option<&str>) -> bool {
    payload
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
        .is_some_and(|value| {
            value.get("fence").and_then(|f| f.as_str()) == Some(OWNING_LEASE_FENCE)
        })
}

/// One reading of the instance a lease recorded, by its R3 owning-lease tag
/// (Task-Resource-Management §8.3, "Which instance is the stale one").
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwningLeaseReading {
    /// No instance is listed under the id.
    Absent,
    /// The instance under the id carries the lease's own tag: it is the
    /// stale one.
    Stale,
    /// The instance under the id carries another lease's tag: not the stale
    /// one, never terminated by this lease's fence.
    OtherLease(String),
    /// The instance under the id carries no owning-lease tag (created before
    /// R3 tagging, or by someone else): it can be neither confirmed as the
    /// stale one nor told apart from a newcomer, so it is not terminated and
    /// the stale one is not counted absent while it is there.
    Untagged,
}

impl OwningLeaseReading {
    /// Whether this reading confirms the stale instance gone: no instance
    /// under the id carries the lease's tag, and none is untagged.
    pub fn confirms_gone(&self) -> bool {
        matches!(self, Self::Absent | Self::OtherLease(_))
    }

    /// The reading as recorded in the fence's evidence.
    pub fn as_evidence(&self) -> String {
        match self {
            Self::Absent => "absent".to_string(),
            Self::Stale => "stale".to_string(),
            Self::OtherLease(lease) => format!("other-lease:{lease}"),
            Self::Untagged => "untagged".to_string(),
        }
    }
}

/// Read the owning-lease tag of the instance `adapter` lists under `vm_id`,
/// against `lease_id`. Presence is the inventory's (`list_vms`, as the
/// confirmation has always read it); the tag is the one the tagged inventory
/// reports for that id (`list_tagged` with no filter, so an instance without
/// AH tags is seen too). Blocking: it calls the provider. An inventory that
/// cannot be read is an error: nothing can be confirmed or deleted on it.
pub fn read_owning_lease(
    adapter: &dyn CloudOrchestrator,
    vm_id: &str,
    lease_id: &str,
) -> Result<OwningLeaseReading, VmError> {
    if !adapter.list_vms()?.iter().any(|v| v.id == vm_id) {
        return Ok(OwningLeaseReading::Absent);
    }
    let tagged = adapter.list_tagged(&ah_cloud_vm::ListFilter::default())?;
    let tags: Vec<&String> = tagged
        .iter()
        .filter(|r| r.vm_id == vm_id)
        .filter_map(|r| r.tags.get(ah_cloud_vm::LEASE_ID_KEY))
        .collect();
    Ok(if tags.iter().any(|tag| tag.as_str() == lease_id) {
        OwningLeaseReading::Stale
    } else if let Some(other) = tags.first() {
        OwningLeaseReading::OtherLease((*other).clone())
    } else {
        OwningLeaseReading::Untagged
    })
}

/// What the owning-lease fence of one `delete` attempt did: the reading
/// immediately before the delete, whether it deleted, and the reading right
/// after the delete (Task-Resource-Management §8.3, "Known limit": both
/// readings are recorded with the outcome).
#[derive(Debug, Clone, PartialEq, Eq)]
struct FencedDelete {
    before: Result<OwningLeaseReading, String>,
    deleted: bool,
    after: Option<Result<OwningLeaseReading, String>>,
    delete_error: Option<String>,
}

impl FencedDelete {
    /// The reading the outcome rests on: the one after the delete when it
    /// ran, the one before it otherwise.
    fn last(&self) -> &Result<OwningLeaseReading, String> {
        self.after.as_ref().unwrap_or(&self.before)
    }

    /// The outcome named in the evidence.
    fn outcome(&self) -> &'static str {
        if self.delete_error.is_some() {
            return "delete-failed";
        }
        match self.last() {
            Ok(reading) if reading.confirms_gone() => "confirmed-gone",
            Ok(OwningLeaseReading::Untagged) => "unverifiable",
            Ok(_) => "not-confirmed",
            Err(_) => "unreadable",
        }
    }

    /// The evidence recorded on the op: both readings and the outcome, and
    /// for an untagged instance the report that it is unverifiable.
    fn evidence(&self, lease_id: &str, vm_id: &str, teardown: Option<&str>) -> String {
        let reading = |r: &Result<OwningLeaseReading, String>| match r {
            Ok(reading) => serde_json::Value::String(reading.as_evidence()),
            Err(error) => serde_json::json!({ "error": error }),
        };
        let outcome = self.outcome();
        let mut value = serde_json::json!({
            "fence": OWNING_LEASE_FENCE,
            "lease_id": lease_id,
            "vm_id": vm_id,
            "before": reading(&self.before),
            "deleted": self.deleted,
            "after": self.after.as_ref().map(reading),
            "outcome": outcome,
        });
        if outcome == "unverifiable" {
            value["unverifiable"] = serde_json::Value::String(format!(
                "the instance listed under {vm_id} carries no owning-lease tag: it can be \
                 neither confirmed as lease {lease_id}'s instance nor told apart from a \
                 newcomer; it is not terminated, and the stale instance is not counted \
                 absent while it is there"
            ));
        }
        if let Some(error) = &self.delete_error {
            value["delete_error"] = serde_json::Value::String(error.clone());
        }
        if let Some(teardown) = teardown {
            // `teardown` is `aws_teardown_result`'s `{"teardown": {..}}`;
            // its inner report sits beside the readings, not nested twice.
            value["teardown"] = match serde_json::from_str::<serde_json::Value>(teardown) {
                Ok(mut parsed) => {
                    parsed.get_mut("teardown").map(serde_json::Value::take).unwrap_or(parsed)
                }
                Err(_) => serde_json::Value::String(teardown.to_string()),
            };
        }
        value.to_string()
    }
}

/// The owning-lease fence's delete of `vm_id` (Task-Resource-Management
/// §8.3): read the tag immediately before the delete, delete only the stale
/// instance (the one carrying `lease_id`'s tag), and read it again right
/// after. Blocking: it calls the provider.
///
/// A substrate that deletes by name with no precondition (GCE, Incus) can
/// give the name to another instance between the reading and the delete;
/// that window is accepted by the operator's decision of 2026-12-09, and the
/// two readings recorded with the outcome are its evidence.
fn fenced_delete_blocking(
    adapter: &Arc<dyn CloudOrchestrator>,
    lease_id: &str,
    session_id: Option<&str>,
    vm_id: &str,
) -> FencedDelete {
    let before = read_owning_lease(adapter.as_ref(), vm_id, lease_id).map_err(|e| e.to_string());
    if before != Ok(OwningLeaseReading::Stale) {
        return FencedDelete {
            before,
            deleted: false,
            after: None,
            delete_error: None,
        };
    }
    // The same delete as a teardown's: the run's ledger teardown on an AWS
    // adapter that mints sessions, a forced delete of the id otherwise.
    let deleted =
        aws_run_teardown(adapter.as_ref(), lease_id, session_id, vm_id).and_then(|aws_launch| {
            match aws_launch {
                Some(aws) => Ok(Some(aws)),
                None => match adapter.delete_vm(&vm_id.to_string(), true) {
                    Ok(()) | Err(VmError::NotFound(_)) => Ok(None),
                    Err(e) => Err(e),
                },
            }
        });
    match deleted {
        Ok(aws_launch) => {
            let reader: &dyn CloudOrchestrator = match &aws_launch {
                Some(aws) => aws,
                None => adapter.as_ref(),
            };
            let after = read_owning_lease(reader, vm_id, lease_id).map_err(|e| e.to_string());
            FencedDelete {
                before,
                deleted: true,
                after: Some(after),
                delete_error: None,
            }
        }
        Err(error) => FencedDelete {
            before,
            deleted: false,
            after: None,
            delete_error: Some(error.to_string()),
        },
    }
}

/// [`process_delete`] for a `delete` op that is a substrate fence
/// ([`OWNING_LEASE_FENCE`]). The lease is marked terminated and the op
/// succeeds once the stale instance is confirmed gone (no instance under the
/// id carries the lease's tag, and none is untagged). Otherwise the op is
/// retried, recording the attempt's evidence: an untagged instance under the
/// id is reported there as unverifiable (Task-Resource-Management §8.3,
/// "Untagged instance"), and the replacement stays blocked (§8.6) because
/// the confirmation does not come.
async fn process_fenced_delete(
    pool: &AnyPool,
    adapter: Arc<dyn CloudOrchestrator>,
    op: &ClaimedOp,
    lease_id: &str,
    vm_id: &str,
    session_id: Option<String>,
    worker_node: &str,
) {
    let ops = OperationsStore::new(pool);
    let store = LeaseStore::new(pool);
    let fenced = {
        let (adapter, lease_id, vm_id) = (adapter.clone(), lease_id.to_string(), vm_id.to_string());
        let session_id = session_id.clone();
        tokio::task::spawn_blocking(move || {
            fenced_delete_blocking(&adapter, &lease_id, session_id.as_deref(), &vm_id)
        })
        .await
        .unwrap_or_else(|error| FencedDelete {
            before: Err(format!("join: {error}")),
            deleted: false,
            after: None,
            delete_error: None,
        })
    };
    if fenced.outcome() == "confirmed-gone" {
        let _ = store.mark_terminated(lease_id, true).await;
        let teardown = {
            let lease_id = lease_id.to_string();
            tokio::task::spawn_blocking(move || {
                aws_teardown_result(
                    adapter.as_ref(),
                    &lease_id,
                    session_id.as_deref(),
                    &ah_cloud_vm::aws_teardown::TeardownPolicy::default(),
                )
            })
            .await
            .unwrap_or(None)
        };
        let evidence = fenced.evidence(lease_id, vm_id, teardown.as_deref());
        info!(operation_id = %op.operation_id, %evidence, "§8.3: the stale instance is confirmed gone");
        let _ = ops
            .mark_succeeded(
                &op.operation_id,
                Some(vm_id),
                Some(&evidence),
                Some(worker_node),
            )
            .await;
    } else {
        let evidence = fenced.evidence(lease_id, vm_id, None);
        if fenced.outcome() == "unverifiable" {
            // §8.3 "Untagged instance": the report to the operator. No
            // operator-facing channel exists for a fence's unassignable
            // resource yet, so it is this warning and the op's evidence.
            warn!(
                operation_id = %op.operation_id,
                lease_id,
                vm_id,
                %evidence,
                "§8.3: an untagged instance is listed under the stale lease's id; it is \
                 unverifiable, not terminated, and blocks the replacement until an operator \
                 resolves it"
            );
        } else {
            warn!(operation_id = %op.operation_id, %evidence, "§8.3: the stale instance is not confirmed gone");
        }
        let _ = ops
            .requeue_recording(&op.operation_id, 15, Some(&evidence), Some(worker_node))
            .await;
    }
}

/// The run's ledger teardown for a lease's instance (AWC-AREQ5 L1), shared
/// by the operations worker's delete and the daemon launcher's inline
/// teardown ([`crate::agent::cloud_vm_session_launcher::CloudVmSessionLauncher::teardown`]).
///
/// On an AWS adapter that mints sessions the teardown runs under the
/// launch's own session, narrowed to the launch's run (AWC-AREQ2), and reads
/// the run's ledger ([`ah_cloud_vm::aws::AwsEc2Orchestrator::teardown_run`]):
/// every instance and image the run created, the lease's instance `vm_id`
/// among them, is removed and closed there. A removal that failed stays open
/// in the ledger and fails this call, naming it. The narrowed adapter is
/// returned so the caller confirms the instance's absence through it.
///
/// `Ok(None)` for another substrate and for the legacy chain (an AWS adapter
/// that mints no session names no run and keeps no ledger): nothing was
/// removed, and the caller deletes the instance its own way. An empty
/// `vm_id` (the lease never recorded its instance) still tears the ledger's
/// resources down. Blocking: it calls the provider.
pub(crate) fn aws_run_teardown(
    adapter: &dyn CloudOrchestrator,
    lease_id: &str,
    session_id: Option<&str>,
    vm_id: &str,
) -> Result<Option<ah_cloud_vm::aws::AwsEc2Orchestrator>, VmError> {
    let Some(aws) = adapter.as_aws_ec2() else {
        return Ok(None);
    };
    // A teardown creates nothing, so it names no deadline.
    let Some(launch) = aws_adapter_for_launch(aws, lease_id, session_id, None)? else {
        return Ok(None);
    };
    let known: Vec<String> = if vm_id.is_empty() {
        Vec::new()
    } else {
        vec![vm_id.to_string()]
    };
    let report = launch.teardown_run(&known)?;
    if !report.succeeded() {
        return Err(VmError::OperationFailed(format!(
            "the run's teardown failed: {}",
            report.failed.join("; ")
        )));
    }
    Ok(Some(launch))
}

/// The teardown verification of an AWS session's run
/// ([`ah_cloud_vm::aws::AwsEc2Orchestrator::verify_run_teardown`]). Runs
/// under the launch's own session, narrowed to the run, as the termination
/// does; call it after the instance's termination is recorded, whose result
/// it never changes. `None` for another substrate and for the legacy chain,
/// which names no run. A run whose adapter cannot be built is reported
/// unverified with the error. Blocking: it describes the account and pauses
/// between attempts.
pub(crate) fn aws_teardown_report(
    adapter: &dyn CloudOrchestrator,
    lease_id: &str,
    session_id: Option<&str>,
    policy: &ah_cloud_vm::aws_teardown::TeardownPolicy,
) -> Option<ah_cloud_vm::aws_teardown::TeardownReport> {
    let aws = adapter.as_aws_ec2()?;
    match aws_adapter_for_launch(aws, lease_id, session_id, None) {
        Ok(Some(launch)) => launch.verify_run_teardown(policy),
        Ok(None) => None,
        Err(e) => {
            tracing::error!(run = lease_id, error = %e, "the run's teardown could not be verified");
            Some(ah_cloud_vm::aws_teardown::TeardownReport {
                run: lease_id.to_string(),
                verified: false,
                attempts: 0,
                remaining: Vec::new(),
                errors: vec![e.to_string()],
            })
        }
    }
}

/// [`aws_teardown_report`] as the delete op's result: `{"teardown": {"run",
/// "verified", "attempts", "remaining": [{"kind", "id"}], "errors"}}`.
fn aws_teardown_result(
    adapter: &dyn CloudOrchestrator,
    lease_id: &str,
    session_id: Option<&str>,
    policy: &ah_cloud_vm::aws_teardown::TeardownPolicy,
) -> Option<String> {
    let report = aws_teardown_report(adapter, lease_id, session_id, policy)?;
    Some(serde_json::json!({ "teardown": serde_json::to_value(report).ok()? }).to_string())
}

/// M10: reconstruct the always-on tenant-labeling tags from the isolation
/// posture the launcher recorded on the lease `attributes` JSON. The
/// `attributes` blob has the shape
/// `{"isolation":{"boundary":..,"tenant_label":..,"encrypt_local_disks":..,
/// "egress_policy":..}}`. Returns the tenant/disk-encryption/egress/boundary
/// tag map (empty when the lease carried no isolation attributes — e.g. a
/// non-launcher producer). Reserved owner/lease-id tags are added by
/// [`lease_tags`] on top of these.
fn labeling_tags_from_attributes(attributes: Option<&str>) -> BTreeMap<String, String> {
    use crate::agent::session_isolation::{
        AH_DISK_ENCRYPTION_TAG, AH_EGRESS_POLICY_TAG, AH_ISOLATION_BOUNDARY_TAG, AH_TENANT_TAG,
    };
    let mut tags = BTreeMap::new();
    let Some(raw) = attributes else {
        return tags;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) else {
        return tags;
    };
    let Some(iso) = value.get("isolation") else {
        return tags;
    };
    if let Some(label) = iso.get("tenant_label").and_then(|v| v.as_str()) {
        tags.insert(AH_TENANT_TAG.to_string(), label.to_string());
    }
    if let Some(enc) = iso.get("encrypt_local_disks").and_then(|v| v.as_bool()) {
        tags.insert(
            AH_DISK_ENCRYPTION_TAG.to_string(),
            if enc { "on" } else { "off" }.to_string(),
        );
    }
    if let Some(egress) = iso.get("egress_policy").and_then(|v| v.as_str()) {
        tags.insert(AH_EGRESS_POLICY_TAG.to_string(), egress.to_string());
    }
    if let Some(boundary) = iso.get("boundary").and_then(|v| v.as_str()) {
        tags.insert(AH_ISOLATION_BOUNDARY_TAG.to_string(), boundary.to_string());
    }
    tags
}

/// How long a plain base instance may take to get an address and accept the
/// pinned SSH connection. The create's claim on its op is renewed while it
/// runs ([`process_op_renewing_claim`]), so this bound is not tied to the
/// claim's TTL.
const PLAIN_BASE_REACHABLE_WITHIN: Duration = Duration::from_secs(240);

/// The variable that moves a plain base instance's SSH port off 22. Only a
/// local test sets it, where a VM standing in for the instance has its port
/// 22 forwarded to a loopback port; it is the counterpart of `AWS_EC2_ENDPOINT`
/// for the recording endpoint.
pub const PLAIN_BASE_SSH_PORT_ENV: &str = "AH_AWS_PLAIN_BASE_SSH_PORT";

/// The plain base instance's SSH port: 22, unless [`PLAIN_BASE_SSH_PORT_ENV`]
/// names another.
fn plain_base_ssh_port() -> u16 {
    std::env::var(PLAIN_BASE_SSH_PORT_ENV)
        .ok()
        .and_then(|port| port.trim().parse().ok())
        .filter(|port| *port != 0)
        .unwrap_or(22)
}

/// The shared AWS adapter narrowed to one launch
/// ([`ah_cloud_vm::aws::AwsEc2Orchestrator::for_launch`]): the run id is the
/// launch's instance lease id, stable across a retried create, and the STS
/// session is named after the session the lease records
/// (`specs/Cloud-VM-AWS-Account-Contract.md`, "The minted session").
/// `None` when the adapter mints no session (the legacy credential chain):
/// the shared adapter is then used as it is. Either way the launch's log
/// names the resolved credential source, `legacy-ambient (not
/// contract-conformant)` for a host with no `[cloud.aws.credential]` table
/// and no vault credential.
///
/// `session_deadline` is the session's **lifetime** deadline (the REST
/// launch sets it to the launch plus the deployment's maximum session
/// lifetime, 24 hours by default, already clamped to `limits.max_deadline`
/// for an adapter that mints sessions; the lease records it as
/// `expires_at`). It is not a deadline a caller requested, so it is never
/// refused, and the clamp here is a defence in depth: what the
/// launch creates carries the earlier of it and now plus
/// `limits.max_deadline` in its `ah:deadline` tag (AWC-AREQ4, AWC-AREQ5 L5),
/// and the launch log names a clamp with both values
/// ([`ah_cloud_vm::aws::AwsEc2Orchestrator::with_session_deadline`]). A
/// launch with none takes now plus `limits.max_deadline`, also logged. No
/// caller requests an explicit deadline today; one would go through
/// [`ah_cloud_vm::aws::AwsEc2Orchestrator::with_deadline`], which refuses a
/// deadline over the cap. The legacy chain tags nothing and checks no cap.
pub(crate) fn aws_adapter_for_launch(
    aws: &ah_cloud_vm::aws::AwsEc2Orchestrator,
    lease_id: &str,
    session_id: Option<&str>,
    session_deadline: Option<chrono::DateTime<chrono::Utc>>,
) -> Result<Option<ah_cloud_vm::aws::AwsEc2Orchestrator>, VmError> {
    aws.log_credential_source(Some(lease_id));
    if !aws.mints_sessions() {
        return Ok(None);
    }
    let context = ah_cloud_vm::aws_session::AwsSessionContext::for_launch(lease_id, session_id)
        .map_err(|e| VmError::OperationFailed(format!("aws launch context: {e}")))?;
    let launch = aws.for_launch(context)?;
    Ok(Some(match session_deadline {
        Some(deadline) => launch.with_session_deadline(deadline),
        None => launch,
    }))
}

/// The lease's `expires_at` (RFC 3339, as `ah_local_db` writes it) as the
/// session's lifetime deadline. A value that does not parse fails the create
/// rather than launching an instance without its deadline.
fn parse_launch_deadline(
    expires_at: Option<&str>,
) -> Result<Option<chrono::DateTime<chrono::Utc>>, VmError> {
    expires_at
        .map(|value| {
            chrono::DateTime::parse_from_rfc3339(value)
                .map(|at| at.with_timezone(&chrono::Utc))
                .map_err(|e| {
                    VmError::OperationFailed(format!(
                        "the lease's deadline `{value}` is not RFC 3339: {e}"
                    ))
                })
        })
        .transpose()
}

/// Create an AWS session's instance (CVA-AREQ3; `specs/Cloud-VM-Adapters.md`
/// § "Running a session on a plain base instance"): the session image when
/// the lookup of `opts.image` finds it (an explicit `ami-…` is found with no
/// request), else the plain base image turned into a session guest that
/// enrolls with `payload`, with no starting-point bundle (a launch through
/// this worker names none). A failed lookup, or a reference that is no
/// session image reference, fails the create and launches nothing.
fn create_aws_session(
    aws: &ah_cloud_vm::aws::AwsEc2Orchestrator,
    region: Option<&str>,
    lease_id: &str,
    opts: VmCreateOptions<'_>,
    payload: &BootstrapPayload,
    tags: &BTreeMap<String, String>,
    token: &str,
) -> Result<String, VmError> {
    use ah_named_starting_points::aws_delivery::{
        AwsSessionRequest, AwsSessionStart, PlainSessionOptions, start_aws_session,
    };
    // The doctor's launch gate (AWC-AREQ6), before the image lookup below
    // makes the launch's first EC2 call.
    aws.check_launch_gate()?;
    let launch = ah_cloud_vm::aws::AwsLaunchOptions::default();
    // The launch's keys and pin live here while the instance is provisioned,
    // and are removed when it is handed over or fails.
    let work_dir = crate::sandbox_jobs::daemon_sandbox_state_dir()
        .join("aws-plain-base")
        .join(lease_id);
    let started = start_aws_session(
        aws,
        &AwsSessionRequest {
            region: region.unwrap_or("default"),
            vm: opts,
            bootstrap: payload,
            tags,
            idempotency_token: Some(token),
            launch: &launch,
        },
        &PlainSessionOptions {
            bundle: None,
            work_dir: &work_dir,
            ssh_port: plain_base_ssh_port(),
            reachable_within: PLAIN_BASE_REACHABLE_WITHIN,
            provisioning_staging:
                ah_named_starting_points::session_guest::DEFAULT_PROVISIONING_STAGING,
            bundle_staging: ah_named_starting_points::delivery::DEFAULT_TARGET_STAGING,
        },
    );
    // The directory is the launch's alone; what it held is already removed.
    let _ = std::fs::remove_dir(&work_dir);
    match started {
        Ok(start) => {
            if let AwsSessionStart::PlainBase {
                lookup_reason,
                session,
            } = &start
            {
                info!(
                    lease_id = %lease_id,
                    instance_id = %session.instance_id,
                    image_id = %session.image_id,
                    reason = %lookup_reason,
                    "CVA-AREQ3: no session image in the account and region; the session runs on the plain base image"
                );
            }
            Ok(start.instance_id().to_string())
        }
        Err(ah_named_starting_points::aws_delivery::AwsDeliveryError::Launcher(e)) => Err(e),
        Err(e) => Err(VmError::OperationFailed(e.to_string())),
    }
}

/// The substrate resource name of `lease`'s VM: the launch's VM name the
/// cloud launcher records on the lease attributes
/// ([`crate::agent::cloud_vm_session_launcher::VM_NAME_ATTRIBUTE`]); for a
/// lease recorded before that attribute existed, its `session_id`, which the
/// launcher then set to the VM name; and the lease id when neither is known.
pub(crate) fn vm_name_for_lease(lease: &ah_local_db::InstanceLease) -> String {
    lease
        .attributes
        .as_deref()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
        .and_then(|value| {
            value
                .get(crate::agent::cloud_vm_session_launcher::VM_NAME_ATTRIBUTE)
                .and_then(|name| name.as_str())
                .filter(|name| !name.is_empty())
                .map(str::to_string)
        })
        .or_else(|| lease.session_id.clone().filter(|id| !id.is_empty()))
        .unwrap_or_else(|| lease.lease_id.clone())
}

/// Recover the optional base-image reference the launcher recorded on the lease
/// `attributes` JSON (`{"base_image": "<ref>", ...}`). Returns `None` when the
/// attributes carry no `base_image` (or are absent/unparseable), in which case
/// the worker falls back to the `"default"` sentinel so the adapter resolves its
/// own base image — never the VM name.
fn base_image_from_attributes(attributes: Option<&str>) -> Option<String> {
    let raw = attributes?;
    let value = serde_json::from_str::<serde_json::Value>(raw).ok()?;
    value
        .get("base_image")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Build the BI1 bootstrap payload the operations worker passes to the adapter
/// create. Mirrors the launcher's payload shape so the in-guest executor can
/// enroll. (The launcher records the real enrollment proof on the lease; here
/// we keep a minimal valid payload so the substrate create has a carrier.)
fn build_bootstrap_payload(vm_name: &str, org_id: &str) -> BootstrapPayload {
    let creator = CreatorCredential {
        ssh_authorized_key: String::new(),
        ssh_from_cidrs: vec![],
        ssh_user: "agent".to_string(),
        purpose: "M4 operations-worker create".to_string(),
    };
    let enrollment = EnrollmentDetails {
        server_url: String::new(),
        fleet_url: None,
        server_spiffe_id: format!("spiffe://ah.local/ah/serve/{vm_name}"),
        server_tls_pin_sha256: String::new(),
        method: EnrollmentMethod::JwtToken,
        token: None,
        token_jti: None,
        token_expires_at: None,
        iid_attestor: None,
        feature_set_hint: vec![],
    };
    BootstrapPayload::new(vm_name, org_id, "ah-local-default", creator, enrollment)
}

/// Spawn the periodic operations worker loop. Any replica may run one; the
/// claim is leaderless. Returns immediately; the loop runs until the process
/// exits.
pub fn spawn_operations_worker(
    pool: AnyPool,
    orchestrators: BTreeMap<String, Arc<dyn CloudOrchestrator>>,
    worker_node: String,
    deployment_id: String,
    interval: Duration,
    budget: Option<Arc<ConnectionBudget>>,
) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // Creates started by one pass run on through the next ones, holding
        // these slots.
        let slots = CreateSlots::default();
        loop {
            ticker.tick().await;
            let n = drain_once_concurrent(
                &pool,
                &orchestrators,
                &worker_node,
                &deployment_id,
                budget.clone(),
                &slots,
            )
            .await;
            if n > 0 {
                info!(processed = n, "M4: operations worker drained a batch");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    //! Mocks: `aws_adapter_for_launch_names_and_narrows_the_session_by_the_lease`
    //! answers STS and EC2 from `ah_cloud_vm::mock_http` endpoints, because
    //! AWS has no local mode for either (AWC-AREQ10); the endpoints only
    //! record and answer, and the adapter, the minter and the session policy
    //! are the production code. The STS signing and the session's narrowing
    //! are verified against stricter recording endpoints in
    //! `crates/ah-cloud-vm/tests/aws_awp1_resolver.rs`.

    use super::{
        Arc, BTreeMap, CloudOrchestrator, CreateOutcome, PreparedCreate, aws_adapter_for_launch,
        aws_teardown_result, build_bootstrap_payload, parse_launch_deadline, vm_name_for_lease,
    };
    use ah_local_db::{DesiredState, InstanceLease, LeaseKind, LeaseState};

    fn lease(session_id: Option<&str>, attributes: Option<&str>) -> InstanceLease {
        InstanceLease {
            lease_id: "lease-jti".to_string(),
            org_id: "tenant-1".to_string(),
            session_id: session_id.map(str::to_string),
            session_group_id: None,
            orchestrator: "aws-ec2".to_string(),
            lease_kind: LeaseKind::SessionInstance,
            state: LeaseState::Creating,
            desired: DesiredState::Running,
            cloud_resource_uri: None,
            vm_id: None,
            executor_id: None,
            region: None,
            team_id: None,
            shard_id: None,
            last_seen_at: None,
            attributes: attributes.map(str::to_string),
            created_at: "2026-10-29T00:00:00.000Z".to_string(),
            updated_at: "2026-10-29T00:00:00.000Z".to_string(),
            expires_at: None,
        }
    }

    /// K2b: a lease names its session, and the VM's resource name comes from
    /// `attributes.vm_name`. A lease recorded before K2b put the VM name in
    /// `session_id`, and it still creates the VM under that name; a lease
    /// with neither falls back to its id.
    #[test]
    fn a_create_names_the_vm_by_its_attribute_then_its_legacy_session_id() {
        assert_eq!(
            vm_name_for_lease(&lease(
                Some("vm-session-the-vm-jti"),
                Some(r#"{"vm_name":"the-vm","isolation":"x"}"#)
            )),
            "the-vm"
        );
        assert_eq!(
            vm_name_for_lease(&lease(Some("legacy-vm-name"), Some(r#"{"isolation":"x"}"#))),
            "legacy-vm-name"
        );
        assert_eq!(vm_name_for_lease(&lease(None, None)), "lease-jti");
        assert_eq!(
            vm_name_for_lease(&lease(None, Some(r#"{"vm_name":""}"#))),
            "lease-jti",
            "an empty name is no name"
        );
    }

    /// A create task's claim renewal takes a permit of the operations
    /// worker's share when one is free, and when the share stays taken (a
    /// drain pass holding it) it draws on the emergency reserve after the
    /// wait instead of waiting until the claim expires. With the reserve
    /// exhausted too, it reports that rather than blocking.
    #[tokio::test]
    async fn a_claim_renewal_draws_on_the_emergency_reserve_when_the_share_stays_taken() {
        use super::{RenewalPermit, renewal_permit};
        use ah_local_db::{ConnectionBudget, Workload};
        use std::time::Duration;

        let budget = ConnectionBudget::with_defaults(10);
        let wait = Duration::from_millis(50);
        assert!(matches!(
            renewal_permit(&budget, wait).await,
            Ok(RenewalPermit::Share(_))
        ));

        // Take the whole share, as a running drain pass does.
        let mut held = Vec::new();
        while let Some(permit) = budget.try_acquire(Workload::OperationsWorker) {
            held.push(permit);
        }
        assert!(!held.is_empty(), "the share has at least one slot");
        let started = std::time::Instant::now();
        let mut reserve = Vec::new();
        loop {
            match renewal_permit(&budget, wait).await {
                Ok(RenewalPermit::Emergency(permit)) => reserve.push(permit),
                Ok(RenewalPermit::Share(_)) => panic!("the share is taken"),
                Err(why) => {
                    assert!(why.contains("emergency reserve"), "{why}");
                    break;
                }
            }
            assert!(reserve.len() <= 10, "the reserve is bounded");
        }
        assert!(!reserve.is_empty(), "the renewal drew on the reserve");
        assert!(started.elapsed() >= wait, "it waited for the share first");

        // A slot of the share freed meanwhile is taken again first.
        drop(held.pop());
        assert!(matches!(
            renewal_permit(&budget, wait).await,
            Ok(RenewalPermit::Share(_))
        ));
    }

    /// The operations worker narrows the daemon's shared AWS adapter to each
    /// launch: the STS session is named after the lease's session and its
    /// policy narrows to the lease id as the run, while an adapter on the
    /// legacy chain is used as it is. A lease with no session names the
    /// session after the lease.
    #[test]
    fn aws_adapter_for_launch_names_and_narrows_the_session_by_the_lease() {
        use ah_cloud_vm::aws::{AwsEc2Config, AwsEc2Orchestrator, AwsEnvironment};
        use ah_cloud_vm::aws_session::{
            AwsCredentialConfig, AwsCredentialSource, CredentialSelection, WebIdentityConfig,
        };
        use ah_cloud_vm::mock_http::{CannedResponse, Method, MockServer};
        use ah_vm::VmOrchestrator;

        let temp = tempfile::TempDir::new().unwrap();
        let token_file = temp.path().join("oidc-token");
        std::fs::write(&token_file, "worker-oidc-token").unwrap();
        let sts = MockServer::start();
        sts.route(Method::Post, "/", |req| {
            let n = req.body.len();
            CannedResponse::ok_xml(format!(
                "<AssumeRoleWithWebIdentityResponse><AssumeRoleWithWebIdentityResult>\
                 <Credentials><AccessKeyId>ASIAWORKER{n:010}</AccessKeyId>\
                 <SecretAccessKey>worker-session-secret</SecretAccessKey>\
                 <SessionToken>worker-session-token</SessionToken>\
                 <Expiration>{}</Expiration></Credentials>\
                 </AssumeRoleWithWebIdentityResult></AssumeRoleWithWebIdentityResponse>",
                (chrono::Utc::now() + chrono::Duration::hours(1))
                    .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
            ))
        });
        let ec2 = MockServer::start();
        ec2.route(Method::Post, "/", |_| {
            CannedResponse::ok_xml(
                "<DescribeInstancesResponse><reservationSet/></DescribeInstancesResponse>",
            )
        });
        let shared = AwsEc2Orchestrator::from_session_credentials(
            AwsEnvironment {
                endpoint_sts: Some(sts.base_url.clone()),
                region: Some("us-east-1".to_string()),
                ..AwsEnvironment::default()
            },
            AwsEc2Config {
                endpoint_override: Some(ec2.base_url.clone()),
                credential: AwsCredentialConfig {
                    selection: CredentialSelection::Session(AwsCredentialSource::WebIdentity),
                    role_arn: Some("arn:aws:iam::123456789012:role/ah-provisioner".to_string()),
                    web_identity: WebIdentityConfig {
                        token_file: Some(token_file),
                        role_arn: None,
                    },
                    ..AwsCredentialConfig::default()
                },
                ledger_dir: Some(temp.path().join("ledger")),
                ..AwsEc2Config::default()
            },
            None,
        )
        .expect("the shared adapter");
        // The launch log names the configured source.
        assert_eq!(
            shared.credential_source().map(|s| s.label()),
            Some("web-identity")
        );

        for (lease_id, session_id, name) in [
            ("lease-jti-one", Some("vm-session-one"), "ah-vm-session-one"),
            ("lease-jti-two", None, "ah-lease-jti-two"),
        ] {
            let before = sts.captured().len();
            let launch = aws_adapter_for_launch(&shared, lease_id, session_id, None)
                .expect("the launch context is valid")
                .expect("a minting adapter is narrowed to the launch");
            let probe = launch.get_vm(&"i-0worker".to_string());
            assert!(
                !probe.as_ref().is_err_and(|e| e.to_string().contains("aws creds")),
                "{probe:?}"
            );
            let captured = sts.captured();
            assert_eq!(captured.len(), before + 1, "one session for this launch");
            let form: std::collections::BTreeMap<String, String> =
                url::form_urlencoded::parse(&captured[before].body).into_owned().collect();
            assert_eq!(form.get("RoleSessionName").map(String::as_str), Some(name));
            let policy: serde_json::Value =
                serde_json::from_str(form.get("Policy").expect("a session policy")).unwrap();
            assert_eq!(
                policy["Statement"][0]["Condition"]["StringEquals"]["aws:RequestTag/ah:run"],
                lease_id,
                "narrowed to the lease's run"
            );
        }

        // An adapter that mints no session (fixed credentials, as the legacy
        // chain's) has nothing to narrow, and is used as it is.
        let legacy = AwsEc2Orchestrator::new(
            ah_cloud_vm::aws::AwsCredentials {
                access_key_id: "AKIAWORKERLEGACY0001".to_string(),
                secret_access_key: "worker-legacy-secret".to_string(),
                session_token: None,
                region: "us-east-1".to_string(),
                expiration: None,
            },
            AwsEc2Config::default(),
        )
        .unwrap();
        assert!(!legacy.mints_sessions());
        assert!(aws_adapter_for_launch(&legacy, "lease-jti-one", None, None).unwrap().is_none());

        // The requested deadline: within `limits.max_deadline` it is kept for
        // the launch's tags. It is a session lifetime, not a requested
        // deadline, so beyond the cap it is clamped, never refused, and
        // building the launch's adapter makes no STS or EC2 call either way.
        let within = chrono::Utc::now() + chrono::Duration::hours(1);
        let launch = aws_adapter_for_launch(&shared, "lease-jti-three", None, Some(within))
            .unwrap()
            .unwrap();
        assert_eq!(launch.session_deadline(), Some(within));
        assert_eq!(
            launch.deadline(),
            None,
            "a session lifetime is not a request"
        );
        let (sts_before, ec2_before) = (sts.captured().len(), ec2.captured().len());
        let beyond = chrono::Utc::now() + chrono::Duration::hours(5);
        let clamped = aws_adapter_for_launch(&shared, "lease-jti-four", None, Some(beyond))
            .expect("a lifetime beyond the four-hour cap is clamped, not refused")
            .expect("a minting adapter is narrowed to the launch");
        assert_eq!(clamped.session_deadline(), Some(beyond));
        assert_eq!(
            (sts.captured().len(), ec2.captured().len()),
            (sts_before, ec2_before)
        );
        assert!(parse_launch_deadline(Some("not a time")).is_err());
        assert_eq!(
            parse_launch_deadline(Some("2026-12-03T10:00:00.000Z")).unwrap(),
            Some("2026-12-03T10:00:00Z".parse().unwrap())
        );
    }

    /// Captures what `tracing` writes, process-wide: the worker's create runs
    /// on a blocking-pool thread, so a thread-local subscriber would miss it.
    #[derive(Clone, Default)]
    struct Capture(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for Capture {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Capture {
        type Writer = Capture;
        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    impl Capture {
        fn text(&self) -> String {
            String::from_utf8_lossy(&self.0.lock().unwrap()).to_string()
        }
    }

    /// The defect the 2026-12-03 review found: the REST launch always sets
    /// the session's lifetime deadline (its launch plus the maximum session
    /// lifetime, 24 hours by default), the lease records it, and the worker
    /// passed it to the AWS adapter as a requested deadline, which the
    /// four-hour cap refused, so every conformant AWS launch failed on the
    /// default configuration. Through the worker's real create
    /// (`PreparedCreate::run`, `create_aws_session`, the session image path)
    /// with a lease that carries now plus 24 hours, the launch proceeds and
    /// every resource of its `RunInstances` carries `ah:deadline` = the
    /// request time plus `limits.max_deadline`, and the log names the clamp
    /// with both values. Negative control: a one-hour lifetime is used as it
    /// is, with no clamp logged.
    ///
    /// Mocks: STS and EC2 are recording `MockServer`s (AWS has no local
    /// mode); the minted-session adapter, the worker's create and the tagging
    /// are the production code. Falsifying mutation (milestone file): passing
    /// the lifetime to `with_deadline` (the refusing API) turns it red.
    #[tokio::test(flavor = "multi_thread")]
    async fn aws_worker_launch_clamps_a_session_lifetime_deadline_to_the_cap() {
        use ah_cloud_vm::aws::{AwsEc2Config, AwsEc2Orchestrator, AwsEnvironment};
        use ah_cloud_vm::aws_session::{
            AwsCredentialConfig, AwsCredentialSource, CredentialSelection, WebIdentityConfig,
        };
        use ah_cloud_vm::mock_http::{CannedResponse, Method, MockServer};

        let capture = Capture::default();
        tracing::subscriber::set_global_default(
            tracing_subscriber::fmt()
                .with_max_level(tracing::Level::INFO)
                .with_ansi(false)
                .with_writer(capture.clone())
                .finish(),
        )
        .expect("nextest runs each test in its own process");

        let temp = tempfile::TempDir::new().unwrap();
        let token_file = temp.path().join("oidc-token");
        std::fs::write(&token_file, "worker-oidc-token").unwrap();
        let sts = MockServer::start();
        sts.route(Method::Post, "/", |req| {
            let n = req.body.len();
            CannedResponse::ok_xml(format!(
                "<AssumeRoleWithWebIdentityResponse><AssumeRoleWithWebIdentityResult>\
                 <Credentials><AccessKeyId>ASIACLAMP{n:011}</AccessKeyId>\
                 <SecretAccessKey>clamp-session-secret</SecretAccessKey>\
                 <SessionToken>clamp-session-token</SessionToken>\
                 <Expiration>{}</Expiration></Credentials>\
                 </AssumeRoleWithWebIdentityResult></AssumeRoleWithWebIdentityResponse>",
                (chrono::Utc::now() + chrono::Duration::hours(1))
                    .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
            ))
        });
        let ec2 = MockServer::start();
        ec2.route(Method::Post, "/", |req| {
            let body = String::from_utf8_lossy(&req.body);
            // A contract launch describes its image for the root device and
            // creates its run's security group first (AWP2).
            if body.contains("Action=DescribeImages") {
                CannedResponse::ok_xml(
                    "<DescribeImagesResponse><imagesSet><item><imageId>ami-0clamp</imageId>\
                     <rootDeviceName>/dev/xvda</rootDeviceName></item></imagesSet>\
                     </DescribeImagesResponse>",
                )
            } else if body.contains("Action=CreateSecurityGroup") {
                CannedResponse::ok_xml(
                    "<CreateSecurityGroupResponse><groupId>sg-0clamped</groupId>\
                     </CreateSecurityGroupResponse>",
                )
            } else if body.contains("Action=RunInstances") {
                CannedResponse::ok_xml(
                    "<RunInstancesResponse><instancesSet><item>\
                     <instanceId>i-0clamped</instanceId>\
                     <instanceState><code>0</code><name>pending</name></instanceState>\
                     </item></instancesSet></RunInstancesResponse>",
                )
            } else if body.contains("Action=DescribeInstanceTypes") {
                // The launch's instance and vCPU limit check
                // (`ah_cloud_vm::aws_limits`): every type has two vCPUs.
                let items: String = url::form_urlencoded::parse(&req.body)
                    .filter(|(k, _)| k.starts_with("InstanceType."))
                    .map(|(_, v)| {
                        format!(
                            "<item><instanceType>{v}</instanceType>\
                             <vCpuInfo><defaultVCpus>2</defaultVCpus></vCpuInfo></item>"
                        )
                    })
                    .collect();
                CannedResponse::ok_xml(format!(
                    "<DescribeInstanceTypesResponse><instanceTypeSet>{items}</instanceTypeSet>\
                     </DescribeInstanceTypesResponse>"
                ))
            } else {
                CannedResponse::ok_xml(
                    "<DescribeInstancesResponse><reservationSet/></DescribeInstancesResponse>",
                )
            }
        });
        // The adapter holds a blocking HTTP client, which owns a runtime of
        // its own: it is built off the async runtime and wrapped as the
        // daemon wraps it, so neither its construction nor its drop happens
        // in an async context.
        let (sts_url, ec2_url) = (sts.base_url.clone(), ec2.base_url.clone());
        let ledger_dir = temp.path().join("ledger");
        let shared: Arc<dyn CloudOrchestrator> = tokio::task::spawn_blocking(move || {
            crate::agent::cloud_vm_session_launcher::async_safe_cloud_orchestrator(
                AwsEc2Orchestrator::from_session_credentials(
                    AwsEnvironment {
                        endpoint_sts: Some(sts_url),
                        region: Some("us-east-1".to_string()),
                        ..AwsEnvironment::default()
                    },
                    AwsEc2Config {
                        endpoint_override: Some(ec2_url),
                        credential: AwsCredentialConfig {
                            selection: CredentialSelection::Session(
                                AwsCredentialSource::WebIdentity,
                            ),
                            role_arn: Some(
                                "arn:aws:iam::123456789012:role/ah-provisioner".to_string(),
                            ),
                            web_identity: WebIdentityConfig {
                                token_file: Some(token_file),
                                role_arn: None,
                            },
                            ..AwsCredentialConfig::default()
                        },
                        ledger_dir: Some(ledger_dir),
                        ..AwsEc2Config::default()
                    },
                    None,
                )
                .expect("the shared adapter"),
            )
        })
        .await
        .expect("build the adapter");

        let cap = chrono::Duration::hours(4);
        let clamp_lines = |text: &str| text.matches("is clamped to the request time").count();
        // One worker create whose lease carries `lifetime` from now, as the
        // REST launch records it; the `ah:deadline` values of its
        // `RunInstances` and the request-time window.
        let create = |lifetime: chrono::Duration, lease: &'static str| {
            let shared = shared.clone();
            let ec2_before = ec2.captured().len();
            async move {
                let expires_at = ah_local_db::unix_to_lease_timestamp(
                    (chrono::Utc::now() + lifetime).timestamp(),
                );
                let before = chrono::Utc::now();
                let outcome = PreparedCreate {
                    lease_id: lease.to_string(),
                    adapter: shared,
                    vm_name: format!("vm-{lease}"),
                    base_image: "ami-0clamp".to_string(),
                    payload: build_bootstrap_payload(&format!("vm-{lease}"), "org-clamp"),
                    tags: BTreeMap::new(),
                    token: format!("token-{lease}"),
                    region: None,
                    session_id: Some(format!("session-{lease}")),
                    deadline: Some(expires_at.clone()),
                }
                .run()
                .await;
                let after = chrono::Utc::now();
                (outcome, expires_at, before, after, ec2_before)
            }
        };
        let deadlines_since = |from: usize| -> Vec<String> {
            ec2.captured()[from..]
                .iter()
                .map(|r| -> BTreeMap<String, String> {
                    url::form_urlencoded::parse(&r.body).into_owned().collect()
                })
                .filter(|f| f.get("Action").map(String::as_str) == Some("RunInstances"))
                .flat_map(|f| {
                    let keys: Vec<String> = f
                        .iter()
                        .filter(|(k, v)| k.ends_with(".Key") && v.as_str() == "ah:deadline")
                        .map(|(k, _)| k.trim_end_matches(".Key").to_string())
                        .collect();
                    keys.into_iter()
                        .map(|k| f.get(&format!("{k}.Value")).cloned().unwrap_or_default())
                        .collect::<Vec<_>>()
                })
                .collect()
        };

        // The REST launch's default: a 24-hour lifetime.
        let (outcome, expires_at, before, after, from) =
            create(chrono::Duration::hours(24), "lease-clamp-24h").await;
        match outcome {
            CreateOutcome::Created(id) => assert_eq!(id, "i-0clamped"),
            CreateOutcome::Uncertain(e) | CreateOutcome::Failed(e) => {
                panic!("a 24-hour session lifetime must not fail the launch: {e}")
            }
        }
        let deadlines = deadlines_since(from);
        // Vacuity guard: the endpoint recorded one RunInstances tagging its
        // instance, volume and network interface.
        assert_eq!(deadlines.len(), 3, "{deadlines:?}");
        assert!(
            deadlines.iter().all(|d| d == &deadlines[0]),
            "{deadlines:?}"
        );
        let tagged: chrono::DateTime<chrono::Utc> = deadlines[0].parse().unwrap();
        let low: chrono::DateTime<chrono::Utc> =
            (before + cap).format("%Y-%m-%dT%H:%M:%SZ").to_string().parse().unwrap();
        assert!(
            low <= tagged && tagged <= after + cap,
            "{tagged} is the request time plus the cap, not the lifetime {expires_at}"
        );
        let log = capture.text();
        assert_eq!(clamp_lines(&log), 1, "the clamp is logged: {log}");
        let lifetime: chrono::DateTime<chrono::Utc> =
            chrono::DateTime::parse_from_rfc3339(&expires_at).unwrap().into();
        assert!(
            log.contains(&lifetime.format("%Y-%m-%dT%H:%M:%SZ").to_string())
                && log.contains(&deadlines[0]),
            "the clamp names both values: {log}"
        );

        // Negative control: a lifetime under the cap is the deadline as it is.
        let (outcome, expires_at, _, _, from) =
            create(chrono::Duration::hours(1), "lease-clamp-1h").await;
        assert!(matches!(outcome, CreateOutcome::Created(_)));
        let deadlines = deadlines_since(from);
        assert_eq!(deadlines.len(), 3, "{deadlines:?}");
        let lifetime: chrono::DateTime<chrono::Utc> =
            chrono::DateTime::parse_from_rfc3339(&expires_at).unwrap().into();
        let expected = lifetime.format("%Y-%m-%dT%H:%M:%SZ").to_string();
        assert!(
            deadlines.iter().all(|d| d == &expected),
            "{deadlines:?} vs {expected}"
        );
        assert_eq!(
            clamp_lines(&capture.text()),
            1,
            "no clamp for a lifetime under the cap"
        );
    }

    /// AWP2 teardown verification: the delete op's result (the session's end
    /// status) carries the run's verification. Through the worker's own
    /// helper over a minted-session adapter against a recording EC2 whose
    /// `DescribeVolumes` by the run tag returns a volume, the result names it
    /// unverified; with nothing remaining it is verified. Negative control:
    /// a legacy adapter (no run) gives no result. Vacuity guard: the
    /// describes the endpoint recorded are filtered by the lease's run tag.
    ///
    /// Mocks: STS and EC2 are recording `MockServer`s (AWS has no local
    /// mode); the adapter, the narrowing and the verification are the
    /// production code (their own tests are in
    /// `crates/ah-cloud-vm/tests/aws_awp2_teardown.rs`).
    #[tokio::test(flavor = "multi_thread")]
    async fn aws_delete_result_carries_the_run_teardown_verification() {
        use ah_cloud_vm::aws::{AwsCredentials, AwsEc2Config, AwsEc2Orchestrator, AwsEnvironment};
        use ah_cloud_vm::aws_session::{
            AwsCredentialConfig, AwsCredentialSource, CredentialSelection, WebIdentityConfig,
        };
        use ah_cloud_vm::aws_teardown::TeardownPolicy;
        use ah_cloud_vm::mock_http::{CannedResponse, Method, MockServer};
        use std::sync::atomic::{AtomicBool, Ordering};

        let temp = tempfile::TempDir::new().unwrap();
        let token_file = temp.path().join("oidc-token");
        std::fs::write(&token_file, "worker-oidc-token").unwrap();
        let sts = MockServer::start();
        sts.route(Method::Post, "/", |_| {
            CannedResponse::ok_xml(format!(
                "<AssumeRoleWithWebIdentityResponse><AssumeRoleWithWebIdentityResult>\
                 <Credentials><AccessKeyId>ASIATEARDOWN0000001</AccessKeyId>\
                 <SecretAccessKey>teardown-secret</SecretAccessKey>\
                 <SessionToken>teardown-token</SessionToken>\
                 <Expiration>{}</Expiration></Credentials>\
                 </AssumeRoleWithWebIdentityResult></AssumeRoleWithWebIdentityResponse>",
                (chrono::Utc::now() + chrono::Duration::hours(1))
                    .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
            ))
        });
        let leaking = Arc::new(AtomicBool::new(true));
        let ec2 = MockServer::start();
        let leak = leaking.clone();
        ec2.route(Method::Post, "/", move |req| {
            let body = String::from_utf8_lossy(&req.body);
            if body.contains("Action=DescribeVolumes") && leak.load(Ordering::SeqCst) {
                CannedResponse::ok_xml(
                    "<DescribeVolumesResponse><volumeSet><item><volumeId>vol-0kept</volumeId>\
                     </item></volumeSet></DescribeVolumesResponse>",
                )
            } else {
                CannedResponse::ok_xml("<Response/>")
            }
        });
        let (sts_url, ec2_url) = (sts.base_url.clone(), ec2.base_url.clone());
        let ledger_dir = temp.path().join("ledger");
        let policy = TeardownPolicy {
            attempts: 2,
            first_backoff: std::time::Duration::from_millis(5),
            max_backoff: std::time::Duration::from_millis(5),
        };
        let results = tokio::task::spawn_blocking(move || {
            let shared = AwsEc2Orchestrator::from_session_credentials(
                AwsEnvironment {
                    endpoint_sts: Some(sts_url),
                    region: Some("us-east-1".to_string()),
                    ..AwsEnvironment::default()
                },
                AwsEc2Config {
                    endpoint_override: Some(ec2_url.clone()),
                    credential: AwsCredentialConfig {
                        selection: CredentialSelection::Session(AwsCredentialSource::WebIdentity),
                        role_arn: Some("arn:aws:iam::123456789012:role/ah-provisioner".to_string()),
                        web_identity: WebIdentityConfig {
                            token_file: Some(token_file),
                            role_arn: None,
                        },
                        ..AwsCredentialConfig::default()
                    },
                    // The verification closes what it deletes in the run's
                    // ledger: in the test's directory, not the user's state.
                    ledger_dir: Some(ledger_dir),
                    ..AwsEc2Config::default()
                },
                None,
            )
            .expect("the shared adapter");
            let leaked = aws_teardown_result(&shared, "lease-td", Some("sess-td"), &policy);
            leaking.store(false, Ordering::SeqCst);
            let clean = aws_teardown_result(&shared, "lease-td", Some("sess-td"), &policy);
            let legacy = AwsEc2Orchestrator::new(
                AwsCredentials {
                    access_key_id: "AKIALEGACY0000000001".to_string(),
                    secret_access_key: "legacy-secret".to_string(),
                    session_token: None,
                    region: "us-east-1".to_string(),
                    expiration: None,
                },
                AwsEc2Config {
                    endpoint_override: Some(ec2_url),
                    ..AwsEc2Config::default()
                },
            )
            .unwrap();
            let none = aws_teardown_result(&legacy, "lease-td", None, &policy);
            (leaked, clean, none)
        })
        .await
        .unwrap();
        let (leaked, clean, none) = results;
        let leaked: serde_json::Value = serde_json::from_str(&leaked.expect("a result")).unwrap();
        assert_eq!(leaked["teardown"]["run"], "lease-td");
        assert_eq!(leaked["teardown"]["verified"], false);
        assert_eq!(leaked["teardown"]["remaining"][0]["kind"], "volume");
        assert_eq!(leaked["teardown"]["remaining"][0]["id"], "vol-0kept");
        let clean: serde_json::Value = serde_json::from_str(&clean.expect("a result")).unwrap();
        assert_eq!(clean["teardown"]["verified"], true, "{clean}");
        assert!(none.is_none(), "the legacy chain names no run");
        let describes: Vec<String> = ec2
            .captured()
            .iter()
            .map(|r| String::from_utf8_lossy(&r.body).to_string())
            .filter(|b| b.contains("Action=Describe"))
            .collect();
        assert!(!describes.is_empty());
        for body in &describes {
            assert!(
                body.contains("Filter.1.Name=tag%3Aah%3Arun")
                    && body.contains("Filter.1.Value.1=lease-td"),
                "{body}"
            );
        }
    }

    /// AWP2 (AWC-AREQ5 L1): the operations worker's delete of an AWS lease
    /// tears the lease's run down from its ledger. The ledger of run
    /// `lease-ledger-ok` holds the lease's instance and an image only the
    /// ledger knows of; the delete terminates the instance, deregisters the
    /// image, closes both in the ledger and completes the op. Negative
    /// control: for run `lease-ledger-refused`, whose image the endpoint
    /// refuses to deregister, the op is not completed (it is requeued) and
    /// the ledger records `teardown-failed` for the image, which stays open.
    /// Vacuity guard: the image ids reach `DeregisterImage` only through the
    /// ledger (the lease names the instance alone).
    ///
    /// Mocks: STS and EC2 are recording `MockServer`s (AWS has no local
    /// mode); the database is the in-memory one, and the worker's drain, the
    /// minted-session adapter, the ledger and the teardown are the
    /// production code.
    #[tokio::test(flavor = "multi_thread")]
    async fn aws_worker_delete_tears_the_run_down_from_its_ledger() {
        use ah_cloud_vm::aws::{AwsEc2Config, AwsEc2Orchestrator, AwsEnvironment};
        use ah_cloud_vm::aws_ledger::{LedgerEvent, LedgerRecord, RunLedger};
        use ah_cloud_vm::aws_session::{
            AwsCredentialConfig, AwsCredentialSource, CredentialSelection, WebIdentityConfig,
        };
        use ah_cloud_vm::mock_http::{CannedResponse, Method, MockServer};
        use ah_local_db::{
            Database, EnqueueOp, IdentityTuple, IntendParams, LeaseStore, OpState, OperationsStore,
            ServerNodeStore, ShardStore, shard_id_for,
        };

        const REFUSED_IMAGE: &str = "ami-0ledgerrefused";
        let temp = tempfile::TempDir::new().unwrap();
        let token_file = temp.path().join("oidc-token");
        std::fs::write(&token_file, "worker-oidc-token").unwrap();
        let sts = MockServer::start();
        sts.route(Method::Post, "/", |req| {
            let n = req.body.len();
            CannedResponse::ok_xml(format!(
                "<AssumeRoleWithWebIdentityResponse><AssumeRoleWithWebIdentityResult>\
                 <Credentials><AccessKeyId>ASIALEDGER{n:010}</AccessKeyId>\
                 <SecretAccessKey>ledger-session-secret</SecretAccessKey>\
                 <SessionToken>ledger-session-token</SessionToken>\
                 <Expiration>{}</Expiration></Credentials>\
                 </AssumeRoleWithWebIdentityResult></AssumeRoleWithWebIdentityResponse>",
                (chrono::Utc::now() + chrono::Duration::hours(1))
                    .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
            ))
        });
        let ec2 = MockServer::start();
        ec2.route(Method::Post, "/", |req| {
            let body = String::from_utf8_lossy(&req.body);
            if body.contains("Action=TerminateInstances") {
                CannedResponse::ok_xml("<TerminateInstancesResponse/>")
            } else if body.contains("Action=DeregisterImage") {
                if body.contains(REFUSED_IMAGE) {
                    CannedResponse::err(503, "the endpoint refuses this image")
                } else {
                    CannedResponse::ok_xml("<DeregisterImageResponse/>")
                }
            } else {
                // Every instance is gone once terminated.
                CannedResponse::ok_xml(
                    "<DescribeInstancesResponse><reservationSet/></DescribeInstancesResponse>",
                )
            }
        });

        // Each run's ledger, as its launch left it: the lease's instance and
        // an image of it.
        let ledger_dir = temp.path().join("ledger");
        let runs = [
            ("lease-ledger-ok", "i-0ledgerok", "ami-0ledgerok"),
            ("lease-ledger-refused", "i-0ledgerrefused", REFUSED_IMAGE),
        ];
        for (run, instance, image) in runs {
            RunLedger::new(&ledger_dir, run)
                .append(&[
                    LedgerRecord::created(
                        run,
                        "sess",
                        "instance",
                        instance,
                        "us-east-1",
                        "RunInstances",
                        None,
                    ),
                    LedgerRecord::created(
                        run,
                        "sess",
                        "image",
                        image,
                        "us-east-1",
                        "CreateImage",
                        Some(instance),
                    ),
                ])
                .unwrap();
        }

        let (sts_url, ec2_url) = (sts.base_url.clone(), ec2.base_url.clone());
        let adapter_ledger_dir = ledger_dir.clone();
        let shared: Arc<dyn CloudOrchestrator> = tokio::task::spawn_blocking(move || {
            crate::agent::cloud_vm_session_launcher::async_safe_cloud_orchestrator(
                AwsEc2Orchestrator::from_session_credentials(
                    AwsEnvironment {
                        endpoint_sts: Some(sts_url),
                        region: Some("us-east-1".to_string()),
                        ..AwsEnvironment::default()
                    },
                    AwsEc2Config {
                        endpoint_override: Some(ec2_url),
                        credential: AwsCredentialConfig {
                            selection: CredentialSelection::Session(
                                AwsCredentialSource::WebIdentity,
                            ),
                            role_arn: Some(
                                "arn:aws:iam::123456789012:role/ah-provisioner".to_string(),
                            ),
                            web_identity: WebIdentityConfig {
                                token_file: Some(token_file),
                                role_arn: None,
                            },
                            ..AwsCredentialConfig::default()
                        },
                        ledger_dir: Some(adapter_ledger_dir),
                        ..AwsEc2Config::default()
                    },
                    None,
                )
                .expect("the shared adapter"),
            )
        })
        .await
        .expect("build the adapter");
        let mut orchestrators: BTreeMap<String, Arc<dyn CloudOrchestrator>> = BTreeMap::new();
        orchestrators.insert("aws-ec2".to_string(), shared);

        let db = Database::open_in_memory().await.expect("in-memory db");
        let pool = db.pool().clone();
        ServerNodeStore::new(&pool).register("node-a", "v1", "internal").await.unwrap();
        let shards = ShardStore::new(&pool);
        let sid = shard_id_for("org-1", "session", "0");
        shards.ensure("default", &sid, "org-1", "0").await.unwrap();
        let epoch = shards.claim("default", &sid, "node-a", 3600).await.unwrap().epoch;
        let store = LeaseStore::new(&pool);
        let ops = OperationsStore::new(&pool);
        for (run, instance, _) in runs {
            store
                .intend(&IntendParams {
                    lease_id: run.to_string(),
                    org_id: "tenant-1".to_string(),
                    team_id: None,
                    orchestrator: "aws-ec2".to_string(),
                    lease_kind: LeaseKind::SessionInstance,
                    session_id: Some(format!("session-{run}")),
                    session_group_id: None,
                    shard_id: Some(sid.clone()),
                    region: None,
                    attributes: None,
                    expires_at: None,
                })
                .await
                .unwrap();
            store.record_substrate_id(run, Some(instance), None).await.unwrap();
            ops.enqueue(&EnqueueOp {
                identity: IdentityTuple::new("default", "org-1", &sid, epoch, format!("op-{run}")),
                lease_id: Some(run.to_string()),
                op_type: "delete".to_string(),
                payload: None,
            })
            .await
            .unwrap();
        }

        super::drain_once(&pool, &orchestrators, "node-a", "deploy-test").await;

        let sent = |action: &str, field: &str| -> Vec<String> {
            ec2.captured()
                .iter()
                .map(|r| -> BTreeMap<String, String> {
                    url::form_urlencoded::parse(&r.body).into_owned().collect()
                })
                .filter(|f| f.get("Action").map(String::as_str) == Some(action))
                .filter_map(|f| f.get(field).cloned())
                .collect()
        };
        let mut terminated = sent("TerminateInstances", "InstanceId.1");
        terminated.sort();
        assert_eq!(terminated, ["i-0ledgerok", "i-0ledgerrefused"]);
        let mut deregistered = sent("DeregisterImage", "ImageId");
        deregistered.sort();
        assert_eq!(
            deregistered,
            ["ami-0ledgerok", REFUSED_IMAGE],
            "the images reach DeregisterImage from the ledger alone"
        );

        // The clean run: completed, and nothing open in its ledger.
        assert_eq!(
            ops.state_of("op-lease-ledger-ok").await.unwrap(),
            Some(OpState::Succeeded)
        );
        let ok = RunLedger::new(&ledger_dir, "lease-ledger-ok").read().unwrap();
        assert!(ok.open().is_empty(), "{ok:#?}");
        assert_eq!(ok.closed().count(), 2, "{ok:#?}");

        // Negative control: the refused image keeps the op from completing
        // and stays open, recorded as a failed teardown.
        assert_ne!(
            ops.state_of("op-lease-ledger-refused").await.unwrap(),
            Some(OpState::Succeeded)
        );
        let refused = RunLedger::new(&ledger_dir, "lease-ledger-refused").read().unwrap();
        let open: Vec<&str> = refused.open().iter().map(|r| r.id.as_str()).collect();
        assert_eq!(open, [REFUSED_IMAGE], "{refused:#?}");
        assert!(
            refused
                .records
                .iter()
                .any(|r| r.event == LedgerEvent::TeardownFailed && r.id == REFUSED_IMAGE),
            "{refused:#?}"
        );
    }
}
