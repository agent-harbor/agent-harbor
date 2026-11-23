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
) -> usize {
    // Hold a per-workload permit for the whole pass: it bounds the operations
    // worker's concurrent claim/process DB connections to its reserved share.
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
        let claimed = match ops.claim_next(worker_node, claim_ttl_secs).await {
            Ok(Some(op)) => op,
            Ok(None) => break,
            Err(e) => {
                warn!(error = %e, "M4: operations worker claim failed");
                break;
            }
        };
        process_op_renewing_claim(
            pool,
            orchestrators,
            &claimed,
            deployment_id,
            worker_node,
            claim_ttl_secs,
        )
        .await;
        processed += 1;
    }
    processed
}

/// [`process_op`] while renewing the op's claim every
/// [`claim_renewal_interval`], so an op that runs longer than its claim (an
/// AWS create on the plain base image waits for the instance and provisions
/// it over SSH, minutes) is never reclaimed and re-run by a peer while this
/// worker still runs it (Durable-Execution-State-and-HA §4). If this worker
/// dies, renewal stops with it and the claim expires as before. If the claim
/// is lost anyway (renewals failed for a whole TTL), the op still runs to its
/// end here: its terminal writes are fenced on the claim and become no-ops.
async fn process_op_renewing_claim(
    pool: &AnyPool,
    orchestrators: &BTreeMap<String, Arc<dyn CloudOrchestrator>>,
    op: &ClaimedOp,
    deployment_id: &str,
    worker_node: &str,
    claim_ttl_secs: i64,
) {
    let renewal = async {
        let ops = OperationsStore::new(pool);
        let mut ticker = tokio::time::interval(claim_renewal_interval(claim_ttl_secs));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // The first tick completes at once; the claim was just taken.
        ticker.tick().await;
        loop {
            ticker.tick().await;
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
    let processing = process_op(pool, orchestrators, op, deployment_id, worker_node);
    tokio::pin!(processing);
    tokio::select! {
        () = &mut processing => {}
        () = renewal => (&mut processing).await,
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
    let ops = OperationsStore::new(pool);
    let shards = ShardStore::new(pool);

    // ---- (1) Shard-epoch fence (§4). Run ONLY while the carried epoch is
    //          still current for this (cell_id, shard_id). A stale-owner op is
    //          failed WITHOUT touching the provider. ----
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
            return;
        }
        Ok(_) => { /* current (or no shard row → unfenced single-node) */ }
        Err(e) => {
            warn!(operation_id = %op.operation_id, error = %e, "M4: shard epoch lookup failed; requeueing op");
            let _ = ops.requeue(&op.operation_id, 5, Some(worker_node)).await;
            return;
        }
    }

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

async fn process_create(
    pool: &AnyPool,
    orchestrators: &BTreeMap<String, Arc<dyn CloudOrchestrator>>,
    op: &ClaimedOp,
    deployment_id: &str,
    worker_node: &str,
) {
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
        return;
    }
    let Some(adapter) = orchestrators.get(&lease.orchestrator).cloned() else {
        warn!(operation_id = %op.operation_id, orchestrator = %lease.orchestrator, "M4: no adapter for orchestrator; requeueing");
        let _ = ops.requeue(&op.operation_id, 30, Some(worker_node)).await;
        return;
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

    let adapter_for_blocking = adapter.clone();
    let token_for_blocking = token.clone();
    let region = lease.region.clone();
    let lease_for_blocking = lease_id.clone();
    let outcome = tokio::task::spawn_blocking(move || {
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
        // AWS decides between the session image and the plain base image by
        // the session image lookup (CVA-AREQ3); every other adapter creates
        // as it always has.
        let created = match adapter_for_blocking.as_aws_ec2() {
            Some(aws) => create_aws_session(
                aws,
                region.as_deref(),
                &lease_for_blocking,
                opts,
                &payload,
                &tags,
                &token_for_blocking,
            ),
            None => adapter_for_blocking.create_vm_with_idempotency(
                &opts,
                &payload,
                &tags,
                &token_for_blocking,
            ),
        };
        match created {
            Ok(vm_id) => CreateOutcome::Created(vm_id),
            // An ambiguous timeout: the provider may have created the resource
            // but we never saw the response. Mark uncertain → reconcile adopts.
            Err(VmError::StateUnknown(msg)) => CreateOutcome::Uncertain(msg),
            Err(e) => CreateOutcome::Failed(e.to_string()),
        }
    })
    .await
    .unwrap_or_else(|e| CreateOutcome::Failed(format!("join: {e}")));

    match outcome {
        CreateOutcome::Created(vm_id) => {
            let _ = store.record_substrate_id(&lease_id, Some(&vm_id), None).await;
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
            let _ = store.mark_failed(&lease_id).await;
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
    let adapter_for_blocking = adapter.clone();
    let vm_for_blocking = vm_id.clone();
    let confirmed = tokio::task::spawn_blocking(move || -> Result<bool, VmError> {
        match adapter_for_blocking.delete_vm(&vm_for_blocking, true) {
            Ok(()) | Err(VmError::NotFound(_)) => {}
            Err(VmError::StateUnknown(m)) => return Err(VmError::StateUnknown(m)),
            Err(e) => return Err(e),
        }
        let listed = adapter_for_blocking.list_vms()?;
        Ok(!listed.iter().any(|v| v.id == vm_for_blocking))
    })
    .await
    .unwrap_or(Ok(false));

    match confirmed {
        Ok(true) => {
            let _ = store.mark_terminated(&lease_id, true).await;
            let _ = ops
                .mark_succeeded(&op.operation_id, Some(&vm_id), None, Some(worker_node))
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
        loop {
            ticker.tick().await;
            let n = drain_once_budgeted(
                &pool,
                &orchestrators,
                &worker_node,
                &deployment_id,
                budget.as_deref(),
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
    use super::vm_name_for_lease;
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
}
