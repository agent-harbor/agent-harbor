// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per Logging Guidelines: test code may use print macros for debugging output.
#![allow(clippy::disallowed_methods)]

//! Task-Resource-Management **M11** — STONITH-before-replacement verification
//! (§8.1/§8.3/§8.4/§8.6), closing M8's live-substrate gap.
//!
//! Three assurance rungs, all driving the REAL machinery — the production
//! [`LedgerSubstrateController`] (STONITH = a real idempotent `delete` op through
//! the REAL [`OperationsStore`], drained by the REAL operations worker
//! [`drain_once`], which force-deletes the substrate VM and confirms it gone by
//! inventory `list`), the REAL [`RestartCoordinator`] ordered state machine, the
//! REAL durable [`SessionEpochStore`]/[`SessionEventStore`] fence, and the REAL
//! [`ExecutorPresenceRegistry`] health loop (`classify_session_liveness`):
//!
//! 1. **`e2e_stonith_terminates_vm_before_replacement_launch_mockcloud`** — runs
//!    on macOS against a **stateful cloud simulator** (`StatefulCloud`, EC2
//!    `RunInstances`/`TerminateInstances`/`DescribeInstances` lifecycle with an
//!    ordered call log). Asserts the whole property: the unhealthy VM is
//!    terminated and **confirmed absent from the inventory `list` BEFORE the
//!    replacement is launched**, with no duplicate side effects (exactly one
//!    delete, exactly one live instance after replacement, the terminate ordered
//!    strictly before the replacement create).
//!
//! 2. **`e2e_stonith_terminates_vm_before_replacement_launch_moto`** — the SAME
//!    scenario body driven through the REAL `AwsEc2Orchestrator` pointed at a
//!    **Moto** EC2 mock. CI lane only (env-gated on `AH_M11_MOTO_ENDPOINT`); on a
//!    host without Moto it logs a skip and returns. Not `#[ignore]` — it is a
//!    complete scenario that a CI lane with Moto running executes for real.
//!
//! 3. **`e2e_real_boot_restart_incus`** — the real-boot rung (the agent process
//!    actually dies): rewired onto the M15 Tart+Incus substrate
//!    ([`ah_m15_substrate`]) so it runs on macOS-via-Tart AND Linux-direct.
//!    Env-gated (`AH_M11_RUN_LIVE=1`), NOT `#[ignore]`; the body launches a real
//!    Incus container, GENUINELY `kill -9`s the container-hosted agent process,
//!    then drives fence→STONITH→confirm-gone→resume with the substrate's own
//!    `incus delete --force` / `incus list` as the arbiter, asserting the fence
//!    at the REAL durable `ExecutorEpochStore` + `SessionEpochStore` /
//!    `SessionEventStore`. Unset gate (or absent substrate) → clean skip.
//!
//! [`LedgerSubstrateController`]: ah_cli::agent::session_restart::LedgerSubstrateController
//! [`RestartCoordinator`]: ah_local_db::RestartCoordinator
//! [`OperationsStore`]: ah_local_db::OperationsStore
//! [`SessionEpochStore`]: ah_local_db::SessionEpochStore
//! [`SessionEventStore`]: ah_local_db::SessionEventStore
//! [`drain_once`]: ah_cli::agent::operations_worker::drain_once
//! [`ExecutorPresenceRegistry`]: ah_rest_server::executor_presence::ExecutorPresenceRegistry

#[path = "common/env_snapshot.rs"]
mod env_snapshot;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_cli::agent::operations_worker::drain_once;
use ah_cli::agent::session_restart::{
    LedgerSubstrateController, classify_session_liveness, record_fenced_snapshot,
};
use ah_cloud_vm::{CloudOrchestrator, ListFilter, TaggedResource};
use ah_local_db::{
    AnyPool, DEFAULT_CELL_ID, Database, EffectKind, EnqueueOp, EpochCheck, ExecutorEpochStore,
    FenceDecision, IdentityTuple, IntendParams, LeaseKind, LeaseStore, LivenessVerdict,
    OperationsStore, RestartCoordinator, RestartPhase, ResumeSource, SessionEpoch,
    SessionEpochFence, SessionEpochStore, SessionEventStore, SubstrateController, shard_id_for,
};
use ah_rest_server::executor_presence::{ExecutorPresenceRegistry, PresenceConfig};
use ah_vm::{
    ExecOptions, ExecResult, SshEndpoint, VmCreateOptions, VmError, VmId, VmInfo, VmOrchestrator,
    VmState,
};

const DEPLOYMENT: &str = "deploy-m11";
const ORG: &str = "org-m11";
const WORKER: &str = "worker-m11";
const SESSION: &str = "sess-stonith";

// ===========================================================================
// A stateful cloud simulator: EC2 RunInstances / TerminateInstances /
// DescribeInstances lifecycle, confined to the substrate boundary, with an
// ordered call log so a scenario can prove "terminate strictly before the
// replacement create" and "no duplicate side effects".
// ===========================================================================

#[derive(Clone)]
struct SimInstance {
    vm_id: String,
    name: Option<String>,
    state: VmState,
    tags: BTreeMap<String, String>,
}

struct StatefulCloud {
    cloud_id: &'static str,
    instances: Mutex<Vec<SimInstance>>,
    /// Ordered log of substrate mutations: `run:<vm>` / `terminate:<vm>`.
    call_log: Mutex<Vec<String>>,
    seq: Mutex<u64>,
}

impl StatefulCloud {
    fn new(cloud_id: &'static str) -> Arc<Self> {
        Arc::new(Self {
            cloud_id,
            instances: Mutex::new(Vec::new()),
            call_log: Mutex::new(Vec::new()),
            seq: Mutex::new(0),
        })
    }

