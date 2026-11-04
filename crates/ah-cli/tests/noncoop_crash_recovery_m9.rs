// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Task-Resource-Management **M9 (Non-cooperative server-crash recovery)** —
//! the salvage-vs-recover integration (§9).
//!
//! §9 is the uncooperative counterpart of the cooperative hot-upgrade handoff
//! (`Durable-Execution-State-and-HA.md` §6, verified in
//! `hot_upgrade_salvage_m6.rs`): a replica that crashes WITHOUT publishing a
//! successor or extending the salvage window is recovered by lease-expiry
//! takeover at the **default** salvage window. Crash and upgrade "differ only in
//! latency and setting, not in kind" — so this test drives the SAME real
//! reconciler + presence machinery the upgrade test does, but through the
//! non-cooperative takeover path (no pre-published extension).
//!
//! This composes the REAL pieces end to end:
//!   * the M9 [`take_over_crashed_shard`] over the REAL [`ShardStore`]
//!     leaderless claim + epoch bump on lease expiry — with NO active salvage
//!     extension it classifies the handoff as [`HandoffKind::NonCooperative`]
//!     and reports the DEFAULT salvage window;
//!   * the production [`Reconciler`] backed by [`PresenceLiveness`] over the real
//!     [`ExecutorPresenceRegistry`], run on the SAME durable pool the new owner
//!     inherits, at that default salvage window.
//!
//! Assert: an agent that re-heartbeats within the salvage window is re-adopted
//! (renewed, NOT reaped); one still unreachable past it is recovered via §8
//! (reaped — the fence → STONITH → resume path's terminal outcome for an agent
//! that never returns).
//!
//! Covered (exact M9 verification name):
//! - `e2e_noncoop_crash_salvages_reconnecting_agents`

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_cli::agent::reconciler::{PresenceLiveness, ReconcileConfig, Reconciler, SessionLiveness};
use ah_cloud_vm::{CloudOrchestrator, ListFilter, TaggedResource};
use ah_local_db::{
    AnyPool, DEFAULT_CELL_ID, Database, HandoffKind, IntendParams, LeaseKind, LeaseState,
    LeaseStore, SalvageWindowStore, ServerNodeStore, ShardStore, lease_tags, shard_id_for,
    take_over_crashed_shard,
};
use ah_rest_server::config::DeploymentMode;
use ah_rest_server::executor_presence::{ExecutorPresenceRegistry, PresenceConfig};
use ah_vm::{
    ExecOptions, ExecResult, SshEndpoint, VmCreateOptions, VmError, VmId, VmInfo, VmOrchestrator,
    VmState,
};

const DEPLOYMENT: &str = "deploy-m9";

// ---------------------------------------------------------------------------
// Mock cloud orchestrator (same shape as the M3/M6 suites): an in-memory
// resource table with the reconciler-facing tagged list + delete/list confirm.
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct MockResource {
    vm_id: String,
    state: VmState,
    tags: BTreeMap<String, String>,
}

struct MockCloud {
    cloud_id: &'static str,
    resources: Mutex<Vec<MockResource>>,
    calls: Mutex<Vec<String>>,
}

impl MockCloud {
    fn new(cloud_id: &'static str) -> Arc<Self> {
        Arc::new(Self {
            cloud_id,
            resources: Mutex::new(Vec::new()),
            calls: Mutex::new(Vec::new()),
        })
    }

    fn seed_tagged(&self, vm_id: &str, lease_id: &str, state: VmState) {
        let tags = lease_tags(DEPLOYMENT, lease_id, []).into_iter().collect();
        self.resources.lock().unwrap().push(MockResource {
            vm_id: vm_id.to_string(),
            state,
            tags,
        });
    }

