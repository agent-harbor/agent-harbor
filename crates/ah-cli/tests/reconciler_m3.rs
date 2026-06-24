// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable-Execution-State-and-HA M3 verification tests.
//!
//! These drive the [`Reconciler`] against a MOCK cloud adapter (a
//! `CloudOrchestrator` backed by an in-memory resource table that supports
//! the reconciler-facing tagged `list_tagged`, plus `delete_vm`/`stop_vm`/
//! `start_vm`/`list_vms`) so the §3 reconcile/reaper rules are exercised
//! with real assertions and no network / cloud bill.
//!
//! Covered (exact M3 verification names):
//! - `reaper_terminates_orphan_after_crash`
//! - `reaper_skips_live_session`
//! - `reaper_marks_failed_create_without_resource`
//! - `reaper_idempotent_across_restarts`
//! - `managed_executor_host_stop_start_reconciles`
//! - plus a focused unknown-resource quarantine test.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_cli::agent::reconciler::{ReconcileConfig, Reconciler, SessionLiveness};
use ah_cloud_vm::{CloudOrchestrator, ListFilter, TaggedResource};
use ah_local_db::{
    AnyPool, Database, EnqueueOp, IdentityTuple, InstanceLease, IntendParams, LeaseKind,
    LeaseState, LeaseStore, OpState, OperationsStore, lease_tags,
};
use ah_vm::{
    ExecOptions, ExecResult, SshEndpoint, VmCreateOptions, VmError, VmId, VmInfo, VmOrchestrator,
    VmState,
};
use async_trait::async_trait;

const DEPLOYMENT: &str = "deploy-m3";

// ---------------------------------------------------------------------------
// Mock cloud orchestrator with a tagged list + stop/start lifecycle
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct MockResource {
    vm_id: String,
    state: VmState,
    tags: BTreeMap<String, String>,
    /// Provider-reported creation time (RFC-3339), when seeded. Used by the
    /// restore-runbook path; `None` for the ordinary M3 reconcile tests.
    created_at: Option<String>,
}

struct MockCloud {
    cloud_id: &'static str,
    resources: Mutex<Vec<MockResource>>,
    /// Ordered log of substrate ops (for assertions).
    calls: Mutex<Vec<String>>,
    /// When true, `list_tagged` returns StateUnknown (adapter exit 47).
    unknown: Mutex<bool>,
}

impl MockCloud {
    fn new(cloud_id: &'static str) -> Arc<Self> {
        Arc::new(Self {
            cloud_id,
            resources: Mutex::new(Vec::new()),
            calls: Mutex::new(Vec::new()),
            unknown: Mutex::new(false),
        })
    }

    /// Seed a resource as if a `create` ran (tagged with the lease id +
    /// owner, exactly as the M2 launcher would have stamped it).
    fn seed_tagged(&self, vm_id: &str, lease_id: &str, state: VmState) {
        let tags = lease_tags(DEPLOYMENT, lease_id, []).into_iter().collect();
        self.resources.lock().unwrap().push(MockResource {
            vm_id: vm_id.to_string(),
            state,
            tags,
            created_at: None,
        });
    }

    /// Seed a resource that carries our owner tag but NO lease (an unknown
    /// resource the quarantine discipline applies to).
    fn seed_owner_only(&self, vm_id: &str, state: VmState) {
        let mut tags = BTreeMap::new();
        tags.insert("ah-owner".to_string(), DEPLOYMENT.to_string());
        self.resources.lock().unwrap().push(MockResource {
            vm_id: vm_id.to_string(),
            state,
            tags,
            created_at: None,
        });
    }

    fn present(&self, vm_id: &str) -> bool {
        self.resources.lock().unwrap().iter().any(|r| r.vm_id == vm_id)
    }

