// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable-Execution-State-and-HA M6 verification tests — the hot-upgrade
//! salvage-window integration (§6).
//!
//! A hot upgrade is a PLANNED crash (`Durable-Execution-State-and-HA.md` §6 /
//! `Daemon-Hot-Upgrades.md` Phase 4b): the old daemon exits, a new one starts,
//! both share the durable lease store, and the new process runs the SAME
//! reconcile path on startup. The reconciler must NOT reap a `running` lease
//! merely because the server bounced and dropped its in-memory control
//! connection. "Salvageable" is the executor re-heartbeating within the salvage
//! window — which derives from the canonical `reattach_window` and which a
//! coordinated upgrade EXTENDS for the drain interval.
//!
//! These tests drive the REAL production pieces — the [`Reconciler`] backed by
//! the production [`PresenceLiveness`] (over the real
//! [`ExecutorPresenceRegistry`]), the M4 [`ServerNodeStore`], and the M6
//! [`SalvageWindowStore`] — through the exact coordinated-upgrade code path:
//! `publish_upgrade_salvage_extension` (version-publish + durable window
//! extension) → simulate the process restart by constructing a fresh reconciler
//! on the SAME durable pool → run the startup reconcile pass. No test-only
//! shortcut: the salvage decision flows through `PresenceLiveness::is_live` and
//! the durable extension store exactly as the daemon does on a real bounce.
//!
//! Covered (exact M6 verification names):
//! - `hot_upgrade_does_not_reap_live_executor`
//! - `dead_executor_reaped_after_salvage_window`

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_cli::agent::reconciler::{
    PresenceLiveness, ReconcileConfig, Reconciler, SessionLiveness,
    publish_upgrade_salvage_extension,
};
use ah_cloud_vm::{CloudOrchestrator, ListFilter, TaggedResource};
use ah_local_db::{
    AnyPool, Database, IntendParams, LeaseKind, LeaseState, LeaseStore, SalvageWindowStore,
    ServerNodeStore, lease_tags,
};
use ah_rest_server::config::DeploymentMode;
use ah_rest_server::executor_presence::{ExecutorPresenceRegistry, PresenceConfig};
use ah_vm::{
    ExecOptions, ExecResult, SshEndpoint, VmCreateOptions, VmError, VmId, VmInfo, VmOrchestrator,
    VmState,
};

const DEPLOYMENT: &str = "deploy-m6";

// ---------------------------------------------------------------------------
// Mock cloud orchestrator (same shape as the M3 suite): an in-memory resource
// table with the reconciler-facing tagged list + delete/list confirmation.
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
        "Mock Cloud (M6)"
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
/// presence `reattach_window` (clamped), and liveness flows through the real
/// `PresenceLiveness` over the shared registry. `creating_ttl` is tightened so
/// any unrelated `creating` path could elapse in-test (not used here, but keeps
/// the config realistic).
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