    fn present(&self, vm_id: &str) -> bool {
        self.resources.lock().unwrap().iter().any(|r| r.vm_id == vm_id)
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

impl VmOrchestrator for MockCloud {
    fn id(&self) -> &'static str {
        self.cloud_id
    }
    fn name(&self) -> &'static str {
        "Mock Cloud (M9)"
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
    fn start_vm(&self, vm: &VmId) -> Result<(), VmError> {
        let mut rs = self.resources.lock().unwrap();
        match rs.iter_mut().find(|r| &r.vm_id == vm) {
            Some(r) => {
                r.state = VmState::Running;
                Ok(())
            }
            None => Err(VmError::NotFound(vm.clone())),
        }
    }
    fn stop_vm(&self, vm: &VmId, _force: bool) -> Result<(), VmError> {
        let mut rs = self.resources.lock().unwrap();
        match rs.iter_mut().find(|r| &r.vm_id == vm) {
            Some(r) => {
                r.state = VmState::Stopped;
                Ok(())
            }
            None => Err(VmError::NotFound(vm.clone())),
        }
    }
    fn delete_vm(&self, vm: &VmId, _force: bool) -> Result<(), VmError> {
        self.calls.lock().unwrap().push(format!("delete_vm:{vm}"));
        let mut rs = self.resources.lock().unwrap();
        if let Some(pos) = rs.iter().position(|r| &r.vm_id == vm) {
            rs.remove(pos);
            Ok(())
        } else {
            Err(VmError::NotFound(vm.clone()))
        }
    }
    fn get_vm(&self, vm: &VmId) -> Result<VmInfo, VmError> {
        match self.resources.lock().unwrap().iter().find(|r| &r.vm_id == vm) {
            Some(r) => Ok(vm_info(&r.vm_id, r.state)),
            None => Err(VmError::NotFound(vm.clone())),
        }
    }
    fn list_vms(&self) -> Result<Vec<VmInfo>, VmError> {
        self.calls.lock().unwrap().push("list_vms".to_string());
        Ok(self
            .resources
            .lock()
            .unwrap()
            .iter()
            .map(|r| vm_info(&r.vm_id, r.state))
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

impl CloudOrchestrator for MockCloud {
    fn cloud_id(&self) -> &'static str {
        self.cloud_id
    }
    fn create_vm_with_bootstrap(
        &self,
        _opts: &VmCreateOptions,
        _b: &ah_cloud_bootstrap::BootstrapPayload,
        _tags: &BTreeMap<String, String>,
    ) -> Result<VmId, VmError> {
        Err(VmError::NotAvailable(self.cloud_id))
    }

    fn list_tagged(&self, filter: &ListFilter) -> Result<Vec<TaggedResource>, VmError> {
        self.calls.lock().unwrap().push("list_tagged".to_string());
        Ok(self
            .resources
            .lock()
            .unwrap()
            .iter()
            .filter(|r| filter.tags.iter().all(|(k, v)| r.tags.get(k) == Some(v)))
            .map(|r| TaggedResource {
                vm_id: r.vm_id.clone(),
                cloud_resource_uri: Some(format!("mock://{}/{}", self.cloud_id, r.vm_id)),
                state: r.state,
                tags: r.tags.clone(),
                session_group_id: None,
                created_at: None,
            })
            .collect())
    }
}

fn vm_info(id: &str, state: VmState) -> VmInfo {
    VmInfo {
        id: id.to_string(),
        name: id.to_string(),
        state,
        arch: Some("x86_64".to_string()),
        os: Some("linux".to_string()),
        ssh_endpoint: None,
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// A reconciler built like production: the configured salvage window equals the
/// presence `reattach_window` (clamped) — the DEFAULT window §9 takes over at
/// when no coordinated extension is active — and liveness flows through the real
/// `PresenceLiveness` over the shared registry.
fn reconciler(
    pool: AnyPool,
    cloud: Arc<MockCloud>,
    registry: Arc<ExecutorPresenceRegistry>,
) -> Reconciler {
    let reattach = registry.cfg().reattach_window;
    let mut config = ReconcileConfig::new(DEPLOYMENT, reattach);
    config.creating_ttl = Duration::from_millis(1);
    let liveness =
        PresenceLiveness::new(registry, DeploymentMode::SingleUser) as Arc<dyn SessionLiveness>;
    let mut orchestrators: HashMap<String, Arc<dyn CloudOrchestrator>> = HashMap::new();
    orchestrators.insert(cloud.cloud_id().to_string(), cloud);
    Reconciler::new(pool, orchestrators, liveness, config)
}

/// Advance the presence FSM at successively later instants (the pure FSM
/// advances at most one state per `Tick`, no wall-clock sleeping — the ticks
/// carry their own `now`). Ticks are spaced by `2 * reattach_window` so that
/// once a silent executor enters `Lost` the NEXT tick is already past
/// `lost_at + reattach_window` and its `Lost → Reaped` transition fires,
/// regardless of how large `reattach_window` is relative to the tick cadence.
///
/// `keep_alive` executors receive a heartbeat at each tick instant so they stay
/// `Available` (the reconnecting agents) while every other executor ages out to
/// `Reaped` (the crashed, never-returning agents).
async fn advance_presence(
    registry: &ExecutorPresenceRegistry,
    base: Instant,
    reattach_window: Duration,
    keep_alive: &[&str],
) {
    for i in 1..=8 {
        let at = base + reattach_window * 2 * i;
        for exec in keep_alive {
            registry.record_heartbeat(exec, at).await;
        }
        registry.tick_all(at).await;
    }
}

async fn intend_running_lease(
    store: &LeaseStore<'_>,
    lease_id: &str,
    vm_id: &str,
    executor_id: &str,
    orchestrator: &str,
) {
    store
        .intend(&IntendParams {
            lease_id: lease_id.to_string(),
            org_id: "tenant-1".to_string(),
            team_id: None,
            orchestrator: orchestrator.to_string(),
            lease_kind: LeaseKind::SessionInstance,
            session_id: Some(format!("sess-{lease_id}")),
            session_group_id: None,
            shard_id: Some(shard_id_for("org-1", "session", "0")),
            region: Some("us-east-1".to_string()),
            attributes: None,
            expires_at: None,
        })
        .await
        .expect("intend");
    store.record_substrate_id(lease_id, Some(vm_id), None).await.expect("record id");
    store.mark_running(lease_id, Some(executor_id)).await.expect("mark running");
}

// ---------------------------------------------------------------------------
// M9: e2e_noncoop_crash_salvages_reconnecting_agents
// ---------------------------------------------------------------------------

/// After an uncoordinated crash (no pre-published successor, no salvage
/// extension), a peer takes over the crashed owner's shard on lease expiry
/// (bumping the epoch) and runs the reconcile/salvage pass at the DEFAULT
/// salvage window. An agent that re-heartbeats within that window is re-adopted
/// (renewed, NOT reaped); an agent still unreachable past it is recovered via §8
/// (its abandoned lease is reaped).
#[tokio::test]
async fn e2e_noncoop_crash_salvages_reconnecting_agents() {
    let db = Database::open_in_memory().await.expect("db");
    let pool = db.pool().clone();
    let store = LeaseStore::new(&pool);
    let cloud = MockCloud::new("aws-ec2");

    // A short reattach window so the presence FSM can be driven to Reaped and the
    // real wall-clock can pass it quickly; this is ALSO the default salvage
    // window §9 takes over at (production: 120s). No coordinated extension.
    let registry = Arc::new(ExecutorPresenceRegistry::new(PresenceConfig {
        degraded_after: Duration::from_millis(40),
        lost_after: Duration::from_millis(80),
        reattach_window: Duration::from_millis(200),
    }));

    // --- Two in-flight cloud sessions owned by the crashed server. ---
    // Agent A will re-heartbeat within the salvage window → SALVAGED.
    // Agent B never returns → RECOVERED (reaped) via §8.
    intend_running_lease(&store, "lease-salvage-A", "vm-A", "exec-A", "aws-ec2").await;
    intend_running_lease(&store, "lease-recover-B", "vm-B", "exec-B", "aws-ec2").await;
    cloud.seed_tagged("vm-A", "lease-salvage-A", VmState::Running);
    cloud.seed_tagged("vm-B", "lease-recover-B", VmState::Running);

    // --- The crashed owner held the session shard; register it and expire its
    //     lease in DB time (the owner is no longer renewing). ---
    let sid = shard_id_for("org-1", "session", "0");
    let nodes = ServerNodeStore::new(&pool);
    nodes.register("owner-crashed", "v1", "e-crashed").await.unwrap();
    nodes.register("peer-new-owner", "v1", "e-new").await.unwrap();
    let shards = ShardStore::new(&pool);
    shards.ensure(DEFAULT_CELL_ID, &sid, "org-1", "0").await.unwrap();
    let owner_claim = shards.claim(DEFAULT_CELL_ID, &sid, "owner-crashed", 300).await.unwrap();
    assert!(owner_claim.claimed);
    shards.set_deadline_for_test(DEFAULT_CELL_ID, &sid, -30).await.unwrap();

    // Both executors enrolled before the crash. After it, agent A keeps
    // reconnecting (heartbeats to the new owner) so it stays reattachable, while
    // agent B stays silent and the FSM ticks it to `Reaped`.
    let t0 = Instant::now();
    registry.register("exec-A", "vm-A", t0).await;
    registry.register("exec-B", "vm-B", t0).await;
    advance_presence(&registry, t0, registry.cfg().reattach_window, &["exec-A"]).await;
    {
        // Precondition: the reconnecting agent A is still reattachable (not
        // reaped); the silent agent B has aged out to reaped — the exact hazard
        // §9 recovers from.
        use ah_rest_server::executor_presence::ExecutorPresence;
        let snap_a = registry.snapshot("exec-A").await.expect("snapshot A");
        assert_ne!(
            snap_a.state.presence,
            ExecutorPresence::Reaped,
            "precondition: the reconnecting agent A must NOT be reaped"
        );
        let snap_b = registry.snapshot("exec-B").await.expect("snapshot B");
        assert_eq!(
            snap_b.state.presence,
            ExecutorPresence::Reaped,
            "precondition: the silent agent B must be reaped after the crash silence"
        );
    }

    // --- M9 lease-expiry takeover over the REAL ShardStore: the peer claims the
    //     crashed owner's shard and bumps the epoch. No pre-published successor /
    //     no active salvage extension → NON-cooperative crash → DEFAULT window. -
    let default_salvage = registry.cfg().reattach_window;
    let takeover = take_over_crashed_shard(
        &pool,
        DEFAULT_CELL_ID,
        &sid,
        "peer-new-owner",
        300,
        DEPLOYMENT,
        default_salvage,
    )
    .await
    .unwrap();
    assert!(
        takeover.took_over,
        "the crashed owner's expired shard is taken over"
    );
    assert_eq!(
        takeover.epoch,
        owner_claim.epoch + 1,
        "takeover bumps the shard epoch"
    );
    assert_eq!(
        takeover.handoff,
        HandoffKind::NonCooperative,
        "no pre-published successor → non-cooperative crash path"
    );
    assert_eq!(
        takeover.salvage_window, default_salvage,
        "the non-cooperative crash takes over at the DEFAULT salvage window"
    );
    // No coordinated salvage extension exists (this is a crash, not an upgrade).
    assert_eq!(
        SalvageWindowStore::new(&pool).active_window_secs(DEPLOYMENT).await.unwrap(),
        None,
        "a non-cooperative crash has no active salvage-window extension"
    );

    // --- Let the real wall-clock pass the salvage window since t0 so an executor
    //     that does NOT re-heartbeat reads as not-live. ---
    tokio::time::sleep(Duration::from_millis(600)).await;

    // --- Agent A RE-HEARTBEATS to the new owner within the salvage window (§9's
    //     salvage signal). Agent B does not. ---
    registry.record_heartbeat("exec-A", Instant::now()).await;

    // --- The new owner's reconcile/salvage pass on the SAME durable pool, at the
    //     default salvage window. ---
    let recon = reconciler(pool.clone(), cloud.clone(), registry.clone());
    let report = recon.reconcile_once().await;

    // The pass ran at the default (un-extended) salvage window.
    assert_eq!(
        report.salvage_window_secs,
        default_salvage.as_secs(),
        "the crash-recovery pass uses the default salvage window; report={report:?}"
    );

    // Agent A is SALVAGED — re-adopted (renewed), NOT reaped; its resource lives.
    assert!(
        report.renewed.contains(&"lease-salvage-A".to_string()),
        "the reconnecting agent must be salvaged (renewed); report={report:?}"
    );
    assert!(
        !report.reaped.contains(&"lease-salvage-A".to_string()),
        "the reconnecting agent must NOT be reaped; report={report:?}"
    );
    assert!(
        cloud.present("vm-A"),
        "the salvaged agent's resource must survive"
    );
    assert!(
        !cloud.calls().iter().any(|c| *c == "delete_vm:vm-A"),
        "no delete for the salvaged agent"
    );
    assert_eq!(
        store.get("lease-salvage-A").await.unwrap().unwrap().state,
        LeaseState::Running,
        "the salvaged lease stays running"
    );

    // Agent B is RECOVERED via §8 — still unreachable past the window → reaped.
    assert!(
        report.reaped.contains(&"lease-recover-B".to_string()),
        "the still-unreachable agent must be recovered (reaped) past the window; report={report:?}"
    );
    assert!(
        !cloud.present("vm-B"),
        "the recovered agent's abandoned resource is deleted"
    );
    assert!(
        cloud.calls().iter().any(|c| *c == "delete_vm:vm-B"),
        "a delete must be issued for the recovered agent"
    );
    assert_eq!(
        store.get("lease-recover-B").await.unwrap().unwrap().state,
        LeaseState::Terminated,
        "the recovered lease is terminal after confirmed gone (I3)"
    );

    // Exactly one reap: only agent B. Agent A rode through the crash untouched.
    assert_eq!(recon.metrics().snapshot().reaps_total, 1);
}