    fn call_log(&self) -> Vec<String> {
        self.call_log.lock().unwrap().clone()
    }

    fn next_vm_id(&self) -> String {
        let mut s = self.seq.lock().unwrap();
        *s += 1;
        format!("i-{}-{:04}", self.cloud_id, *s)
    }
}

fn sim_vm_info(id: &str, state: VmState) -> VmInfo {
    VmInfo {
        id: id.to_string(),
        name: id.to_string(),
        state,
        arch: Some("x86_64".to_string()),
        os: Some("linux".to_string()),
        ssh_endpoint: None,
    }
}

impl VmOrchestrator for StatefulCloud {
    fn id(&self) -> &'static str {
        self.cloud_id
    }
    fn name(&self) -> &'static str {
        "M11 stateful cloud simulator"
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
        Err(VmError::NotAvailable(self.cloud_id))
    }
    fn start_vm(&self, _vm: &VmId) -> Result<(), VmError> {
        Ok(())
    }
    fn stop_vm(&self, _vm: &VmId, _force: bool) -> Result<(), VmError> {
        Ok(())
    }
    // TerminateInstances: remove the instance and log it. Idempotent — a repeat
    // (already gone) is a NotFound, which the worker treats as success-equivalent.
    fn delete_vm(&self, vm: &VmId, _force: bool) -> Result<(), VmError> {
        let mut rs = self.instances.lock().unwrap();
        if let Some(pos) = rs.iter().position(|r| &r.vm_id == vm) {
            rs.remove(pos);
            self.call_log.lock().unwrap().push(format!("terminate:{vm}"));
            Ok(())
        } else {
            Err(VmError::NotFound(vm.clone()))
        }
    }
    // DescribeInstances (single).
    fn get_vm(&self, vm: &VmId) -> Result<VmInfo, VmError> {
        let rs = self.instances.lock().unwrap();
        match rs.iter().find(|r| &r.vm_id == vm) {
            Some(r) => Ok(sim_vm_info(&r.vm_id, r.state)),
            None => Err(VmError::NotFound(vm.clone())),
        }
    }
    // DescribeInstances (all).
    fn list_vms(&self) -> Result<Vec<VmInfo>, VmError> {
        Ok(self
            .instances
            .lock()
            .unwrap()
            .iter()
            .map(|r| sim_vm_info(&r.vm_id, r.state))
            .collect())
    }
    fn exec(&self, _vm: &VmId, _cmd: &[&str], _o: &ExecOptions) -> Result<ExecResult, VmError> {
        Ok(ExecResult {
            exit_code: 0,
            stdout: vec![],
            stderr: vec![],
        })
    }
    fn copy_to_vm(&self, _v: &VmId, _h: &std::path::Path, _g: &str) -> Result<(), VmError> {
        Ok(())
    }
    fn copy_from_vm(&self, _v: &VmId, _g: &str, _h: &std::path::Path) -> Result<(), VmError> {
        Ok(())
    }
    fn ssh_endpoint(&self, _v: &VmId) -> Result<SshEndpoint, VmError> {
        Err(VmError::NotAvailable(self.cloud_id))
    }
}

impl CloudOrchestrator for StatefulCloud {
    fn cloud_id(&self) -> &'static str {
        self.cloud_id
    }
    // RunInstances: create a new instance, dedupe by deterministic name and by the
    // durable ah-lease-id tag (native-idempotency), and log the run.
    fn create_vm_with_bootstrap(
        &self,
        opts: &VmCreateOptions,
        _b: &ah_cloud_bootstrap::BootstrapPayload,
        tags: &BTreeMap<String, String>,
    ) -> Result<VmId, VmError> {
        let want_name = opts.name.map(str::to_string);
        {
            let rs = self.instances.lock().unwrap();
            if let Some(name) = want_name.as_ref() {
                if let Some(existing) = rs.iter().find(|r| r.name.as_deref() == Some(name)) {
                    return Ok(existing.vm_id.clone());
                }
            }
            if let Some(lease_id) = tags.get("ah-lease-id") {
                if let Some(existing) =
                    rs.iter().find(|r| r.tags.get("ah-lease-id") == Some(lease_id))
                {
                    return Ok(existing.vm_id.clone());
                }
            }
        }
        let vm_id = self.next_vm_id();
        self.instances.lock().unwrap().push(SimInstance {
            vm_id: vm_id.clone(),
            name: want_name,
            state: VmState::Running,
            tags: tags.clone(),
        });
        self.call_log.lock().unwrap().push(format!("run:{vm_id}"));
        Ok(vm_id)
    }

    fn list_tagged(&self, filter: &ListFilter) -> Result<Vec<TaggedResource>, VmError> {
        Ok(self
            .instances
            .lock()
            .unwrap()
            .iter()
            .filter(|r| filter.tags.iter().all(|(k, v)| r.tags.get(k) == Some(v)))
            .map(|r| TaggedResource {
                vm_id: r.vm_id.clone(),
                cloud_resource_uri: Some(format!("sim://{}/{}", self.cloud_id, r.vm_id)),
                state: r.state,
                tags: r.tags.clone(),
                session_group_id: None,
                created_at: None,
            })
            .collect())
    }
}

// ===========================================================================
// Helpers shared by the scenario.
// ===========================================================================

fn orchestrators_map(
    cloud_id: &str,
    orch: Arc<dyn CloudOrchestrator>,
) -> BTreeMap<String, Arc<dyn CloudOrchestrator>> {
    let mut m: BTreeMap<String, Arc<dyn CloudOrchestrator>> = BTreeMap::new();
    m.insert(cloud_id.to_string(), orch);
    m
}

