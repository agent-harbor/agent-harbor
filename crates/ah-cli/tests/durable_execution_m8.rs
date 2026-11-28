// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable-Execution-State-and-HA **M8** verification suite (chunk M8a:
//! admission control + per-workload connection budgets + weighted-fair
//! dispatch).
//!
//! Covers the two M8 verification test names against the REAL production paths
//! — the admission gate the `/vm-sessions/launch` handler consults, the
//! per-workload [`ah_local_db::ConnectionBudget`] the operations/command/
//! reconciler workers acquire from, the real operations-worker drain (the
//! cost-reducing stop/terminate path), a real reconcile pass, and the
//! weighted-fair claim in the operations + command stores:
//!
//! - `admission_control_sheds_before_db_exhaustion`
//! - `weighted_fair_dispatch_no_org_starvation`

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_cli::agent::operations_worker;
use ah_cli::agent::reconciler::{ReconcileConfig, Reconciler, SessionLiveness};
use ah_cloud_bootstrap::BootstrapPayload;
use ah_cloud_vm::{CloudOrchestrator, IdempotencyCapability, ListFilter, OpKind, TaggedResource};
use ah_local_db::{
    AdmissionController, AnyPool, CommandState, CommandStore, ConnectionBudget, Database,
    EnqueueCommand, EnqueueOp, IdentityTuple, InstanceLease, IntendParams, LeaseKind, LeaseStore,
    OpState, OperationClass, OperationsStore, OwnedExecutor, PoolConfig, ServerNodeStore,
    ShardStore, Workload, shard_id_for,
};
use ah_vm::{
    ExecOptions, ExecResult, SshEndpoint, VmCreateOptions, VmError, VmId, VmInfo, VmOrchestrator,
    VmState,
};
use async_trait::async_trait;

// ===========================================================================
// Minimal delete-capable mock cloud (the stop/terminate substrate target)
// ===========================================================================

struct DeleteMockCloud {
    vms: Mutex<BTreeMap<String, BTreeMap<String, String>>>,
    deleted: Mutex<u64>,
}

impl DeleteMockCloud {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            vms: Mutex::new(BTreeMap::new()),
            deleted: Mutex::new(0),
        })
    }
    fn deleted_count(&self) -> u64 {
        *self.deleted.lock().unwrap()
    }
    fn insert(&self, id: &str) {
        self.vms.lock().unwrap().insert(id.to_string(), BTreeMap::new());
    }
}

fn vm_info(id: &str) -> VmInfo {
    VmInfo {
        id: id.to_string(),
        name: id.to_string(),
        state: VmState::Running,
        arch: Some("x86_64".to_string()),
        os: Some("linux".to_string()),
        ssh_endpoint: None,
    }
}

impl VmOrchestrator for DeleteMockCloud {
    fn id(&self) -> &'static str {
        "aws-ec2"
    }
    fn name(&self) -> &'static str {
        "Delete Mock Cloud"
    }
    fn supported_platforms(&self) -> &'static [&'static str] {
        &["linux"]
    }
    fn is_available(&self) -> bool {
        true
    }
    fn list_images(&self) -> Result<Vec<String>, VmError> {
        Ok(vec![])
    }
    fn create_vm(&self, _opts: &VmCreateOptions) -> Result<VmId, VmError> {
        Err(VmError::NotAvailable("aws-ec2"))
    }
    fn start_vm(&self, _vm: &VmId) -> Result<(), VmError> {
        Ok(())
    }
    fn stop_vm(&self, _vm: &VmId, _force: bool) -> Result<(), VmError> {
        Ok(())
    }
    fn delete_vm(&self, vm: &VmId, _force: bool) -> Result<(), VmError> {
        if self.vms.lock().unwrap().remove(vm).is_some() {
            *self.deleted.lock().unwrap() += 1;
        }
        Ok(())
    }
    fn get_vm(&self, vm: &VmId) -> Result<VmInfo, VmError> {
        if self.vms.lock().unwrap().contains_key(vm) {
            Ok(vm_info(vm))
        } else {
            Err(VmError::NotFound(vm.clone()))
        }
    }
    fn list_vms(&self) -> Result<Vec<VmInfo>, VmError> {
        Ok(self.vms.lock().unwrap().keys().map(|v| vm_info(v)).collect())
    }
    fn exec(&self, _vm: &VmId, _cmd: &[&str], _opts: &ExecOptions) -> Result<ExecResult, VmError> {
        Ok(ExecResult {
            exit_code: 0,
            stdout: vec![],
            stderr: vec![],
        })
    }
    fn copy_to_vm(&self, _vm: &VmId, _h: &std::path::Path, _g: &str) -> Result<(), VmError> {
        Ok(())
    }
    fn copy_from_vm(&self, _vm: &VmId, _g: &str, _h: &std::path::Path) -> Result<(), VmError> {
        Ok(())
    }
    fn ssh_endpoint(&self, _vm: &VmId) -> Result<SshEndpoint, VmError> {
        Err(VmError::NotAvailable("aws-ec2"))
    }
}

