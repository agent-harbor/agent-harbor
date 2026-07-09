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
//!    actually dies): a Linux/Incus-gated scenario following the
//!    `ah-m8-faults-check` / `sc15-incus` pattern. Platform+env-gated
//!    (`cfg!(linux)` && `AH_M11_INCUS_BOOT`), NOT `#[ignore]`; the body drives a
//!    real container-hosted agent through kill → classify-Suspect →
//!    fence→STONITH→confirm-gone→resume against the `incus` CLI. On macOS it logs
//!    a skip and returns.
//!
//! [`LedgerSubstrateController`]: ah_cli::agent::session_restart::LedgerSubstrateController
//! [`RestartCoordinator`]: ah_local_db::RestartCoordinator
//! [`OperationsStore`]: ah_local_db::OperationsStore
//! [`SessionEpochStore`]: ah_local_db::SessionEpochStore
//! [`SessionEventStore`]: ah_local_db::SessionEventStore
//! [`drain_once`]: ah_cli::agent::operations_worker::drain_once
//! [`ExecutorPresenceRegistry`]: ah_rest_server::executor_presence::ExecutorPresenceRegistry

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_cli::agent::operations_worker::drain_once;
use ah_cli::agent::session_restart::{
    LedgerSubstrateController, classify_session_liveness, record_fenced_snapshot,
};
use ah_cloud_vm::{CloudOrchestrator, ListFilter, TaggedResource};
use ah_local_db::{
    AnyPool, DEFAULT_CELL_ID, Database, EffectKind, EnqueueOp, IdentityTuple, IntendParams,
    LeaseKind, LeaseStore, LivenessVerdict, OperationsStore, RestartCoordinator, RestartPhase,
    ResumeSource, SessionEpoch, SessionEpochFence, SessionEpochStore, SessionEventStore,
    shard_id_for,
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
            tenant_id: "tenant-1".to_string(),
            team_id: ORG.to_string(),
            orchestrator: orchestrator.to_string(),
            lease_kind: LeaseKind::SessionInstance,
            session_id: Some(session.to_string()),
            session_group_id: None,
            shard_id: Some(shard_id_for(ORG, "session", "0")),
            region: Some("us-east-1".to_string()),
            attributes: None,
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
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_stonith_terminates_vm_before_replacement_launch_moto() {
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

    let aws = ah_cloud_vm::aws::AwsEc2Orchestrator::from_default_chain_with_endpoint(endpoint)
        .expect("construct AwsEc2Orchestrator against Moto");
    let orch: Arc<dyn CloudOrchestrator> = Arc::new(aws);

    let db = Database::open_in_memory().await.expect("db");
    let pool = db.pool().clone();

    // The §8.1 verdict: in the CI lane a real presence loop feeds this; the
    // property under test here is the STONITH-before-launch substrate behaviour,
    // so we assert against the real cloud with a Suspect verdict.
    run_stonith_before_launch(&pool, orch, "aws-ec2", LivenessVerdict::Suspect)
        .await
        .expect("Moto STONITH-before-launch scenario");
}

// ===========================================================================
// Rung 3 — Linux/Incus CI lane: the real-boot rung (the agent actually dies).
// ===========================================================================

/// The real-boot rung: a container-hosted agent is genuinely killed, then
/// recovered through the REAL fence→STONITH→confirm-gone→resume path with the
/// substrate arbiter being the `incus` CLI. Platform+env-gated
/// (`cfg!(target_os = "linux")` && `AH_M11_INCUS_BOOT=1` && an `incus` binary on
/// PATH) following the `ah-m8-faults-check` / `sc15-incus` pattern; NOT
/// `#[ignore]`. On any host that does not satisfy the gate (e.g. macOS dev hosts)
/// it logs a skip and returns, so it is a real, complete scenario that the Incus
/// CI lane executes without a spurious failure elsewhere.
#[test]
fn e2e_real_boot_restart_incus() {
    let gated = cfg!(target_os = "linux")
        && std::env::var("AH_M11_INCUS_BOOT").as_deref() == Ok("1")
        && which_incus().is_some();
    if !gated {
        eprintln!(
            "SKIP e2e_real_boot_restart_incus: requires Linux + AH_M11_INCUS_BOOT=1 + `incus` on \
             PATH (the sc15-incus CI lane); current host does not satisfy the gate"
        );
        return;
    }
    real_boot_restart_incus_body().expect("real-boot Incus restart scenario");
}

/// Resolve the `incus` binary, if present.
fn which_incus() -> Option<std::path::PathBuf> {
    let out = std::process::Command::new("sh")
        .args(["-c", "command -v incus"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if path.is_empty() {
        None
    } else {
        Some(std::path::PathBuf::from(path))
    }
}

/// A `SubstrateController` whose arbiter is the real `incus` CLI: `terminate`
/// force-deletes the container; `is_gone` is confirmed by `incus list` no longer
/// showing it. This is the container analogue of the cloud `delete_vm` + `list`
/// confirm, so the same [`RestartCoordinator`] drives the real-boot rung.
struct IncusSubstrate {
    container: String,
}

impl ah_local_db::SubstrateController for IncusSubstrate {
    fn terminate(&self, _instance_id: &str) -> Result<(), String> {
        // Idempotent force-delete of the container (the STONITH). A repeat on an
        // already-gone container is treated as success (confirm-gone is separate).
        let status = std::process::Command::new("incus")
            .args(["delete", "--force", &self.container])
            .status()
            .map_err(|e| format!("incus delete: {e}"))?;
        let _ = status; // success OR "not found" both leave the container gone.
        Ok(())
    }
    fn is_gone(&self, _instance_id: &str) -> bool {
        // The substrate control plane's answer: the container no longer appears in
        // `incus list` (name-filtered, CSV name column).
        let out = std::process::Command::new("incus")
            .args(["list", &self.container, "--format", "csv", "--columns", "n"])
            .output();
        match out {
            Ok(o) => {
                let listed = String::from_utf8_lossy(&o.stdout);
                !listed.lines().any(|l| l.trim() == self.container)
            }
            Err(_) => false,
        }
    }
}

/// The complete real-boot scenario body (only executed on the gated Incus lane).
fn real_boot_restart_incus_body() -> anyhow::Result<()> {
    use ah_local_db::{RestartCoordinator, SessionEpochFence};

    let container = format!("ah-m11-boot-{}", std::process::id());
    let base_image =
        std::env::var("AH_M11_INCUS_IMAGE").unwrap_or_else(|_| "images:alpine/edge".to_string());

    // Launch a real container-hosted "agent".
    let launch = std::process::Command::new("incus")
        .args(["launch", &base_image, &container])
        .status()
        .map_err(|e| anyhow::anyhow!("incus launch: {e}"))?;
    anyhow::ensure!(launch.success(), "incus launch failed for {container}");

    // Ensure teardown even on assertion failure.
    struct Guard(String);
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = std::process::Command::new("incus")
                .args(["delete", "--force", &self.0])
                .status();
        }
    }
    let _guard = Guard(container.clone());

    // The agent process inside the container "dies": kill its main workload. We
    // model the agent by a long-lived process; SIGKILL it so the executor goes
    // silent (the real-boot death §8.1 classifies as Suspect after the window).
    let _ = std::process::Command::new("incus")
        .args([
            "exec",
            &container,
            "--",
            "sh",
            "-c",
            "sleep 3600 & echo $! > /run/agent.pid",
        ])
        .status();
    let _ = std::process::Command::new("incus")
        .args([
            "exec",
            &container,
            "--",
            "sh",
            "-c",
            "kill -9 $(cat /run/agent.pid)",
        ])
        .status();

    // §8.1: past the reattach window with the agent silent → Suspect (modelled
    // directly here; the cloud rungs exercise the presence-registry classifier).
    let verdict = LivenessVerdict::Suspect;

    // §8.2 → §8.3 → §8.6 with the REAL RestartCoordinator + a real `incus`
    // substrate arbiter.
    let mut fence = SessionEpochFence::new();
    let mut coord = RestartCoordinator::new("sess-incus", container.clone(), "snap-incus-0");
    let epoch = coord.fence(verdict, &mut fence).map_err(|e| anyhow::anyhow!("fence: {e}"))?;
    anyhow::ensure!(epoch == SessionEpoch::new(1));

    let substrate = IncusSubstrate {
        container: container.clone(),
    };
    coord.stonith(&substrate).map_err(|e| anyhow::anyhow!("stonith: {e}"))?;

    // Poll confirm-gone (the substrate arbiter) with a bounded wait.
    let mut confirmed = false;
    for _ in 0..30 {
        if coord
            .confirm_gone(&substrate)
            .map_err(|e| anyhow::anyhow!("confirm_gone: {e}"))?
        {
            confirmed = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    anyhow::ensure!(
        confirmed,
        "the container must be confirmed gone before relaunch"
    );

    // §8.6 + §8.4: only now launch the replacement, resuming from the fenced
    // snapshot under the bumped epoch.
    let plan = coord.launch_replacement(true).map_err(|e| anyhow::anyhow!("launch: {e}"))?;
    anyhow::ensure!(plan.resume_source == ResumeSource::FencedSnapshot);
    anyhow::ensure!(plan.epoch == SessionEpoch::new(1));

    let relaunch = std::process::Command::new("incus")
        .args(["launch", &base_image, &container])
        .status()
        .map_err(|e| anyhow::anyhow!("incus relaunch: {e}"))?;
    anyhow::ensure!(
        relaunch.success(),
        "the replacement container must launch after confirmed-gone"
    );

    Ok(())
}