/// Intend a `creating` lease for `session` on `orchestrator` (no substrate id
/// yet — the create op provisions it).
async fn intend_creating_lease(
    store: &LeaseStore<'_>,
    lease_id: &str,
    session: &str,
    orchestrator: &str,
) {
    store
        .intend(&IntendParams {
            lease_id: lease_id.to_string(),
            org_id: "tenant-1".to_string(),
            team_id: None,
            orchestrator: orchestrator.to_string(),
            lease_kind: LeaseKind::SessionInstance,
            session_id: Some(session.to_string()),
            session_group_id: None,
            shard_id: Some(shard_id_for(ORG, "session", "0")),
            region: Some("us-east-1".to_string()),
            attributes: None,
            expires_at: None,
        })
        .await
        .expect("intend creating lease");
}

/// Enqueue a `create` op for `lease_id` through the REAL operations ledger.
async fn enqueue_create(ops: &OperationsStore<'_>, lease_id: &str, op_id: &str) {
    ops.enqueue(&EnqueueOp {
        identity: IdentityTuple::new(
            DEFAULT_CELL_ID,
            ORG,
            shard_id_for(ORG, "session", "0"),
            0,
            op_id,
        ),
        lease_id: Some(lease_id.to_string()),
        op_type: "create".to_string(),
        payload: None,
    })
    .await
    .expect("enqueue create op");
}

fn list_ids(orch: &Arc<dyn CloudOrchestrator>) -> Vec<String> {
    orch.list_vms().expect("list_vms").into_iter().map(|v| v.id).collect()
}