    fn state_of(&self, vm_id: &str) -> Option<VmState> {
        self.resources
            .lock()
            .unwrap()
            .iter()
            .find(|r| r.vm_id == vm_id)
            .map(|r| r.state)
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn set_unknown(&self, v: bool) {
        *self.unknown.lock().unwrap() = v;
    }
}

impl VmOrchestrator for MockCloud {
    fn id(&self) -> &'static str {
        self.cloud_id
    }
    fn name(&self) -> &'static str {
        "Mock Cloud (M3)"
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
        self.calls.lock().unwrap().push(format!("start_vm:{vm}"));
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
        self.calls.lock().unwrap().push(format!("stop_vm:{vm}"));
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
        match self.state_of(vm) {
            Some(state) => Ok(vm_info(vm, state)),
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
        if *self.unknown.lock().unwrap() {
            return Err(VmError::StateUnknown(
                "mock: state unknown (exit 47)".to_string(),
            ));
        }
        Ok(self
            .resources
            .lock()
            .unwrap()
            .iter()
            // AND-combined tag filter, exactly like the protocol §3.4 list.
            .filter(|r| filter.tags.iter().all(|(k, v)| r.tags.get(k) == Some(v)))
            .map(|r| TaggedResource {
                vm_id: r.vm_id.clone(),
                cloud_resource_uri: Some(format!("mock://{}/{}", self.cloud_id, r.vm_id)),
                state: r.state,
                tags: r.tags.clone(),
                session_group_id: None,
                created_at: r.created_at.clone(),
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
// Liveness stub
// ---------------------------------------------------------------------------

/// Liveness driven by an explicit allow-set of live executor ids.
struct StubLiveness {
    live: Mutex<Vec<String>>,
}
impl StubLiveness {
    fn new(live: &[&str]) -> Arc<Self> {
        Arc::new(Self {
            live: Mutex::new(live.iter().map(|s| s.to_string()).collect()),
        })
    }
}
#[async_trait]
impl SessionLiveness for StubLiveness {
    async fn is_live(&self, lease: &InstanceLease, _salvage_window: Duration) -> bool {
        match lease.executor_id.as_deref() {
            Some(e) => self.live.lock().unwrap().iter().any(|x| x == e),
            None => false,
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn config() -> ReconcileConfig {
    let mut c = ReconcileConfig::new(DEPLOYMENT, Duration::from_secs(120));
    // Tight thresholds so the quarantine test can elapse min-age in-test.
    c.creating_ttl = Duration::from_millis(1);
    c.quarantine_min_age = Duration::from_millis(1);
    c.quarantine_min_scans = 2;
    c
}

fn reconciler(
    pool: AnyPool,
    cloud: Arc<MockCloud>,
    liveness: Arc<dyn SessionLiveness>,
    config: ReconcileConfig,
) -> Reconciler {
    let mut orchestrators: HashMap<String, Arc<dyn CloudOrchestrator>> = HashMap::new();
    orchestrators.insert(cloud.cloud_id().to_string(), cloud);
    Reconciler::new(pool, orchestrators, liveness, config)
}

async fn intend_lease(store: &LeaseStore<'_>, lease_id: &str, kind: LeaseKind, orchestrator: &str) {
    store
        .intend(&IntendParams {
            lease_id: lease_id.to_string(),
            tenant_id: "tenant-1".to_string(),
            team_id: "org-1".to_string(),
            orchestrator: orchestrator.to_string(),
            lease_kind: kind,
            session_id: Some(format!("sess-{lease_id}")),
            session_group_id: None,
            shard_id: None,
            region: Some("us-east-1".to_string()),
            attributes: None,
        })
        .await
        .expect("intend");
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// M3: simulate create-then-crash — a `creating` lease and a REAL resource
/// tagged with that lease id exist on the substrate, but the server crashed
/// before recording the vm_id / advancing the lease. The reconciler finds
/// the resource by its `ah-lease-id` tag and, because the session is not
/// live (no executor ever enrolled) and the lease is past its create TTL,
/// drives teardown so the leaked resource is cleaned up.
#[tokio::test]
async fn reaper_terminates_orphan_after_crash() {
    let db = Database::open_in_memory().await.expect("db");
    let pool = db.pool().clone();
    let store = LeaseStore::new(&pool);
    let cloud = MockCloud::new("aws-ec2");

    // Crash trace: intend committed (I1) but vm_id never recorded.
    let lease_id = "lease-orphan";
    intend_lease(&store, lease_id, LeaseKind::SessionInstance, "aws-ec2").await;
    // The substrate create DID succeed (tagged with the lease id) — the
    // leaked resource. The lease still has no vm_id recorded.
    cloud.seed_tagged("vm-orphan", lease_id, VmState::Running);
    // The persisted lease deliberately has no vm_id: this is the crash window
    // where create returned after the durable intent but before the substrate
    // id could be recorded. The reconciler must learn the id from the matched
    // tag inventory before issuing the delete.

    // No executor ever enrolled → not live. Let the create TTL (1ms) elapse
    // so the create-then-crash orphan is past its TTL.
    tokio::time::sleep(Duration::from_millis(5)).await;
    let liveness = StubLiveness::new(&[]) as Arc<dyn SessionLiveness>;
    let r = reconciler(pool.clone(), cloud.clone(), liveness, config());

    let report = r.reconcile_once().await;

    // The leaked resource was reaped (terminated).
    assert!(
        report.reaped.contains(&lease_id.to_string()),
        "orphan lease must be reaped; report={report:?}"
    );
    assert!(
        !cloud.present("vm-orphan"),
        "the leaked resource must be deleted"
    );
    let lease = store.get(lease_id).await.unwrap().unwrap();
    assert_eq!(
        lease.state,
        LeaseState::Terminated,
        "lease terminal after confirmed gone (I3)"
    );
    // delete_vm AND a confirming list ran.
    assert!(cloud.calls().iter().any(|c| c == "delete_vm:vm-orphan"));
    assert_eq!(
        lease.vm_id.as_deref(),
        Some("vm-orphan"),
        "matched substrate id should be persisted for crash recovery"
    );
    // Metrics: a reap was counted.
    assert_eq!(r.metrics().snapshot().reaps_total, 1);
}

/// M3: a `running` lease whose executor is live / re-heartbeating within the
/// salvage window is renewed (last_seen_at refreshed, stays running), NOT
/// reaped.
#[tokio::test]
async fn reaper_skips_live_session() {
    let db = Database::open_in_memory().await.expect("db");
    let pool = db.pool().clone();
    let store = LeaseStore::new(&pool);
    let cloud = MockCloud::new("aws-ec2");

    let lease_id = "lease-live";
    intend_lease(&store, lease_id, LeaseKind::SessionInstance, "aws-ec2").await;
    store.record_substrate_id(lease_id, Some("vm-live"), None).await.unwrap();
    store.mark_running(lease_id, Some("exec-live")).await.unwrap();
    cloud.seed_tagged("vm-live", lease_id, VmState::Running);

    // exec-live is live within the salvage window.
    let liveness = StubLiveness::new(&["exec-live"]) as Arc<dyn SessionLiveness>;
    let r = reconciler(pool.clone(), cloud.clone(), liveness, config());

    let before = store.get(lease_id).await.unwrap().unwrap();
    // Ensure the renewed timestamp is observably newer (millisecond clock).
    tokio::time::sleep(Duration::from_millis(3)).await;
    let report = r.reconcile_once().await;

    assert!(
        report.renewed.contains(&lease_id.to_string()),
        "live lease must be renewed"
    );
    assert!(
        !report.reaped.contains(&lease_id.to_string()),
        "live lease must NOT be reaped"
    );
    assert!(
        cloud.present("vm-live"),
        "the live resource must NOT be deleted"
    );
    assert!(
        !cloud.calls().iter().any(|c| c.starts_with("delete_vm")),
        "no delete should be issued for a live session"
    );
    let after = store.get(lease_id).await.unwrap().unwrap();
    assert_eq!(after.state, LeaseState::Running, "stays running");
    assert!(
        after.last_seen_at.is_some() && after.last_seen_at != before.last_seen_at,
        "last_seen_at must be renewed"
    );
    assert_eq!(r.metrics().snapshot().reaps_total, 0);
}

/// M3: a `creating` lease past its create TTL with NO matching resource on
/// the substrate is marked `failed`.
#[tokio::test]
async fn reaper_marks_failed_create_without_resource() {
    let db = Database::open_in_memory().await.expect("db");
    let pool = db.pool().clone();
    let store = LeaseStore::new(&pool);
    let cloud = MockCloud::new("aws-ec2");

    let lease_id = "lease-failed-create";
    intend_lease(&store, lease_id, LeaseKind::SessionInstance, "aws-ec2").await;
    // No resource seeded on the substrate, and TTL is 1ms (config()).
    tokio::time::sleep(Duration::from_millis(5)).await;

    let liveness = StubLiveness::new(&[]) as Arc<dyn SessionLiveness>;
    let r = reconciler(pool.clone(), cloud.clone(), liveness, config());

    let report = r.reconcile_once().await;
    assert!(
        report.failed.contains(&lease_id.to_string()),
        "creating past TTL → failed"
    );
    let lease = store.get(lease_id).await.unwrap().unwrap();
    assert_eq!(lease.state, LeaseState::Failed);
    assert!(
        !cloud.calls().iter().any(|c| c.starts_with("delete_vm")),
        "no substrate resource exists, so no delete should run"
    );
    assert_eq!(r.metrics().snapshot().failed_creates, 1);
}

/// M3: running the startup pass twice yields the same terminal set — no
/// double-delete errors, no state regression, idempotent across restarts.
#[tokio::test]
async fn reaper_idempotent_across_restarts() {
    let db = Database::open_in_memory().await.expect("db");
    let pool = db.pool().clone();
    let store = LeaseStore::new(&pool);
    let cloud = MockCloud::new("aws-ec2");

    // One orphan to reap, one failed-create, one live to keep.
    intend_lease(&store, "l-orphan", LeaseKind::SessionInstance, "aws-ec2").await;
    store.record_substrate_id("l-orphan", Some("vm-orphan"), None).await.unwrap();
    cloud.seed_tagged("vm-orphan", "l-orphan", VmState::Running);

    intend_lease(&store, "l-failed", LeaseKind::SessionInstance, "aws-ec2").await;

    intend_lease(&store, "l-live", LeaseKind::SessionInstance, "aws-ec2").await;
    store.record_substrate_id("l-live", Some("vm-live"), None).await.unwrap();
    store.mark_running("l-live", Some("exec-live")).await.unwrap();
    cloud.seed_tagged("vm-live", "l-live", VmState::Running);

    tokio::time::sleep(Duration::from_millis(5)).await;
    let liveness = StubLiveness::new(&["exec-live"]) as Arc<dyn SessionLiveness>;
    let r = reconciler(pool.clone(), cloud.clone(), liveness, config());

    // First startup pass.
    let r1 = r.run_startup_pass().await;
    let terminal_1 = terminal_set(&store).await;
    assert!(r1.reaped.contains(&"l-orphan".to_string()));
    assert!(r1.failed.contains(&"l-failed".to_string()));
    assert!(r1.renewed.contains(&"l-live".to_string()));

    // Second startup pass (a restart): same terminal set, no errors, no
    // double delete (the resource is already gone).
    let r2 = r.run_startup_pass().await;
    let terminal_2 = terminal_set(&store).await;
    assert_eq!(
        terminal_1, terminal_2,
        "terminal set is stable across restarts"
    );
    assert!(
        r2.reaped.is_empty(),
        "nothing new to reap on the second pass; got {r2:?}"
    );
    assert!(
        r2.failed.is_empty(),
        "nothing new to fail on the second pass"
    );
    // The live lease is still renewed (not reaped) on the second pass.
    assert!(r2.renewed.contains(&"l-live".to_string()));

    // Exactly one delete was ever issued for the orphan.
    let deletes = cloud.calls().iter().filter(|c| c.as_str() == "delete_vm:vm-orphan").count();
    assert_eq!(
        deletes, 1,
        "the orphan must be deleted exactly once across both passes"
    );
}

/// M3 (Go-live gate 9): a `managed_executor_host` lease with desired=stopped
/// is driven to observed `stopped` (NOT terminated/reaped); a later start
/// (desired=running) returns it to `running`; the reaper never destroys a
/// deliberately-stopped host.
#[tokio::test]
async fn managed_executor_host_stop_start_reconciles() {
    let db = Database::open_in_memory().await.expect("db");
    let pool = db.pool().clone();
    let store = LeaseStore::new(&pool);
    let cloud = MockCloud::new("aws-ec2");

    let lease_id = "lease-host";
    intend_lease(&store, lease_id, LeaseKind::ManagedExecutorHost, "aws-ec2").await;
    store.record_substrate_id(lease_id, Some("vm-host"), None).await.unwrap();
    store.mark_running(lease_id, Some("exec-host")).await.unwrap();
    cloud.seed_tagged("vm-host", lease_id, VmState::Running);

    // The host is live, but liveness must NOT cause a stopped host to be
    // reaped — we make it NOT live to prove the reaper still won't destroy
    // a deliberately-stopped host.
    let liveness = StubLiveness::new(&[]) as Arc<dyn SessionLiveness>;
    let r = reconciler(pool.clone(), cloud.clone(), liveness, config());

    // --- Operator requests stop. ---
    store.mark_desired_stopped(lease_id).await.unwrap();
    let report = r.reconcile_once().await;
    assert!(
        report.stopped_hosts.contains(&lease_id.to_string()),
        "host driven to stopped"
    );
    let lease = store.get(lease_id).await.unwrap().unwrap();
    assert_eq!(lease.state, LeaseState::Stopped, "observed stopped");
    assert_eq!(
        cloud.state_of("vm-host"),
        Some(VmState::Stopped),
        "substrate stopped"
    );
    assert!(
        cloud.present("vm-host"),
        "host resource must NOT be deleted"
    );
    assert!(
        !cloud.calls().iter().any(|c| c.starts_with("delete_vm")),
        "a stopped host must NEVER be reaped/deleted"
    );

    // --- Reaper runs again while still stopped: STILL never destroyed. ---
    let report2 = r.reconcile_once().await;
    assert!(!report2.reaped.contains(&lease_id.to_string()));
    assert!(
        cloud.present("vm-host"),
        "stopped host survives repeated reconcile"
    );
    assert_eq!(
        store.get(lease_id).await.unwrap().unwrap().state,
        LeaseState::Stopped
    );
    assert!(
        !cloud.calls().iter().any(|c| c.starts_with("delete_vm")),
        "still no delete for the stopped host"
    );

    // --- Operator requests start. ---
    store.mark_desired_running(lease_id).await.unwrap();
    let report3 = r.reconcile_once().await;
    assert!(
        report3.started_hosts.contains(&lease_id.to_string()),
        "host (re)started"
    );
    let lease = store.get(lease_id).await.unwrap().unwrap();
    assert_eq!(lease.state, LeaseState::Running, "back to running");
    assert_eq!(
        cloud.state_of("vm-host"),
        Some(VmState::Running),
        "substrate running"
    );
    assert!(
        cloud.calls().iter().any(|c| c == "start_vm:vm-host"),
        "start issued"
    );
}

/// M3 §3 quarantine: a tagged resource that carries our `ah-owner` tag but
/// has NO matching lease is NOT deleted on first sight; it is recorded,
/// alerted, and deleted ONLY after it persists across >= 2 distinct scans
/// AND meets the minimum age.
#[tokio::test]
async fn unknown_resource_quarantined_then_deleted_after_threshold() {
    let db = Database::open_in_memory().await.expect("db");
    let pool = db.pool().clone();
    let cloud = MockCloud::new("aws-ec2");

    // An owner-tagged resource with NO lease row (an unknown resource).
    cloud.seed_owner_only("vm-unknown", VmState::Running);

    let liveness = StubLiveness::new(&[]) as Arc<dyn SessionLiveness>;
    let r = reconciler(pool.clone(), cloud.clone(), liveness, config());

    // --- First scan: NOT deleted on first sight (scan_count = 1 < 2). ---
    let r1 = r.reconcile_once().await;
    assert!(
        r1.quarantined.contains(&"vm-unknown".to_string()),
        "recorded, not deleted"
    );
    assert!(
        r1.quarantine_deleted.is_empty(),
        "must NOT delete on first sight"
    );
    assert!(
        cloud.present("vm-unknown"),
        "unknown resource survives the first scan"
    );
    assert!(
        !cloud.calls().iter().any(|c| c.starts_with("delete_vm")),
        "no delete on first sight"
    );
    // Leaked-resource metric reflects the un-reconciled resource.
    assert_eq!(r.metrics().snapshot().quarantined, 1);
    assert_eq!(r.metrics().snapshot().leaked_resources, 1);

    // --- Second scan: now >= 2 distinct scans + min-age elapsed → delete. ---
    tokio::time::sleep(Duration::from_millis(5)).await;
    let r2 = r.reconcile_once().await;
    assert!(
        r2.quarantine_deleted.contains(&"vm-unknown".to_string()),
        "deleted after threshold; report={r2:?}"
    );
    assert!(
        !cloud.present("vm-unknown"),
        "unknown resource deleted after threshold"
    );
    assert!(cloud.calls().iter().any(|c| c == "delete_vm:vm-unknown"));
    assert_eq!(r.metrics().snapshot().quarantine_deletes, 1);
    // After deletion the leak metric trends to 0.
    assert_eq!(r.metrics().snapshot().leaked_resources, 0);
}

/// Extra: an adapter that reports state-unknown (exit 47) defers destructive
/// action for that orchestrator rather than treating it as "all gone".
#[tokio::test]
async fn exit_47_defers_destructive_action() {
    let db = Database::open_in_memory().await.expect("db");
    let pool = db.pool().clone();
    let store = LeaseStore::new(&pool);
    let cloud = MockCloud::new("aws-ec2");

    let lease_id = "lease-unknown-adapter";
    intend_lease(&store, lease_id, LeaseKind::SessionInstance, "aws-ec2").await;
    store.record_substrate_id(lease_id, Some("vm-x"), None).await.unwrap();
    store.mark_running(lease_id, Some("exec-x")).await.unwrap();
    cloud.seed_tagged("vm-x", lease_id, VmState::Running);
    cloud.set_unknown(true);

    let liveness = StubLiveness::new(&[]) as Arc<dyn SessionLiveness>; // not live
    let r = reconciler(pool.clone(), cloud.clone(), liveness, config());

    let report = r.reconcile_once().await;
    assert!(
        report.deferred_orchestrators.contains(&"aws-ec2".to_string()),
        "exit 47 → orchestrator deferred"
    );
    assert!(report.reaped.is_empty(), "no reap while state is unknown");
    assert!(
        !cloud.calls().iter().any(|c| c.starts_with("delete_vm")),
        "no destructive action on exit 47"
    );
    assert_eq!(
        store.get(lease_id).await.unwrap().unwrap().state,
        LeaseState::Running
    );
}

// ---------------------------------------------------------------------------
// §4/§5 uncertain-op ledger resolution
// ---------------------------------------------------------------------------

/// Seed an `uncertain` operation row tied to `lease_id`, exactly as the
/// operations worker leaves it after an ambiguous create timeout: enqueue →
/// claim (moves it to `running`) → mark uncertain.
async fn seed_uncertain_op(ops: &OperationsStore<'_>, op_id: &str, lease_id: &str) {
    ops.enqueue(&EnqueueOp {
        identity: IdentityTuple::new("cell-m3", "org-1", "org-1:session:0", 1, op_id),
        lease_id: Some(lease_id.to_string()),
        op_type: "create".to_string(),
        payload: None,
    })
    .await
    .expect("enqueue op");
    ops.claim_next("worker-m3", 60).await.expect("claim").expect("claimed op");
    ops.mark_uncertain(op_id, Some(r#"{"reason":"ambiguous create timeout"}"#))
        .await
        .expect("mark uncertain");
}

/// §4/§5: an `uncertain` create op whose lease then reconciles to `running`
/// (adopt-by-tag) is resolved to `succeeded` by the reconciler sweep; an
/// `uncertain` op whose lease reconciles to a terminal failure becomes
/// `failed`; and an `uncertain` op whose lease is still `creating` is LEFT
/// `uncertain` (never forced terminal prematurely).
#[tokio::test]
async fn uncertain_ops_resolved_against_owning_lease_state() {
    let db = Database::open_in_memory().await.expect("db");
    let pool = db.pool().clone();
    let store = LeaseStore::new(&pool);
    let ops = OperationsStore::new(&pool);
    let cloud = MockCloud::new("aws-ec2");

    // (a) lease that will adopt-by-tag → running. The create succeeded on the
    //     substrate (tagged) and an executor enrolled; the op was left
    //     uncertain by the ambiguous-timeout path.
    let live_lease = "lease-uncertain-live";
    intend_lease(&store, live_lease, LeaseKind::SessionInstance, "aws-ec2").await;
    store.mark_running(live_lease, Some("exec-uncertain")).await.unwrap();
    cloud.seed_tagged("vm-uncertain-live", live_lease, VmState::Running);
    seed_uncertain_op(&ops, "op-live", live_lease).await;

    // (b) lease that reconciles to failed: creating past TTL with NO resource.
    let failed_lease = "lease-uncertain-failed";
    intend_lease(&store, failed_lease, LeaseKind::SessionInstance, "aws-ec2").await;
    seed_uncertain_op(&ops, "op-failed", failed_lease).await;

    // (c) lease still creating WITHIN TTL: must stay uncertain. Use a config
    //     whose creating_ttl is long so this lease is not failed this pass.
    let pending_lease = "lease-uncertain-pending";
    intend_lease(&store, pending_lease, LeaseKind::SessionInstance, "aws-ec2").await;
    seed_uncertain_op(&ops, "op-pending", pending_lease).await;

    // The failed lease and the pending lease are BOTH `creating` with no
    // resource, so age/TTL alone cannot distinguish them in a single pass.
    // Seed the failed lease as already `failed` (the prior pass that reconciled
    // it) and use a long creating_ttl so the pending lease stays `creating`
    // (NOT failed) this pass — giving one deterministic pass with all three
    // outcomes.
    store.mark_failed(failed_lease).await.unwrap();

    let mut cfg = config();
    cfg.creating_ttl = Duration::from_secs(3600); // pending stays creating
    let liveness = StubLiveness::new(&["exec-uncertain"]) as Arc<dyn SessionLiveness>;
    let r = reconciler(pool.clone(), cloud.clone(), liveness, cfg);

    let report = r.reconcile_once().await;

    // (a) adopt-by-tag → running ⇒ op succeeded, with the lease's vm_id handle.
    assert!(
        report.uncertain_ops_succeeded.contains(&"op-live".to_string()),
        "live lease's uncertain op must be resolved succeeded; report={report:?}"
    );
    assert_eq!(ops.state_of("op-live").await.unwrap(), Some(OpState::Succeeded));
    assert_eq!(
        ops.provider_handle_of("op-live").await.unwrap().as_deref(),
        Some("vm-uncertain-live"),
        "succeeded op records the adopted resource handle"
    );

    // (b) lease terminal failure ⇒ op failed.
    assert!(
        report.uncertain_ops_failed.contains(&"op-failed".to_string()),
        "failed lease's uncertain op must be resolved failed; report={report:?}"
    );
    assert_eq!(ops.state_of("op-failed").await.unwrap(), Some(OpState::Failed));

    // (c) lease still creating ⇒ op LEFT uncertain.
    assert_eq!(
        ops.state_of("op-pending").await.unwrap(),
        Some(OpState::Uncertain),
        "an op whose lease is still creating must stay uncertain"
    );
    assert!(!report.uncertain_ops_succeeded.contains(&"op-pending".to_string()));
    assert!(!report.uncertain_ops_failed.contains(&"op-pending".to_string()));
}

/// §4/§5: the sweep is scoped to the orchestrator's OWNED active leases. An
/// uncertain op whose lease belongs to a DIFFERENT orchestrator (not in this
/// reconciler's inventory) is left untouched — never resolved outside the
/// reconciler's fencing scope.
#[tokio::test]
async fn uncertain_op_outside_owned_scope_is_left_untouched() {
    let db = Database::open_in_memory().await.expect("db");
    let pool = db.pool().clone();
    let store = LeaseStore::new(&pool);
    let ops = OperationsStore::new(&pool);
    let cloud = MockCloud::new("aws-ec2");

    // A live lease on a DIFFERENT orchestrator the reconciler does not own.
    let foreign_lease = "lease-foreign";
    intend_lease(&store, foreign_lease, LeaseKind::SessionInstance, "gcp-gce").await;
    store.mark_running(foreign_lease, Some("exec-foreign")).await.unwrap();
    seed_uncertain_op(&ops, "op-foreign", foreign_lease).await;

    // Reconciler only knows about aws-ec2.
    let liveness = StubLiveness::new(&["exec-foreign"]) as Arc<dyn SessionLiveness>;
    let r = reconciler(pool.clone(), cloud.clone(), liveness, config());

    let report = r.reconcile_once().await;

    assert!(report.uncertain_ops_succeeded.is_empty());
    assert!(report.uncertain_ops_failed.is_empty());
    assert_eq!(
        ops.state_of("op-foreign").await.unwrap(),
        Some(OpState::Uncertain),
        "an op whose lease is outside the reconciler's owned scope stays uncertain"
    );
}

/// Collect the set of (lease_id, state) that are terminal, for stable-set
/// comparison across restart passes.
async fn terminal_set(store: &LeaseStore<'_>) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for id in ["l-orphan", "l-failed", "l-live"] {
        if let Some(l) = store.get(id).await.unwrap() {
            out.push((id.to_string(), l.state.as_str().to_string()));
        }
    }
    out.sort();
    out
}