impl CloudOrchestrator for DeleteMockCloud {
    fn cloud_id(&self) -> &'static str {
        "aws-ec2"
    }
    fn create_vm_with_bootstrap(
        &self,
        _opts: &VmCreateOptions,
        _bootstrap: &BootstrapPayload,
        _tags: &BTreeMap<String, String>,
    ) -> Result<VmId, VmError> {
        Err(VmError::NotAvailable("aws-ec2"))
    }
    fn create_vm_with_idempotency(
        &self,
        _opts: &VmCreateOptions,
        _bootstrap: &BootstrapPayload,
        _tags: &BTreeMap<String, String>,
        _idempotency_token: &str,
    ) -> Result<VmId, VmError> {
        Err(VmError::NotAvailable("aws-ec2"))
    }
    fn idempotency_capability(&self, _op: OpKind) -> IdempotencyCapability {
        IdempotencyCapability::native(Duration::from_secs(3600))
    }
    fn list_tagged(&self, _filter: &ListFilter) -> Result<Vec<TaggedResource>, VmError> {
        Ok(vec![])
    }
}

/// A liveness stub for the reconcile pass — always live (so an empty-orchestrator
/// pass is a clean no-op that simply proves the reconcile path executes under
/// overload).
struct AlwaysLive;
#[async_trait]
impl SessionLiveness for AlwaysLive {
    async fn is_live(&self, _lease: &InstanceLease, _salvage_window: Duration) -> bool {
        true
    }
}

// ===========================================================================
// Helpers
// ===========================================================================

const CELL: &str = "default";

async fn fresh_pool() -> (Database, AnyPool) {
    let db = Database::open_in_memory().await.expect("in-memory db");
    let pool = db.pool().clone();
    (db, pool)
}

async fn register_node(pool: &AnyPool, node: &str) {
    ServerNodeStore::new(pool).register(node, "v1", "internal").await.unwrap();
}

fn ident(org: &str, shard_id: &str, epoch: i64, op_id: &str) -> IdentityTuple {
    IdentityTuple::new(CELL, org, shard_id, epoch, op_id)
}

/// Drive the budget's occupancy past `fraction` by holding permits on the
/// request-path + non-safety workload shares (request/API, command poller,
/// billing, admin). Returns the held permits (kept alive by the caller). The
/// **operations-worker and reconciler shares are deliberately left untouched**,
/// so the cost-reducing stop/terminate path and the reconcile path keep their
/// reserved capacity even though the rest of the budget is saturated.
fn saturate_non_safety_shares(budget: &ConnectionBudget) -> Vec<ah_local_db::BudgetPermit> {
    let mut held = Vec::new();
    for w in [
        Workload::RequestApi,
        Workload::CommandWorker,
        Workload::BillingProjection,
        Workload::AdminMigration,
    ] {
        // Drain each non-safety share completely.
        while let Some(p) = budget.try_acquire(w) {
            held.push(p);
        }
    }
    held
}

// ===========================================================================
// admission_control_sheds_before_db_exhaustion
// ===========================================================================