/// The shared STONITH-before-launch scenario body, generic over the substrate
/// orchestrator (the stateful sim on macOS; the real AWS adapter against Moto in
/// CI). Drives the REAL ledger/worker/coordinator/fence path and asserts the full
/// §8 property. The caller passes the §8.1 liveness `verdict` it obtained from
/// the live presence registry.
async fn run_stonith_before_launch(
    pool: &AnyPool,
    orch: Arc<dyn CloudOrchestrator>,
    cloud_id: &str,
    verdict: LivenessVerdict,
) -> anyhow::Result<()> {
    let orchestrators = orchestrators_map(cloud_id, orch.clone());
    let store = LeaseStore::new(pool);
    let ops = OperationsStore::new(pool);
    let epochs = SessionEpochStore::new(pool);
    let events = SessionEventStore::new(pool);

    // ---- (0) Provision the ORIGINAL (soon-unhealthy) instance through the REAL
    //          ops-ledger create path. ----
    intend_creating_lease(&store, "lease-old", SESSION, cloud_id).await;
    enqueue_create(&ops, "lease-old", "op-create-old").await;
    drain_once(pool, &orchestrators, WORKER, DEPLOYMENT).await;
    let old_vm = store
        .get("lease-old")
        .await?
        .and_then(|l| l.vm_id)
        .ok_or_else(|| anyhow::anyhow!("original instance was not created"))?;
    anyhow::ensure!(
        list_ids(&orch).contains(&old_vm),
        "the original instance must be live before the restart"
    );

    // ---- (1) §8.4: record the fenced snapshot the replacement resumes from, in
    //          the REAL durable authoritative sink under the current epoch. ----
    let snap_id = record_fenced_snapshot(
        &events,
        &epochs,
        SESSION,
        SessionEpoch::INITIAL,
        Some(r#"{"snapshot":"pre-restart"}"#),
    )
    .await
    .map_err(|e| anyhow::anyhow!("record fenced snapshot: {e}"))?
    .ok_or_else(|| anyhow::anyhow!("fenced snapshot write was unexpectedly rejected"))?;

    // ---- (2) §8.1 refuses to restart while Live; here the live loop said Suspect.
    anyhow::ensure!(
        verdict == LivenessVerdict::Suspect,
        "the caller must pass the Suspect verdict it read from the live presence loop"
    );
    let mut fence = SessionEpochFence::new();
    let mut premature = RestartCoordinator::new(SESSION, old_vm.clone(), snap_id.clone());
    anyhow::ensure!(
        premature.fence(LivenessVerdict::Live, &mut fence).is_err(),
        "§8.1: a Live session must never be restartable"
    );

    // ---- (3) §8.2: bump the epoch (durable store + in-memory sink fence). ----
    let mut coord = RestartCoordinator::new(SESSION, old_vm.clone(), snap_id.clone());
    let sink_epoch = coord.fence(verdict, &mut fence)?;
    let durable_epoch = epochs.bump(SESSION).await?;
    anyhow::ensure!(
        sink_epoch == durable_epoch,
        "the sink + durable epoch bumps agree"
    );
    anyhow::ensure!(
        sink_epoch == SessionEpoch::new(1),
        "first restart bumps to epoch 1"
    );

    // ---- (4) §8.3: STONITH via the PRODUCTION controller — a real idempotent
    //          delete op through the ledger, drained by the real worker (delete_vm
    //          + inventory-list confirm). ----
    let delete_identity = IdentityTuple::new(
        DEFAULT_CELL_ID,
        ORG,
        shard_id_for(ORG, "session", "0"),
        0,
        "op-delete-old",
    );
    let substrate = LedgerSubstrateController::new(
        pool.clone(),
        orchestrators.clone(),
        cloud_id,
        WORKER,
        DEPLOYMENT,
        "lease-old",
        delete_identity,
    );
    coord.stonith(&substrate)?;

    // §8.3: confirm-gone is the substrate control plane's own answer. Poll it.
    anyhow::ensure!(
        coord.confirm_gone(&substrate)?,
        "the substrate must confirm the old VM gone"
    );
    anyhow::ensure!(
        coord.phase() == RestartPhase::ConfirmedGone,
        "phase advances to ConfirmedGone"
    );

    // The old VM is gone AND — critically — no replacement exists yet: the
    // terminate strictly precedes the launch (§8.6).
    anyhow::ensure!(
        !list_ids(&orch).contains(&old_vm),
        "the old VM must be absent from the inventory list after STONITH"
    );
    anyhow::ensure!(
        list_ids(&orch).is_empty(),
        "no instance may be live at confirm-gone: terminate happened, replacement NOT yet launched"
    );

    // ---- (5) §8.6 + §8.4: only NOW launch the replacement; resume from the
    //          fenced snapshot under the bumped epoch. ----
    let plan = coord.launch_replacement(true)?;
    anyhow::ensure!(
        plan.resume_source == ResumeSource::FencedSnapshot,
        "resume from the fenced snapshot"
    );
    anyhow::ensure!(
        plan.fenced_snapshot_id == snap_id,
        "resume from the exact recorded snapshot"
    );
    anyhow::ensure!(
        plan.epoch == durable_epoch,
        "the replacement runs under the bumped epoch"
    );

    intend_creating_lease(&store, "lease-new", SESSION, cloud_id).await;
    enqueue_create(&ops, "lease-new", "op-create-new").await;
    drain_once(pool, &orchestrators, WORKER, DEPLOYMENT).await;
    let new_vm = store
        .get("lease-new")
        .await?
        .and_then(|l| l.vm_id)
        .ok_or_else(|| anyhow::anyhow!("replacement instance was not created"))?;
    anyhow::ensure!(new_vm != old_vm, "the replacement is a distinct instance");

    // No duplicate side effects: exactly one instance is live (the new one); the
    // old one is gone.
    let live = list_ids(&orch);
    anyhow::ensure!(
        live == vec![new_vm.clone()],
        "exactly the replacement is live after relaunch (no duplicate, old gone): {live:?}"
    );

    // ---- (6) The zombie's late output at the stale epoch is fenced at the REAL
    //          durable sink; the replacement's at the bumped epoch is admitted —
    //          no duplicate publish reaches the authoritative record. ----
    let zombie = events
        .append_session_fenced(
            &epochs,
            SESSION,
            SessionEpoch::INITIAL,
            EffectKind::ResultPublish,
            "result",
            Some(r#"{"zombie":true}"#),
        )
        .await?;
    anyhow::ensure!(
        zombie.is_none(),
        "the zombie's stale-epoch publish must be fenced (no-op)"
    );
    let admitted = events
        .append_session_fenced(
            &epochs,
            SESSION,
            durable_epoch,
            EffectKind::ResultPublish,
            "result",
            Some(r#"{"replacement":true}"#),
        )
        .await?;
    anyhow::ensure!(
        admitted.is_some(),
        "the replacement's current-epoch publish is admitted"
    );

    Ok(())
}

// ===========================================================================
// Rung 1 — macOS: stateful cloud simulator.
// ===========================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel(env)]
async fn e2e_stonith_terminates_vm_before_replacement_launch_mockcloud() {
    let db = Database::open_in_memory().await.expect("db");
    let pool = db.pool().clone();
    let cloud = StatefulCloud::new("aws-ec2");
    let orch: Arc<dyn CloudOrchestrator> = cloud.clone();

    // --- §8.1: build the verdict from the REAL presence registry health loop. ---
    let registry = ExecutorPresenceRegistry::new(PresenceConfig {
        degraded_after: Duration::from_millis(20),
        lost_after: Duration::from_millis(40),
        reattach_window: Duration::from_millis(80),
    });
    let t0 = Instant::now();
    registry.register("exec-old", "vm-old", t0).await;
    // Drive the FSM forward with no heartbeats: the executor ages Available →
    // Degraded → Lost → Reaped and accrues missed heartbeats.
    let reattach = registry.cfg().reattach_window;
    let mut last = t0;
    for i in 1..=8 {
        last = t0 + reattach * 2 * i;
        registry.tick_all(last).await;
    }
    let verdict = classify_session_liveness(&registry, "exec-old", last)
        .await
        .expect("the enrolled executor has a presence record");
    assert_eq!(
        verdict,
        LivenessVerdict::Suspect,
        "an executor silent past the reattach window reads Suspect (never Dead)"
    );
    // A still-heartbeating executor reads Live — the §8.1 no-restart-on-Live guard.
    registry.register("exec-live", "vm-live", last).await;
    registry.record_heartbeat("exec-live", last).await;
    assert_eq!(
        classify_session_liveness(&registry, "exec-live", last).await,
        Some(LivenessVerdict::Live),
        "a heartbeating executor must read Live"
    );
    // An unknown executor yields no verdict (nothing to classify).
    assert_eq!(
        classify_session_liveness(&registry, "nope", last).await,
        None
    );

    run_stonith_before_launch(&pool, orch, "aws-ec2", verdict)
        .await
        .expect("STONITH-before-launch scenario");

    // Extra strength (fake only): the ordered substrate call log proves the
    // terminate happened strictly before the replacement's RunInstances, and
    // exactly one terminate occurred (no duplicate side effect).
    let log = cloud.call_log();
    let terminate_idx = log
        .iter()
        .position(|e| e.starts_with("terminate:"))
        .expect("a terminate happened");
    let replacement_run_idx = log
        .iter()
        .enumerate()
        .filter(|(_, e)| e.starts_with("run:"))
        .nth(1)
        .map(|(i, _)| i)
        .expect("a second run (the replacement) happened");
    assert!(
        terminate_idx < replacement_run_idx,
        "the terminate must be ordered strictly before the replacement launch; log={log:?}"
    );
    assert_eq!(
        log.iter().filter(|e| e.starts_with("terminate:")).count(),
        1,
        "exactly one terminate — no duplicate STONITH side effect; log={log:?}"
    );
    assert_eq!(
        log.iter().filter(|e| e.starts_with("run:")).count(),
        2,
        "exactly two runs (original + replacement) — no duplicate create; log={log:?}"
    );
}

// ===========================================================================
// Rung 2 — CI lane: the SAME scenario against a real AwsEc2Orchestrator + Moto.
// ===========================================================================

/// The Moto-backed variant of the STONITH gate. Env-gated on `AH_M11_MOTO_ENDPOINT`
/// (the Moto EC2 endpoint, e.g. `http://127.0.0.1:4566`) so it runs in the CI
/// mock-cloud lane (which starts Moto and seeds the AH base AMI, see
/// `tests/mock-cloud/run.sh`) and cleanly skips on a host without Moto. NOT
/// `#[ignore]` — the body is a complete, real scenario.
///
/// This is a plain `#[test]` (not `#[tokio::test]`) on purpose: the real
/// `AwsEc2Orchestrator` drives EC2 over a **blocking** `reqwest` client (and its
/// credential-chain resolver builds a short-lived runtime), so the orchestrator
/// must be constructed, used, and — critically — DROPPED outside any ambient
/// async runtime. Dropping the blocking client's runtime from within a
/// `#[tokio::test]` worker panics ("Cannot drop a runtime in a context where
/// blocking is not allowed"). We therefore build the orchestrator in this sync
/// context, run the async scenario body on an explicit runtime via `block_on`,
/// then drop the runtime + orchestrator back in sync context.
#[test]
#[serial_test::serial(env)]
fn e2e_stonith_terminates_vm_before_replacement_launch_moto() {
    let _env = env_snapshot::EnvSnapshot::take();
    let Ok(endpoint) = std::env::var("AH_M11_MOTO_ENDPOINT") else {
        eprintln!(
            "SKIP e2e_stonith_terminates_vm_before_replacement_launch_moto: \
             set AH_M11_MOTO_ENDPOINT to the Moto EC2 endpoint (CI mock-cloud lane) to run this"
        );
        return;
    };

    // Dummy creds for Moto (it accepts any credentials); the endpoint override
    // points the real EC2 adapter at Moto instead of real AWS.
    // SAFETY: single-threaded test setup before any orchestrator call.
    unsafe {
        std::env::set_var("AWS_ACCESS_KEY_ID", "test");
        std::env::set_var("AWS_SECRET_ACCESS_KEY", "test");
        std::env::set_var("AWS_REGION", "us-east-1");
        std::env::set_var("AWS_DEFAULT_REGION", "us-east-1");
    }

    // Construct the blocking-client orchestrator in SYNC context.
    let aws = ah_cloud_vm::aws::AwsEc2Orchestrator::from_default_chain_with_endpoint(endpoint)
        .expect("construct AwsEc2Orchestrator against Moto");
    let aws = Arc::new(aws);
    // Keep a reference in this sync scope so the LAST drop of the orchestrator
    // (which shuts down the blocking client's background runtime) happens here,
    // not on an async worker thread.
    let keep_alive = aws.clone();
    let orch: Arc<dyn CloudOrchestrator> = aws;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .expect("build moto test runtime");
    let result = rt.block_on(async move {
        let db = Database::open_in_memory().await.expect("db");
        let pool = db.pool().clone();
        // The §8.1 verdict: in the CI lane a real presence loop feeds this; the
        // property under test here is the STONITH-before-launch substrate
        // behaviour, so we assert against the real cloud with a Suspect verdict.
        run_stonith_before_launch(&pool, orch, "aws-ec2", LivenessVerdict::Suspect).await
    });
    // Tear the runtime down first, then the orchestrator — both in SYNC context.
    drop(rt);
    drop(keep_alive);
    result.expect("Moto STONITH-before-launch scenario");
}

// ===========================================================================
// Rung 3 — real-boot rung on the M15 Tart+Incus substrate (the agent process
// genuinely dies inside a real Incus container).
// ===========================================================================

/// The real-boot rung: a container-hosted agent process is GENUINELY
/// `kill -9`ed inside a real Incus container, then the session is recovered
/// through the REAL fence→STONITH→confirm-gone→resume path, with the substrate
/// arbiter being the M15 [`ah_m15_substrate::IncusSubstrate`] (Incus driven
/// inside a Tart Linux guest on Apple-Silicon macOS, or directly on a Linux CI
/// host). Env-gated on `AH_M11_RUN_LIVE=1` following the `ah-m8-faults-check` /
/// `sc15-incus` pattern; NOT `#[ignore]`. Unlike a mock, the STONITH is a real
/// `incus delete --force` and confirm-gone is a real `incus list`, and — the
/// point of this rung — the revived owner's stale-epoch operations are rejected
/// at the REAL durable [`ExecutorEpochStore`] (server level) AND the REAL
/// [`SessionEpochStore`] / [`SessionEventStore`] sink (session level).
///
/// On any host where the gate is unset, or where no M15 substrate is present, it
/// logs a skip and returns Ok — "cannot run" is not "ran and failed".
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel(env)]
async fn e2e_real_boot_restart_incus() {
    match run_real_boot_restart_incus().await {
        Ok(true) => eprintln!(
            "[m11] PASS e2e_real_boot_restart_incus (live: real SIGKILL in an Incus container; \
             revived owner fenced at BOTH the executor-epoch and session-epoch stores; STONITH \
             idempotent; zero container residue)"
        ),
        Ok(false) => {}
        Err(e) => panic!("M11 real-boot Incus rung failed: {e}"),
    }
}

fn m11_live_requested() -> bool {
    std::env::var("AH_M11_RUN_LIVE")
        .map(|v| v == "1" || v == "true")
        .unwrap_or(false)
}

/// A [`SubstrateController`] whose arbiter is the M15 substrate: `terminate`
/// force-destroys the container; `is_gone` is confirmed by the container no
/// longer appearing in the substrate's `incus list`. This is the container
/// analogue of the cloud `delete_vm` + `list` confirm, so the same
/// [`RestartCoordinator`] drives the real-boot rung on macOS-via-Tart and Linux
/// alike.
///
/// [`SubstrateController`]: ah_local_db::SubstrateController
struct M15StonithArbiter<'a> {
    substrate: &'a dyn ah_m15_substrate::IncusSubstrate,
    container: String,
}

impl ah_local_db::SubstrateController for M15StonithArbiter<'_> {
    fn terminate(&self, _instance_id: &str) -> Result<(), String> {
        // Idempotent force-delete of the container (the STONITH). A repeat on an
        // already-gone container is a no-op success (confirm-gone is separate).
        self.substrate
            .destroy_container(&self.container)
            .map_err(|e| format!("incus delete {}: {e}", self.container))
    }
    fn is_gone(&self, _instance_id: &str) -> bool {
        // The substrate control plane's own answer: the container name no longer
        // appears in `incus list`.
        match self.substrate.list_containers() {
            Ok(list) => !list.iter().any(|n| n == &self.container),
            Err(_) => false,
        }
    }
}