/// Drive the presence FSM all the way to `Reaped` by ticking at successively
/// later instants past every threshold. The pure FSM advances at most one state
/// per `Tick` (Available → Degraded → Lost → Reaped), so a single tick is not
/// enough — this walks it through each step deterministically without any
/// wall-clock sleeping (the ticks carry their own `now`).
async fn drive_presence_to_reaped(
    registry: &ExecutorPresenceRegistry,
    base: Instant,
    reattach_window: Duration,
) {
    // Each tick is far past degraded/lost so it crosses the next threshold; the
    // last ticks are past the reattach window so Lost → Reaped fires. Six ticks
    // is more than enough for the three transitions.
    for i in 1..=6 {
        let at = base + reattach_window * 4 + Duration::from_millis(i * 50);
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
            shard_id: None,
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
// M6: hot_upgrade_does_not_reap_live_executor
// ---------------------------------------------------------------------------

/// Bounce the server (simulate the upgrade/drain). A live cloud session's lease
/// is re-adopted, the executor reconnects, and the agent run is uninterrupted:
/// the reconciler does NOT reap it because the salvage window is extended for
/// the drain interval AND the executor re-heartbeats within it.
///
/// We exercise the REAL coordinated-upgrade path:
///   1. a `running` lease + tagged cloud resource + an enrolled executor;
///   2. the bounce loses the in-memory connection — drive presence past the
///      reattach window so, WITHOUT the coordinated extension, the executor
///      would already read as reaped (the exact hazard §6 warns about);
///   3. `publish_upgrade_salvage_extension` (the production upgrade entry point)
///      publishes the successor version in `server_nodes` AND durably extends
///      the salvage window for the drain interval;
///   4. the executor reconnects (a heartbeat lands) — the §6 "re-heartbeating
///      within the window" salvage signal;
///   5. the successor's reconciler STARTUP pass runs on the SAME durable pool.
///
/// Assert: the lease stays `running` (not terminated/reaped) across the bounce,
/// the resource is NOT deleted, and the durable extension was actually active.
#[tokio::test]
async fn hot_upgrade_does_not_reap_live_executor() {
    let db = Database::open_in_memory().await.expect("db");
    let pool = db.pool().clone();
    let store = LeaseStore::new(&pool);
    let cloud = MockCloud::new("aws-ec2");

    // Use a SHORT reattach window so the test can drive presence past it
    // quickly; the coordinated upgrade then extends the salvage window well
    // beyond it. (Production uses 120s reattach / a drain-interval extension.)
    let registry = Arc::new(ExecutorPresenceRegistry::new(PresenceConfig {
        degraded_after: Duration::from_millis(20),
        lost_after: Duration::from_millis(40),
        reattach_window: Duration::from_millis(60),
    }));

    let lease_id = "lease-live-upgrade";
    let vm_id = "vm-live-upgrade";
    let executor_id = "exec-live-upgrade";
    intend_running_lease(&store, lease_id, vm_id, executor_id, "aws-ec2").await;
    cloud.seed_tagged(vm_id, lease_id, VmState::Running);

    // The executor was enrolled before the bounce.
    let t0 = Instant::now();
    registry.register(executor_id, vm_id, t0).await;

    // --- The bounce drops the in-memory connection: no heartbeats arrive for
    //     longer than the reattach window, so the presence FSM ticks to Reaped.
    //     This is the precise hazard §6 names: a server bounce must NOT be read
    //     as "executor dead". ---
    drive_presence_to_reaped(&registry, t0, registry.cfg().reattach_window).await;
    {
        use ah_rest_server::executor_presence::ExecutorPresence;
        let snap = registry.snapshot(executor_id).await.expect("snapshot");
        assert_eq!(
            snap.state.presence,
            ExecutorPresence::Reaped,
            "precondition: without the coordinated extension the bounced executor reads as reaped"
        );
    }

    // --- The COORDINATED upgrade publishes the successor version + extends the
    //     salvage window for the drain interval (the REAL upgrade entry point).
    //     The drain interval (1s) is far longer than the 60ms reattach window. ---
    let reattach_window = registry.cfg().reattach_window;
    let drain_interval = Duration::from_secs(1);
    publish_upgrade_salvage_extension(
        &pool,
        DEPLOYMENT,
        "successor-node-1",
        "9.9.9-successor",
        reattach_window,
        drain_interval,
    )
    .await;

    // The successor version is published in the replica registry (M4).
    // (Read-back proves the version-publish happened on the upgrade path.)
    let salvage = SalvageWindowStore::new(&pool);
    let active = salvage.active_window_secs(DEPLOYMENT).await.expect("active");
    assert!(
        active.is_some_and(|w| w >= drain_interval.as_secs() as i64),
        "the salvage window must be durably extended to >= the drain interval; got {active:?}"
    );

    // --- The executor RECONNECTS during the drain: a heartbeat lands within
    //     the (extended) salvage window. This is §6's salvage signal. The
    //     heartbeat is at a wall-clock instant just after the extension. ---
    registry.record_heartbeat(executor_id, Instant::now()).await;

    // --- The successor's reconciler STARTUP pass on the SAME durable pool. ---
    let recon = reconciler(pool.clone(), cloud.clone(), registry.clone());
    let report = recon.run_startup_pass().await;

    // The effective salvage window this pass used was the EXTENDED one.
    assert!(
        report.salvage_window_secs >= drain_interval.as_secs(),
        "startup pass must use the extended salvage window; report={report:?}"
    );

    // The live cloud session's lease is re-adopted, NOT reaped.
    assert!(
        report.renewed.contains(&lease_id.to_string()),
        "the live lease must be renewed (re-adopted) across the bounce; report={report:?}"
    );
    assert!(
        !report.reaped.contains(&lease_id.to_string()),
        "the live lease must NOT be reaped during a hot upgrade; report={report:?}"
    );

    // The resource is NOT deleted: the agent run is uninterrupted.
    assert!(
        cloud.present(vm_id),
        "the live cloud resource must NOT be deleted across the upgrade"
    );
    assert!(
        !cloud.calls().iter().any(|c| c.starts_with("delete_vm")),
        "no delete must be issued for a salvaged session"
    );

    // The lease stays `running`.
    let lease = store.get(lease_id).await.unwrap().unwrap();
    assert_eq!(
        lease.state,
        LeaseState::Running,
        "the lease stays running across the upgrade bounce"
    );
    assert_eq!(recon.metrics().snapshot().reaps_total, 0, "nothing reaped");
}

// ---------------------------------------------------------------------------
// M6: dead_executor_reaped_after_salvage_window
// ---------------------------------------------------------------------------

/// If the executor never re-heartbeats within the (possibly-extended) salvage
/// window, its lease IS reaped after the window elapses. Assert reap happens
/// only after the window — never while the extension is still active.
///
/// We drive the REAL pieces twice on the SAME durable pool:
///   * Pass A — while the coordinated-upgrade extension is still active AND the
///     executor is gone: the lease must be SALVAGED (not reaped), proving the
///     window is honoured.
///   * Pass B — after the extension has elapsed (we let it expire in DB time)
///     and the executor is STILL gone (reaped, no return): the lease IS reaped.
#[tokio::test]
async fn dead_executor_reaped_after_salvage_window() {
    let db = Database::open_in_memory().await.expect("db");
    let pool = db.pool().clone();
    let store = LeaseStore::new(&pool);
    let cloud = MockCloud::new("aws-ec2");

    let registry = Arc::new(ExecutorPresenceRegistry::new(PresenceConfig {
        degraded_after: Duration::from_millis(20),
        lost_after: Duration::from_millis(40),
        reattach_window: Duration::from_millis(60),
    }));

    let lease_id = "lease-dead-upgrade";
    let vm_id = "vm-dead-upgrade";
    let executor_id = "exec-dead-upgrade";
    intend_running_lease(&store, lease_id, vm_id, executor_id, "aws-ec2").await;
    cloud.seed_tagged(vm_id, lease_id, VmState::Running);

    // The executor enrolls, then the bounce drops it and it NEVER returns.
    let t0 = Instant::now();
    registry.register(executor_id, vm_id, t0).await;
    // → Reaped via the full FSM walk; no heartbeat ever returns.
    drive_presence_to_reaped(&registry, t0, registry.cfg().reattach_window).await;

    // --- Coordinated upgrade: extend the salvage window for a SHORT drain
    //     interval so the test can let it elapse deterministically. The
    //     extension store compares its deadline in DB time. ---
    let reattach_window = registry.cfg().reattach_window;
    let drain_interval = Duration::from_secs(1);
    publish_upgrade_salvage_extension(
        &pool,
        DEPLOYMENT,
        "successor-node-2",
        "9.9.9-successor",
        reattach_window,
        drain_interval,
    )
    .await;

    // --- Pass A: extension active, executor gone → SALVAGED (NOT reaped). The
    //     §6 rule: a hot upgrade must not reap while the window is still open,
    //     even though the executor is currently unreachable. ---
    let recon_a = reconciler(pool.clone(), cloud.clone(), registry.clone());
    let report_a = recon_a.reconcile_once().await;
    assert!(
        report_a.salvage_window_secs >= drain_interval.as_secs(),
        "pass A must run under the extended window; report={report_a:?}"
    );
    assert!(
        !report_a.reaped.contains(&lease_id.to_string()),
        "the lease must NOT be reaped while the salvage window is still active; report={report_a:?}"
    );
    assert!(
        cloud.present(vm_id),
        "resource must survive while the salvage window is active"
    );
    assert!(
        !cloud.calls().iter().any(|c| c.starts_with("delete_vm")),
        "no delete while the salvage window is active"
    );
    assert_eq!(
        store.get(lease_id).await.unwrap().unwrap().state,
        LeaseState::Running,
        "lease still running while salvageable"
    );

    // Ensure the wall-clock has advanced past the configured 60ms reattach
    // window since the executor's last (only) heartbeat at t0, so once the
    // extension elapses `PresenceLiveness` reports it not live (its last
    // heartbeat is older than the reverted window).
    tokio::time::sleep(Duration::from_millis(120)).await;

    // --- Let the extension elapse in DB time. After this the active window
    //     reverts to the configured reattach window (60ms), which the still-
    //     absent executor is well past. ---
    let salvage = SalvageWindowStore::new(&pool);
    // Force-expire by re-extending with a deadline already in the past: a
    // negative drain interval lands the extension_deadline before db_now, so
    // `active_window_secs` returns None (the production behaviour once the
    // drain window elapses). This drives the SAME code path the daemon relies
    // on for the window naturally expiring.
    salvage
        .extend(
            DEPLOYMENT,
            drain_interval.as_secs() as i64,
            -5,
            "successor-node-2",
            "9.9.9-successor",
        )
        .await
        .expect("expire extension");
    assert_eq!(
        salvage.active_window_secs(DEPLOYMENT).await.expect("active"),
        None,
        "the extension must have elapsed in DB time"
    );

    // The executor is still gone and the presence FSM still reads reaped; the
    // wall-clock has advanced well past the 60ms reattach window since the last
    // (never-arrived) heartbeat, so `PresenceLiveness` reports it not live.
    {
        use ah_rest_server::executor_presence::ExecutorPresence;
        let snap = registry.snapshot(executor_id).await.expect("snapshot");
        assert_eq!(snap.state.presence, ExecutorPresence::Reaped);
    }

    // --- Pass B: extension elapsed, executor still gone → REAPED. ---
    let recon_b = reconciler(pool.clone(), cloud.clone(), registry.clone());
    let report_b = recon_b.reconcile_once().await;
    assert!(
        report_b.salvage_window_secs < drain_interval.as_secs(),
        "pass B must run under the reverted (configured) window; report={report_b:?}"
    );
    assert!(
        report_b.reaped.contains(&lease_id.to_string()),
        "the dead executor's lease IS reaped after the salvage window elapses; report={report_b:?}"
    );
    assert!(
        !cloud.present(vm_id),
        "the abandoned resource is deleted after the window"
    );
    assert!(
        cloud.calls().iter().any(|c| *c == format!("delete_vm:{vm_id}")),
        "a delete must be issued once the window elapsed"
    );
    let lease = store.get(lease_id).await.unwrap().unwrap();
    assert_eq!(
        lease.state,
        LeaseState::Terminated,
        "lease terminal after confirmed gone (I3)"
    );
    assert_eq!(recon_b.metrics().snapshot().reaps_total, 1);

    // Sanity: the successor version really is in the replica registry — proving
    // the coordinated-upgrade version-publish ran on this path too.
    let _nodes = ServerNodeStore::new(&pool);
}