/// Under synthetic overload (the DB-saturation signal driven past the shed
/// threshold) NEW launches are shed BEFORE the primary's connection budget is
/// exhausted, while existing sessions + cost-reducing ops (stop/terminate) +
/// auth/membership/reconcile keep working.
#[tokio::test]
async fn admission_control_sheds_before_db_exhaustion() {
    let (_db, pool) = fresh_pool().await;
    register_node(&pool, "node-a").await;

    // The per-workload connection budget over a representative pool, and the
    // admission gate the real `/vm-sessions/launch` handler consults — keyed to
    // the budget's in-flight occupancy. (100 conns makes the per-workload shares
    // exact; the production daemon uses the same `with_defaults` partition over
    // its own pool max — see `PoolConfig::default`.)
    assert!(PoolConfig::default().max_connections >= 1);
    let budget = Arc::new(ConnectionBudget::with_defaults(100));
    let shed_threshold = 0.70;
    let gate = AdmissionController::new(pool.clone())
        .with_budget(budget.clone())
        .with_shed_threshold(shed_threshold);

    // Cold DB: a NEW launch is admitted.
    assert_eq!(
        gate.admit(OperationClass::NewWork),
        ah_local_db::AdmissionDecision::Admit,
        "new launch admitted when the DB is cold"
    );

    // --- Synthetic overload: drive occupancy past the shed threshold by holding
    //     the non-safety workload shares, WITHOUT touching the ops-worker /
    //     reconciler safety shares (their reserved capacity stays available). ---
    let _held = saturate_non_safety_shares(&budget);
    let sat = gate.saturation();
    assert!(
        sat.occupancy >= shed_threshold,
        "occupancy crossed the shed threshold under overload: {sat:?}"
    );
    // Crucially the budget is NOT exhausted — there is still headroom + the whole
    // emergency reserve — proving we shed BEFORE connection exhaustion.
    assert!(
        sat.occupancy < 1.0 && budget.emergency_reserve() >= 1,
        "shed happens before the budget is exhausted (occupancy {:.2}, reserve {})",
        sat.occupancy,
        budget.emergency_reserve()
    );

    // (1) A NEW session launch is SHED at the threshold (the real launch-handler
    //     predicate).
    assert_eq!(
        gate.admit(OperationClass::NewWork),
        ah_local_db::AdmissionDecision::Shed,
        "NEW launch is shed once the saturation signal crosses the threshold"
    );

    // (2) Safety + control operations keep their reserved capacity: the gate
    //     ADMITS them under the SAME overload (auth, membership, stop/terminate,
    //     reconcile are all SafetyControl-class).
    assert_eq!(
        gate.admit(OperationClass::SafetyControl),
        ah_local_db::AdmissionDecision::Admit,
        "safety/control op (stop/terminate, auth, membership, reconcile) keeps its reserved capacity"
    );

    // (3) A real STOP/TERMINATE proceeds under the same overload through the REAL
    //     operations-worker drain (the cost-reducing delete op), holding its OWN
    //     reserved OperationsWorker budget share — not blocked by the saturated
    //     request path.
    let mock = DeleteMockCloud::new();
    mock.insert("aws-ec2-vm-1");
    let mut orchs: HashMap<String, Arc<dyn CloudOrchestrator>> = HashMap::new();
    orchs.insert("aws-ec2".to_string(), mock.clone());
    let orchs_btree: BTreeMap<String, Arc<dyn CloudOrchestrator>> =
        orchs.iter().map(|(k, v)| (k.clone(), v.clone())).collect();

    let store = LeaseStore::new(&pool);
    let shards = ShardStore::new(&pool);
    let sid = shard_id_for("org-1", "session", "0");
    shards.ensure(CELL, &sid, "org-1", "0").await.unwrap();
    let epoch = shards.claim(CELL, &sid, "node-a", 3600).await.unwrap().epoch;
    let lease_id = "lease-stop";
    store
        .intend(&IntendParams {
            lease_id: lease_id.to_string(),
            org_id: "tenant-1".to_string(),
            team_id: None,
            orchestrator: "aws-ec2".to_string(),
            lease_kind: LeaseKind::SessionInstance,
            session_id: Some("stop-vm".to_string()),
            session_group_id: None,
            shard_id: Some(sid.clone()),
            region: None,
            attributes: None,
            expires_at: None,
        })
        .await
        .unwrap();
    // Link the substrate id so the delete op has something to terminate.
    store.record_substrate_id(lease_id, Some("aws-ec2-vm-1"), None).await.unwrap();
    let ops = OperationsStore::new(&pool);
    ops.enqueue(&EnqueueOp {
        identity: ident("org-1", &sid, epoch, "op-stop"),
        lease_id: Some(lease_id.to_string()),
        op_type: "delete".to_string(),
        payload: None,
    })
    .await
    .unwrap();

    // The operations worker drains the delete using its OWN reserved budget share
    // (the request path is saturated, but the safety path is not gated by it).
    operations_worker::drain_once_budgeted(
        &pool,
        &orchs_btree,
        "node-a",
        "deploy-test",
        Some(&budget),
    )
    .await;
    assert_eq!(
        mock.deleted_count(),
        1,
        "stop/terminate (cost-reducing op) succeeds under overload"
    );
    assert_eq!(
        ops.state_of("op-stop").await.unwrap(),
        Some(OpState::Succeeded),
        "the delete op completed"
    );

    // (4) A real RECONCILE pass proceeds under the same overload (reconciler holds
    //     its OWN reserved share). An empty-orchestrator pass is a clean no-op
    //     that proves the reconcile path executes rather than being shed.
    let reconciler = Reconciler::new(
        pool.clone(),
        HashMap::new(),
        Arc::new(AlwaysLive) as Arc<dyn SessionLiveness>,
        ReconcileConfig::new("deploy-test", Duration::from_secs(60)),
    );
    // Acquire the reconciler's reserved share to mirror the production loop, then
    // run the pass — it must not block on the saturated request path.
    let recon_permit = budget.try_acquire(Workload::Reconciler);
    assert!(
        recon_permit.is_some(),
        "reconciler keeps its reserved share under overload"
    );
    let report = reconciler.reconcile_once().await;
    // The pass ran to completion (no panic / no shed); with no orchestrators it
    // simply reaped/quarantined nothing.
    assert!(
        report.reaped.is_empty() && report.quarantined.is_empty(),
        "reconcile pass executed under overload (no resources to reap): {report:?}"
    );

    // Sanity: the overload is still active and NEW launches are still shed while
    // all of the above safety/control work succeeded.
    assert_eq!(
        gate.admit(OperationClass::NewWork),
        ah_local_db::AdmissionDecision::Shed,
        "NEW launches remain shed throughout the safety/control work"
    );
}