/// Locate a real, runnable `ah` binary for the Linux-direct substrate.
///
/// The real-`ah`-in-container upgrade is a Linux-CI-lane property: the binary is
/// a dynamically-linked native ELF whose interpreter + `.so` closure live under
/// the host's `/nix/store`, so it runs inside an Incus container by sharing that
/// store read-only (see [`spawn_container_workload`]). That only works on the
/// [`SubstrateKind::LinuxNative`] substrate, where `incus` runs on the same host
/// that built the binary and holds the closure. On macOS-via-Tart the guest is a
/// different arch with no host `/nix/store`, so the rung keeps the long-lived
/// process stand-in (the death fidelity is identical — a real process is
/// genuinely SIGKILLed either way).
///
/// Resolution order: `AH_M11_AH_BIN` (explicit override) → the workspace's
/// `target/release/ah` relative to this crate. Returns `None` when the substrate
/// is not Linux-native or no binary is found (→ stand-in fallback).
fn real_ah_binary(sref: &dyn ah_m15_substrate::IncusSubstrate) -> Option<String> {
    if sref.kind() != ah_m15_substrate::SubstrateKind::LinuxNative {
        return None;
    }
    if let Ok(explicit) = std::env::var("AH_M11_AH_BIN") {
        if !explicit.is_empty() && std::path::Path::new(&explicit).is_file() {
            return Some(explicit);
        }
    }
    // crates/ah-cli/tests/.. → workspace root → target/release/ah
    let candidate = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/release/ah")
        .canonicalize()
        .ok()?;
    candidate.is_file().then(|| candidate.to_string_lossy().into_owned())
}

/// Provision the container-hosted workload that the rung will GENUINELY
/// `kill -9`, writing its PID to `/run/agent.pid`. Returns a human label naming
/// which workload was used (for the pass log).
///
/// On the Linux substrate with a real `ah` binary available, this launches a
/// REAL long-lived `ah server` process: the host's `/nix/store` is shared into
/// the container read-only so the dynamically-linked binary finds its
/// interpreter + `.so` closure, the binary is pushed in, and `ah server start`
/// is started as a genuine access-point server (rest-server + ACP dispatch).
/// This is the M11 real-`ah`-binary-in-container upgrade over the earlier
/// process stand-in. Otherwise (macOS-Tart, or no binary) it falls back to a
/// long-lived `sleep` stand-in with identical process-death fidelity.
fn spawn_container_workload(
    sref: &dyn ah_m15_substrate::IncusSubstrate,
    container: &str,
) -> Result<&'static str, String> {
    if let Some(ah_bin) = real_ah_binary(sref) {
        // Share the host nix store (read-only) so the native `ah` ELF resolves
        // its `/nix/store/**` interpreter + shared-object closure in-container.
        let dev = sref
            .incus_cli(&[
                "config",
                "device",
                "add",
                container,
                "nixstore",
                "disk",
                "source=/nix/store",
                "path=/nix/store",
                "readonly=true",
            ])
            .map_err(|e| format!("share /nix/store: {e}"))?;
        if !dev.ok() {
            return Err(format!(
                "incus config device add nixstore failed (exit {}): {}",
                dev.exit_code,
                dev.stderr.trim()
            ));
        }
        // Push the real binary into the container.
        let push = sref
            .incus_cli(&["file", "push", &ah_bin, &format!("{container}/root/ah")])
            .map_err(|e| format!("push ah binary: {e}"))?;
        if !push.ok() {
            return Err(format!(
                "incus file push ah failed (exit {}): {}",
                push.exit_code,
                push.stderr.trim()
            ));
        }
        // Start a REAL long-lived `ah server` process; record its PID; verify it
        // is genuinely up before we proceed (so the later SIGKILL kills a live
        // ah server, not an already-exited process).
        let start = sref
            .exec_in_container(
                container,
                &[
                    "sh",
                    "-c",
                    "export AH_HOME=/tmp/ah-home; mkdir -p \"$AH_HOME\"; \
                     /root/ah server start --acp-uds /tmp/ah-acp.sock \
                       --acp-agent-cmd cat --acp-standard-agents false \
                       >/tmp/ah-server.log 2>&1 & \
                     echo $! > /run/agent.pid; \
                     sleep 4; \
                     if kill -0 \"$(cat /run/agent.pid)\" 2>/dev/null; then echo ah-server-alive; \
                     else echo ah-server-died; tail -20 /tmp/ah-server.log; fi",
                ],
            )
            .map_err(|e| format!("ah server spawn: {e}"))?;
        if !start.stdout.contains("ah-server-alive") {
            return Err(format!(
                "real `ah server` did not stay alive: {} / {}",
                start.stdout.trim(),
                start.stderr.trim()
            ));
        }
        return Ok("real `ah server` process (native binary + shared /nix/store)");
    }

    // Stand-in fallback (macOS-Tart / no binary): a real long-lived process whose
    // genuine SIGKILL exercises the same recovery path.
    sref.exec_in_container(
        container,
        &["sh", "-c", "sleep 3600 & echo $! > /run/agent.pid"],
    )
    .map_err(|e| format!("agent spawn: {e}"))?;
    Ok("long-lived process stand-in")
}