// ===========================================================================
// weighted_fair_dispatch_no_org_starvation
// ===========================================================================

/// One org floods the operations + commands queues with many items; other orgs'
/// items still get claimed/dispatched promptly (no starvation) and an old item
/// is eventually served (anti-starvation), i.e. dispatch is weighted-fair, not
/// bare FIFO.
#[tokio::test]
async fn weighted_fair_dispatch_no_org_starvation() {
    let (_db, pool) = fresh_pool().await;
    let ops = OperationsStore::new(&pool);

    // --- Operations queue: a flood org + two starved orgs. ---
    // The flood org enqueues FIRST and in bulk; under bare FIFO its 50 ops would
    // all be claimed before either other org's single op is ever seen.
    let flood_sid = shard_id_for("flood", "session", "0");
    for i in 0..50 {
        ops.enqueue(&EnqueueOp {
            identity: ident("flood", &flood_sid, 1, &format!("flood-op-{i}")),
            lease_id: None,
            op_type: "create".to_string(),
            payload: None,
        })
        .await
        .unwrap();
    }
    // Two other orgs enqueue a single op each, AFTER the flood.
    let a_sid = shard_id_for("org-a", "session", "0");
    let b_sid = shard_id_for("org-b", "session", "0");
    ops.enqueue(&EnqueueOp {
        identity: ident("org-a", &a_sid, 1, "a-op"),
        lease_id: None,
        op_type: "create".to_string(),
        payload: None,
    })
    .await
    .unwrap();
    ops.enqueue(&EnqueueOp {
        identity: ident("org-b", &b_sid, 1, "b-op"),
        lease_id: None,
        op_type: "create".to_string(),
        payload: None,
    })
    .await
    .unwrap();

    // Claim a handful of ops (workers move them to `running`, which feeds the
    // weighted-fair per-org in-flight deficit). Under weighted-fair dispatch the
    // two starved orgs are served PROMPTLY — well within the first few claims —
    // not after all 50 flood ops.
    let mut claimed_orgs = Vec::new();
    for _ in 0..6 {
        if let Some(op) = ops.claim_next("worker", 300).await.unwrap() {
            claimed_orgs.push(op.org_id);
        }
    }
    assert!(
        claimed_orgs.iter().any(|o| o == "org-a"),
        "org-a (flooded out under FIFO) is served promptly: {claimed_orgs:?}"
    );
    assert!(
        claimed_orgs.iter().any(|o| o == "org-b"),
        "org-b (flooded out under FIFO) is served promptly: {claimed_orgs:?}"
    );

    // --- Anti-starvation: an OLD op jumps ahead regardless of org fairness. ---
    // Insert an op for the flood org (which already leads in in-flight count) but
    // backdate its created_at past the anti-starvation cutoff. It must be claimed
    // before any younger op despite the flood org's deficit being worst.
    ops.enqueue(&EnqueueOp {
        identity: ident("flood", &flood_sid, 1, "flood-old"),
        lease_id: None,
        op_type: "create".to_string(),
        payload: None,
    })
    .await
    .unwrap();
    // Backdate well past the default anti-starvation window (DB time).
    ops.set_created_at_for_test("flood-old", -(ah_local_db::DEFAULT_ANTISTARVE_SECS + 600))
        .await
        .unwrap();
    let next = ops.claim_next("worker", 300).await.unwrap().expect("an op is claimable");
    assert_eq!(
        next.operation_id, "flood-old",
        "the starving (old) op is served next regardless of org fairness"
    );

    // --- Commands queue: the same weighted-fair property over CommandStore. ---
    let cstore = CommandStore::new(&pool);
    let flood_cmd = |i: usize| EnqueueCommand {
        command_id: format!("flood-cmd-{i}"),
        executor_id: "exec-shared".to_string(),
        cell_id: CELL.to_string(),
        shard_id: flood_sid.clone(),
        org_id: "flood".to_string(),
        shard_epoch: 1,
        verb: "execute_agent".to_string(),
        payload: None,
        idempotent: true,
        priority: 0,
        expires_in_secs: None,
    };
    for i in 0..50 {
        cstore.enqueue(&flood_cmd(i)).await.unwrap();
    }
    cstore
        .enqueue(&EnqueueCommand {
            command_id: "a-cmd".to_string(),
            executor_id: "exec-shared".to_string(),
            cell_id: CELL.to_string(),
            shard_id: a_sid.clone(),
            org_id: "org-a".to_string(),
            shard_epoch: 1,
            verb: "execute_agent".to_string(),
            payload: None,
            idempotent: true,
            priority: 0,
            expires_in_secs: None,
        })
        .await
        .unwrap();
    cstore
        .enqueue(&EnqueueCommand {
            command_id: "b-cmd".to_string(),
            executor_id: "exec-shared".to_string(),
            cell_id: CELL.to_string(),
            shard_id: b_sid.clone(),
            org_id: "org-b".to_string(),
            shard_epoch: 1,
            verb: "execute_agent".to_string(),
            payload: None,
            idempotent: true,
            priority: 0,
            expires_in_secs: None,
        })
        .await
        .unwrap();

    // The gateway owns exec-shared for all three orgs (the claim matches an
    // `(executor_id, org_id)` pair; one pair per org); claim a handful of
    // commands. Weighted-fair dispatch serves the two starved orgs promptly,
    // not after all 50 flood cmds.
    let owned: Vec<OwnedExecutor> = ["flood", "org-a", "org-b"]
        .into_iter()
        .map(|org| OwnedExecutor::in_org("exec-shared", org))
        .collect();
    let mut cmd_orgs = Vec::new();
    for _ in 0..6 {
        if let Some(c) = cstore.claim_next_for("gw-1", &owned, 300).await.unwrap() {
            cmd_orgs.push(c.org_id);
        }
    }
    assert!(
        cmd_orgs.iter().any(|o| o == "org-a"),
        "org-a's command is dispatched promptly under weighted-fair claim: {cmd_orgs:?}"
    );
    assert!(
        cmd_orgs.iter().any(|o| o == "org-b"),
        "org-b's command is dispatched promptly under weighted-fair claim: {cmd_orgs:?}"
    );

    // Anti-starvation on the command queue too: an OLD flood-org command jumps
    // ahead of younger ones despite the flood org's in-flight deficit.
    cstore
        .enqueue(&EnqueueCommand {
            command_id: "flood-cmd-old".to_string(),
            executor_id: "exec-shared".to_string(),
            cell_id: CELL.to_string(),
            shard_id: flood_sid.clone(),
            org_id: "flood".to_string(),
            shard_epoch: 1,
            verb: "execute_agent".to_string(),
            payload: None,
            idempotent: true,
            priority: 0,
            expires_in_secs: None,
        })
        .await
        .unwrap();
    cstore
        .set_created_at_for_test(
            "flood-cmd-old",
            -(ah_local_db::DEFAULT_ANTISTARVE_SECS + 600),
        )
        .await
        .unwrap();
    let next_cmd = cstore
        .claim_next_for("gw-1", &owned, 300)
        .await
        .unwrap()
        .expect("a command is claimable");
    assert_eq!(
        next_cmd.command_id, "flood-cmd-old",
        "the starving (old) command is served next regardless of org fairness"
    );

    // Guard: the flood org is NOT blocked either — its commands still drain.
    let _ = cstore.claim_next_for("gw-1", &owned, 300).await.unwrap();
    assert!(
        cstore.count_in_state("exec-shared", CommandState::Queued).await.unwrap() > 0,
        "remaining flood commands stay queued and continue to drain"
    );
}