/// The complete real-boot scenario body. Returns `Ok(true)` if the live rung
/// actually ran, `Ok(false)` if it was cleanly skipped (with a logged reason),
/// `Err` on a genuine failure. Teardown (container + Tart guest) is MANDATORY on
/// every path and a post-run leak scan asserts zero residue.
async fn run_real_boot_restart_incus() -> Result<bool, String> {
    use ah_m15_substrate::{DEFAULT_CONTAINER_IMAGE, TEST_PREFIX, detect};

    if !m11_live_requested() {
        eprintln!(
            "[m11] SKIP e2e_real_boot_restart_incus — AH_M11_RUN_LIVE not set (the mock-cloud \
             STONITH rung + multiprocess fence already run here; set AH_M11_RUN_LIVE=1 on an \
             Apple-Silicon macOS host with tart, or a Linux host with incus, to boot the real \
             container real-boot rung)."
        );
        return Ok(false);
    }

    let mut substrate = match detect() {
        Ok(s) => s,
        Err(absent) => {
            eprintln!("[m11] SKIP e2e_real_boot_restart_incus — {}", absent.reason);
            return Ok(false);
        }
    };

    // Boot/clone the Tart guest (macOS) or verify the Incus daemon (Linux), then
    // initialise Incus inside it — the point where `incus` container ops succeed.
    if let Err(e) = substrate.ensure_ready() {
        let _ = substrate.teardown();
        return Err(format!("ensure_ready: {e}"));
    }

    // --- Durable stores shared by the crashed owner and its replacement. ---
    let db = Database::open_in_memory().await.map_err(|e| format!("db: {e}"))?;
    let pool: AnyPool = db.pool().clone();
    let epochs = SessionEpochStore::new(&pool);
    let events = SessionEventStore::new(&pool);
    let exec_epochs = ExecutorEpochStore::new(&pool);
    let sid = shard_id_for(ORG, "session", "0");

    // The owner ran at shard epoch 1 (accepted by the executor) before the crash.
    let owner_epoch: i64 = 1;
    match exec_epochs
        .check_and_record(DEFAULT_CELL_ID, &sid, owner_epoch)
        .await
        .map_err(|e| format!("exec-epoch record: {e}"))?
    {
        EpochCheck::Accepted => {}
        EpochCheck::Rejected { .. } => return Err("owner epoch unexpectedly rejected".into()),
    }
    // The session's pre-restart snapshot, recorded in the REAL durable sink at the
    // INITIAL session epoch — the replacement resumes from exactly this record.
    let snap_id = record_fenced_snapshot(
        &events,
        &epochs,
        SESSION,
        SessionEpoch::INITIAL,
        Some(r#"{"snapshot":"pre-restart-incus"}"#),
    )
    .await
    .map_err(|e| format!("record snapshot: {e}"))?
    .ok_or("snapshot write rejected")?;

    let container = format!("{TEST_PREFIX}-m11-boot-{}", std::process::id());

    let outcome: Result<(), String> = async {
        let sref: &dyn ah_m15_substrate::IncusSubstrate = substrate.as_ref();
        sref.launch_container(&container, DEFAULT_CONTAINER_IMAGE)
            .map_err(|e| format!("launch: {e}"))?;
        sref.wait_container_ready(&container, Duration::from_secs(120))
            .map_err(|e| format!("wait ready: {e}"))?;

        // Provision the container-hosted agent workload (a REAL `ah server`
        // process on the Linux lane; a long-lived stand-in on macOS-Tart), then
        // GENUINELY `kill -9` it — the non-cooperative death (§8.1). Confirm the
        // process is actually gone.
        let workload = spawn_container_workload(sref, &container)?;
        eprintln!("[m11] live-boot: container workload = {workload}");
        let kill = sref
            .exec_in_container(
                &container,
                &["sh", "-c", "kill -9 $(cat /run/agent.pid); echo killed"],
            )
            .map_err(|e| format!("SIGKILL: {e}"))?;
        if !kill.stdout.contains("killed") {
            return Err(format!(
                "agent SIGKILL did not confirm: {}",
                kill.stdout.trim()
            ));
        }
        let dead = sref
            .exec_in_container(
                &container,
                &[
                    "sh",
                    "-c",
                    "kill -0 $(cat /run/agent.pid) 2>/dev/null && echo alive || echo dead",
                ],
            )
            .map_err(|e| format!("agent liveness probe: {e}"))?;
        if !dead.stdout.contains("dead") {
            return Err(format!(
                "agent process still alive after SIGKILL: {}",
                dead.stdout.trim()
            ));
        }
        eprintln!("[m11] live-boot: SIGKILLed the container-hosted agent process in {container}");

        // §8.1: the agent is silent past the reattach window → Suspect (the
        // mock-cloud rung exercises the presence-registry classifier itself).
        let verdict = LivenessVerdict::Suspect;

        // §8.2: fence — bump the in-memory sink AND the durable session epoch.
        let mut fence = SessionEpochFence::new();
        let mut coord = RestartCoordinator::new(SESSION, container.clone(), snap_id.clone());
        let sink_epoch = coord.fence(verdict, &mut fence).map_err(|e| format!("fence: {e}"))?;
        let durable_session_epoch = epochs.bump(SESSION).await.map_err(|e| format!("bump: {e}"))?;
        if sink_epoch != durable_session_epoch || sink_epoch != SessionEpoch::new(1) {
            return Err(format!(
                "epoch bump disagreement: sink={sink_epoch:?} durable={durable_session_epoch:?}"
            ));
        }
        // The executor accepts the new owner's higher shard epoch (takeover bump).
        let new_shard_epoch = owner_epoch + 1;
        match exec_epochs
            .check_and_record(DEFAULT_CELL_ID, &sid, new_shard_epoch)
            .await
            .map_err(|e| format!("exec-epoch takeover: {e}"))?
        {
            EpochCheck::Accepted => {}
            EpochCheck::Rejected { .. } => return Err("takeover epoch rejected".into()),
        }

        // §8.3: STONITH via the REAL RestartCoordinator over the M15 substrate
        // arbiter (a genuine `incus delete --force`), then confirm-gone from the
        // substrate's own `incus list`.
        let arbiter = M15StonithArbiter {
            substrate: sref,
            container: container.clone(),
        };
        coord.stonith(&arbiter).map_err(|e| format!("stonith: {e}"))?;
        let mut confirmed = false;
        for _ in 0..30 {
            if coord.confirm_gone(&arbiter).map_err(|e| format!("confirm_gone: {e}"))? {
                confirmed = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        if !confirmed {
            return Err("the container was not confirmed gone before relaunch".into());
        }
        if coord.phase() != RestartPhase::ConfirmedGone {
            return Err(format!(
                "phase must be ConfirmedGone, got {:?}",
                coord.phase()
            ));
        }
        // STONITH is idempotent: a second terminate is a no-op success and the
        // container stays gone.
        arbiter.terminate("x").map_err(|e| format!("idempotent terminate: {e}"))?;
        if !arbiter.is_gone("x") {
            return Err("container reappeared after idempotent STONITH".into());
        }

        // §8.6 + §8.4: only NOW compose the replacement, resuming from the fenced
        // snapshot under the bumped epoch.
        let plan =
            coord.launch_replacement(true).map_err(|e| format!("launch replacement: {e}"))?;
        if plan.resume_source != ResumeSource::FencedSnapshot
            || plan.fenced_snapshot_id != snap_id
            || plan.epoch != durable_session_epoch
        {
            return Err(format!("resume plan mismatch: {plan:?}"));
        }

        // ---- FENCE PROOF (no split-brain), against the REAL durable stores. ----
        // (1) Server level: the revived owner's RPC at its OLD shard epoch is
        //     REJECTED by the real ExecutorEpochStore.
        match exec_epochs
            .check_and_record(DEFAULT_CELL_ID, &sid, owner_epoch)
            .await
            .map_err(|e| format!("exec-epoch fence: {e}"))?
        {
            EpochCheck::Rejected { highest_accepted } if highest_accepted == new_shard_epoch => {}
            other => {
                return Err(format!(
                    "revived owner's stale RPC must be rejected, got {other:?}"
                ));
            }
        }
        // (2) Session level: the revived owner's session output at the OLD session
        //     epoch is REJECTED by the real SessionEpochStore, and its durable
        //     publish is a fenced no-op at the real SessionEventStore sink.
        let bumped = epochs.current(SESSION).await.map_err(|e| format!("current: {e}"))?;
        match epochs
            .admit(SESSION, SessionEpoch::INITIAL)
            .await
            .map_err(|e| format!("admit: {e}"))?
        {
            FenceDecision::RejectedStale {
                highest_accepted, ..
            } if highest_accepted == bumped => {}
            other => {
                return Err(format!(
                    "stale session output must be rejected, got {other:?}"
                ));
            }
        }
        let zombie = events
            .append_session_fenced(
                &epochs,
                SESSION,
                SessionEpoch::INITIAL,
                EffectKind::ResultPublish,
                "result",
                Some(r#"{"zombie":true}"#),
            )
            .await
            .map_err(|e| format!("zombie append: {e}"))?;
        if zombie.is_some() {
            return Err("the zombie's stale-epoch publish must be fenced (no-op)".into());
        }
        let admitted = events
            .append_session_fenced(
                &epochs,
                SESSION,
                bumped,
                EffectKind::ResultPublish,
                "result",
                Some(r#"{"replacement":true}"#),
            )
            .await
            .map_err(|e| format!("replacement append: {e}"))?;
        if admitted.is_none() {
            return Err("the replacement's current-epoch publish must be admitted".into());
        }
        Ok(())
    }
    .await;

    // TEARDOWN — mandatory on both paths (container + Tart guest).
    let _ = substrate.destroy_container(&container);
    let _ = substrate.teardown();

    // Zero-residue leak scan.
    if let Ok(leaks) = substrate.leak_scan() {
        if !leaks.is_empty() {
            let _ = substrate.teardown();
            return Err(format!(
                "leaked harness containers after teardown: {leaks:?}"
            ));
        }
    }

    outcome.map(|()| true)
}
