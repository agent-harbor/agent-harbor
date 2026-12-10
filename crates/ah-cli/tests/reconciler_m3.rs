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
//! - the lease gate on an orchestrator inventoried only because of a built-in
//!   default endpoint (`nomad-job` with `NOMAD_ADDR` unset; issue
//!   `2026-11-01-daemon-reconcilers-poll-local-nomad-and-zfs-without-checking-whether-either-is-configured-or-enabled`).
//!   The mock's `unreachable` mode fails `list_tagged` exactly as the Nomad
//!   adapter does when no agent listens on `127.0.0.1:4646`; a real unreachable
//!   address would make the test depend on what the host has bound there.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_cli::agent::reconciler::{ReconcileConfig, Reconciler, SessionLiveness};
use ah_cloud_vm::{CloudOrchestrator, ListFilter, TaggedResource, deterministic_vm_name};
use ah_local_db::{
    AnyPool, Database, EnqueueOp, IdentityTuple, InstanceLease, IntendParams, LeaseKind,
    LeaseState, LeaseStore, OpState, OperationsStore, lease_tags, provider_idempotency_key,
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
    /// Provider-canonical instance NAME (surfaced on `list_vms`). For tagless,
    /// deterministic-naming providers (OVH) this is the ONLY join key the
    /// reconciler can use on a lost-response create.
    name: String,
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
    /// When true, `list_tagged` fails the way the Nomad adapter does when no
    /// agent listens on its default `http://127.0.0.1:4646`.
    unreachable: Mutex<bool>,
    /// When true, this adapter models a TAGLESS, deterministic-naming provider
    /// (OVH): `idempotency_capability` advertises `deterministic_naming &&
    /// !lookup_by_tag`, and `list_tagged` returns resources with EMPTY tags
    /// (no tag surface) — so the reconciler must match by recorded vm_id or by
    /// the deterministic NAME from `list_vms`.
    tagless: bool,
}

impl MockCloud {
    fn new(cloud_id: &'static str) -> Arc<Self> {
        Arc::new(Self {
            cloud_id,
            resources: Mutex::new(Vec::new()),
            calls: Mutex::new(Vec::new()),
            unknown: Mutex::new(false),
            unreachable: Mutex::new(false),
            tagless: false,
        })
    }

    /// A TAGLESS, deterministic-naming adapter (models OVH): no tag surface, so
    /// `list_tagged` returns empty tags and identity is matched by recorded
    /// vm_id or recomputed deterministic name.
    fn new_tagless(cloud_id: &'static str) -> Arc<Self> {
        Arc::new(Self {
            cloud_id,
            resources: Mutex::new(Vec::new()),
            calls: Mutex::new(Vec::new()),
            unknown: Mutex::new(false),
            unreachable: Mutex::new(false),
            tagless: true,
        })
    }

    /// Seed a tagless instance present under a deterministic NAME with NO tags
    /// (exactly what an OVH lost-response create leaves: the instance exists,
    /// but nothing on the substrate ties it to a lease except its name).
    fn seed_named(&self, vm_id: &str, name: &str, state: VmState) {
        self.resources.lock().unwrap().push(MockResource {
            vm_id: vm_id.to_string(),
            name: name.to_string(),
            state,
            tags: BTreeMap::new(),
            created_at: None,
        });
    }

    /// Seed a resource as if a `create` ran (tagged with the lease id +
    /// owner, exactly as the M2 launcher would have stamped it).
    fn seed_tagged(&self, vm_id: &str, lease_id: &str, state: VmState) {
        let tags = lease_tags(DEPLOYMENT, lease_id, []).into_iter().collect();
        self.resources.lock().unwrap().push(MockResource {
            vm_id: vm_id.to_string(),
            name: vm_id.to_string(),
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
            name: vm_id.to_string(),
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

    fn set_unreachable(&self, v: bool) {
        *self.unreachable.lock().unwrap() = v;
    }

    fn list_tagged_calls(&self) -> usize {
        self.calls().iter().filter(|c| *c == "list_tagged").count()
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
            .map(|r| vm_info_named(&r.vm_id, &r.name, r.state))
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

    /// Mirror the real adapters: a TAGLESS provider (OVH) advertises
    /// `deterministic_naming && !lookup_by_tag`; a taggable provider keeps the
    /// default (which has `lookup_by_tag = true`), so the reconciler's
    /// deterministic-name path is gated OFF for it.
    fn idempotency_capability(
        &self,
        _op: ah_cloud_vm::OpKind,
    ) -> ah_cloud_vm::IdempotencyCapability {
        if self.tagless {
            ah_cloud_vm::IdempotencyCapability {
                native_token: false,
                token_retention: None,
                deterministic_naming: true,
                lookup_by_tag: false,
                safe_retry_after_timeout: false,
            }
        } else {
            ah_cloud_vm::IdempotencyCapability::deterministic_name_only()
        }
    }

    fn list_tagged(&self, filter: &ListFilter) -> Result<Vec<TaggedResource>, VmError> {
        self.calls.lock().unwrap().push("list_tagged".to_string());
        if *self.unknown.lock().unwrap() {
            return Err(VmError::StateUnknown(
                "mock: state unknown (exit 47)".to_string(),
            ));
        }
        if *self.unreachable.lock().unwrap() {
            return Err(VmError::OperationFailed(
                "nomad list jobs: error sending request for url \
                 (http://127.0.0.1:4646/v1/jobs?meta=true)"
                    .to_string(),
            ));
        }
        let tagless = self.tagless;
        Ok(self
            .resources
            .lock()
            .unwrap()
            .iter()
            // A tagless provider (OVH) cannot honour the tag filter; it returns
            // the full project listing with EMPTY tags. A taggable provider
            // applies the AND-combined tag filter, exactly like protocol §3.4.
            .filter(|r| tagless || filter.tags.iter().all(|(k, v)| r.tags.get(k) == Some(v)))
            .map(|r| TaggedResource {
                vm_id: r.vm_id.clone(),
                cloud_resource_uri: Some(format!("mock://{}/{}", self.cloud_id, r.vm_id)),
                state: r.state,
                // Tagless providers expose no tag surface in `list_tagged`.
                tags: if tagless {
                    BTreeMap::new()
                } else {
                    r.tags.clone()
                },
                session_group_id: None,
                created_at: r.created_at.clone(),
            })
            .collect())
    }
}

fn vm_info(id: &str, state: VmState) -> VmInfo {
    vm_info_named(id, id, state)
}

fn vm_info_named(id: &str, name: &str, state: VmState) -> VmInfo {
    VmInfo {
        id: id.to_string(),
        name: name.to_string(),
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

/// Liveness stub that always reports live — models an enrolled, heartbeating
/// executor that self-identified via the in-band bootstrap `userData` even
/// before the lease recorded its `vm_id` (the OVH lost-response adopt case).
struct AlwaysLive;
impl AlwaysLive {
    fn new() -> Arc<Self> {
        Arc::new(Self)
    }
}
#[async_trait]
impl SessionLiveness for AlwaysLive {
    async fn is_live(&self, _lease: &InstanceLease, _salvage_window: Duration) -> bool {
        true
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
            org_id: "tenant-1".to_string(),
            team_id: None,
            orchestrator: orchestrator.to_string(),
            lease_kind: kind,
            session_id: Some(format!("sess-{lease_id}")),
            session_group_id: None,
            shard_id: None,
            region: Some("us-east-1".to_string()),
            attributes: None,
            expires_at: None,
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
    ops.mark_uncertain(
        op_id,
        Some(r#"{"reason":"ambiguous create timeout"}"#),
        Some("worker-m3"),
    )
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
    assert_eq!(
        ops.state_of("op-live").await.unwrap(),
        Some(OpState::Succeeded)
    );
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
    assert_eq!(
        ops.state_of("op-failed").await.unwrap(),
        Some(OpState::Failed)
    );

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

// ---------------------------------------------------------------------------
// §3 (I2 weak-idempotency clause): deterministic-NAME reconciliation for
// tagless, deterministic-naming providers (OVH lost-response create).
// ---------------------------------------------------------------------------

/// Seed a `create` op for `lease_id` (enqueue → claim), exactly as the §5
/// launcher does, and return the deterministic resource NAME the worker would
/// have targeted (`deterministic_vm_name(provider_idempotency_key(op_id))`).
/// The op is left `uncertain` to model the lost-response state in which the
/// worker never recorded a `vm_id`.
async fn seed_create_op_and_name(ops: &OperationsStore<'_>, op_id: &str, lease_id: &str) -> String {
    ops.enqueue(&EnqueueOp {
        identity: IdentityTuple::new("cell-m3", "org-1", "org-1:session:0", 1, op_id),
        lease_id: Some(lease_id.to_string()),
        op_type: "create".to_string(),
        payload: None,
    })
    .await
    .expect("enqueue create op");
    ops.claim_next("worker-m3", 60).await.expect("claim").expect("claimed op");
    ops.mark_uncertain(
        op_id,
        Some(r#"{"reason":"ambiguous create timeout"}"#),
        Some("worker-m3"),
    )
    .await
    .expect("mark uncertain");
    deterministic_vm_name(&provider_idempotency_key(op_id))
}

/// I2 weak-idempotency clause: a `creating` lease on a TAGLESS,
/// deterministic-naming provider (OVH) that matched NEITHER an `ah-lease-id`
/// tag NOR a recorded `vm_id` (the lost-response create state) is ADOPTED by
/// matching the live instance's deterministic NAME — its vm_id is recorded and
/// it is marked running — instead of failing via creating-TTL and leaking.
#[tokio::test]
async fn lost_response_ovh_create_adopted_by_deterministic_name() {
    let db = Database::open_in_memory().await.expect("db");
    let pool = db.pool().clone();
    let store = LeaseStore::new(&pool);
    let ops = OperationsStore::new(&pool);
    let cloud = MockCloud::new_tagless("ovh-cloud");

    // A `creating` lease with NO recorded vm_id (the worker marked the op
    // uncertain without ever seeing the create response).
    let lease_id = "lease-ovh-lost";
    intend_lease(&store, lease_id, LeaseKind::SessionInstance, "ovh-cloud").await;

    // The create op exists; recompute the deterministic name it targeted.
    let det_name = seed_create_op_and_name(&ops, "op-ovh-lost", lease_id).await;

    // The REAL OVH instance is live under that deterministic name, with a
    // server-assigned id the lease never recorded, and NO tag surface.
    cloud.seed_named("ovh-inst-real", &det_name, VmState::Running);

    // The instance booted and self-identified via the in-band userData, so its
    // executor is heartbeating: liveness is true → adopt → running.
    let liveness = AlwaysLive::new() as Arc<dyn SessionLiveness>;
    let r = reconciler(pool.clone(), cloud.clone(), liveness, config());

    let report = r.reconcile_once().await;

    // Adopted (renewed → running), NOT failed/quarantined.
    assert!(
        report.renewed.contains(&lease_id.to_string()),
        "lost-response OVH instance must be adopted by name; report={report:?}"
    );
    assert!(
        !report.failed.contains(&lease_id.to_string()),
        "the lease must NOT be failed via creating-TTL"
    );
    assert!(
        report.quarantined.is_empty(),
        "the adopted instance must NOT be quarantined; report={report:?}"
    );
    let lease = store.get(lease_id).await.unwrap().unwrap();
    assert_eq!(lease.state, LeaseState::Running, "adopted → running");
    assert_eq!(
        lease.vm_id.as_deref(),
        Some("ovh-inst-real"),
        "the server-assigned vm_id is durably recorded so future passes match by id"
    );
    assert!(
        cloud.present("ovh-inst-real"),
        "the real instance must NOT be deleted (no leak, no mis-reap)"
    );
    assert!(
        !cloud.calls().iter().any(|c| c.starts_with("delete_vm")),
        "no destructive action on an adopted instance"
    );
}

/// Teardown variant: a tagless lease whose `desired=terminated` and matched
/// only by deterministic NAME (lost-response, then teardown requested before
/// the vm_id was ever recorded) has its named instance REAPED, not leaked.
#[tokio::test]
async fn lost_response_ovh_create_reaped_on_teardown_by_name() {
    let db = Database::open_in_memory().await.expect("db");
    let pool = db.pool().clone();
    let store = LeaseStore::new(&pool);
    let ops = OperationsStore::new(&pool);
    let cloud = MockCloud::new_tagless("ovh-cloud");

    let lease_id = "lease-ovh-teardown";
    intend_lease(&store, lease_id, LeaseKind::SessionInstance, "ovh-cloud").await;
    // Teardown requested while still `creating`, before any vm_id was recorded.
    store.mark_desired_terminated(lease_id).await.unwrap();

    let det_name = seed_create_op_and_name(&ops, "op-ovh-teardown", lease_id).await;
    cloud.seed_named("ovh-inst-doomed", &det_name, VmState::Running);

    let liveness = StubLiveness::new(&[]) as Arc<dyn SessionLiveness>;
    let r = reconciler(pool.clone(), cloud.clone(), liveness, config());

    let report = r.reconcile_once().await;

    assert!(
        report.reaped.contains(&lease_id.to_string()),
        "the named lost-response instance must be reaped on teardown; report={report:?}"
    );
    assert!(
        !cloud.present("ovh-inst-doomed"),
        "the named instance must be deleted (no leak)"
    );
    assert!(
        cloud.calls().iter().any(|c| c == "delete_vm:ovh-inst-doomed"),
        "delete issued against the name-matched instance id"
    );
    let lease = store.get(lease_id).await.unwrap().unwrap();
    assert_eq!(
        lease.state,
        LeaseState::Terminated,
        "terminal once confirmed gone (I3)"
    );
}

/// No-regression: a TAGGABLE provider is unaffected by the deterministic-name
/// path. A `creating` lease with no recorded vm_id whose instance is present
/// only under a deterministic name (but with NO `ah-lease-id` tag) is NOT
/// adopted-by-name — it is failed via creating-TTL exactly as before, because
/// the name-match path is capability-gated OFF for taggable adapters.
#[tokio::test]
async fn taggable_provider_does_not_adopt_by_name_no_regression() {
    let db = Database::open_in_memory().await.expect("db");
    let pool = db.pool().clone();
    let store = LeaseStore::new(&pool);
    let ops = OperationsStore::new(&pool);
    // Default (taggable) adapter: lookup_by_tag = true → name path gated OFF.
    let cloud = MockCloud::new("aws-ec2");

    let lease_id = "lease-aws-noname";
    intend_lease(&store, lease_id, LeaseKind::SessionInstance, "aws-ec2").await;
    let det_name = seed_create_op_and_name(&ops, "op-aws-noname", lease_id).await;
    // An instance is present under the deterministic name but carries NO
    // ah-lease-id tag (so tag/vm_id matching both miss). A taggable provider
    // must NOT adopt it by name.
    cloud.seed_named("aws-inst-untagged", &det_name, VmState::Running);

    // Past the (1ms) creating TTL.
    tokio::time::sleep(Duration::from_millis(5)).await;
    let liveness = StubLiveness::new(&[]) as Arc<dyn SessionLiveness>;
    let r = reconciler(pool.clone(), cloud.clone(), liveness, config());

    let report = r.reconcile_once().await;

    assert!(
        report.failed.contains(&lease_id.to_string()),
        "taggable provider: unmatched creating lease still fails via TTL; report={report:?}"
    );
    assert!(
        !report.renewed.contains(&lease_id.to_string()),
        "taggable provider must NOT adopt by deterministic name"
    );
    assert_eq!(
        store.get(lease_id).await.unwrap().unwrap().state,
        LeaseState::Failed,
        "no name-adoption for a taggable provider"
    );
    // The untagged instance is treated as an unknown resource (quarantined),
    // never adopted to this lease.
    assert!(
        !cloud.calls().iter().any(|c| c.starts_with("delete_vm")),
        "no adoption-driven delete for the taggable case this pass"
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

// ---------------------------------------------------------------------------
// Lease-gated orchestrators (built-in default endpoint, no configuration)
// ---------------------------------------------------------------------------

/// A `tracing` writer that keeps everything written to it, so a test can
/// assert on the log lines a pass emitted.
#[derive(Clone, Default)]
struct CapturedLog(Arc<Mutex<Vec<u8>>>);

impl CapturedLog {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
    fn subscriber(&self) -> impl tracing::Subscriber + Send + Sync + 'static {
        tracing_subscriber::fmt()
            .with_writer(self.clone())
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .finish()
    }
}

impl std::io::Write for CapturedLog {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl tracing_subscriber::fmt::MakeWriter<'_> for CapturedLog {
    type Writer = Self;
    fn make_writer(&self) -> Self::Writer {
        self.clone()
    }
}

/// The test's own log file; its path is printed only when the test fails.
struct GateTestLog(std::path::PathBuf);

impl GateTestLog {
    fn new(name: &str) -> Self {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-cli-reconciler-m3");
        std::fs::create_dir_all(&dir).expect("create the test log directory");
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        Self(dir.join(format!("{name}-{}-{nanos}.log", std::process::id())))
    }

    fn write(&self, text: &str) {
        std::fs::write(&self.0, text).expect("write the test log");
    }
}

impl Drop for GateTestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.0).map(|m| m.len()).unwrap_or(0);
            use std::io::Write as _;
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.0.display()
            );
        }
    }
}

/// A reconciler over an unreachable `nomad-job` whose inventory is gated on
/// the lease store, as `spawn_reconciler` registers it when `NOMAD_ADDR` is
/// unset.
fn gated_nomad_reconciler(
    pool: AnyPool,
    cloud: Arc<MockCloud>,
    config: ReconcileConfig,
) -> Reconciler {
    let liveness = StubLiveness::new(&[]) as Arc<dyn SessionLiveness>;
    reconciler(pool, cloud, liveness, config)
        .with_lease_gated_orchestrators(["nomad-job".to_string()])
}

/// With no `nomad-job` lease, a lease-gated Nomad is not inventoried at all:
/// no `list` call, nothing deferred, no WARN — the 60-second
/// "inventory list failed" loop of the issue. Once a lease for it exists, the
/// next pass inventories it again, and an unreachable agent is then a real
/// problem that still warns and defers. The lease turning terminal does not
/// close the gate again: a `failed` create can still leave a job behind.
#[tokio::test]
async fn lease_gated_orchestrator_is_inventoried_only_while_it_holds_a_lease() {
    use tracing::instrument::WithSubscriber as _;
    let log = GateTestLog::new("lease-gated-nomad");
    let db = Database::open_in_memory().await.expect("db");
    let pool = db.pool().clone();
    let store = LeaseStore::new(&pool);
    let cloud = MockCloud::new("nomad-job");
    cloud.set_unreachable(true);
    let r = gated_nomad_reconciler(pool.clone(), cloud.clone(), config());

    let captured = CapturedLog::default();
    let quiet = r.reconcile_once().with_subscriber(captured.subscriber()).await;
    let quiet_log = captured.text();
    log.write(&format!(
        "pass without leases: {quiet:?}\ncalls: {:?}\n--- log ---\n{quiet_log}",
        cloud.calls()
    ));
    assert_eq!(
        cloud.list_tagged_calls(),
        0,
        "no inventory without a lease; log={}",
        log.0.display()
    );
    assert!(
        quiet.deferred_orchestrators.is_empty(),
        "a skipped orchestrator is not deferred; log={}",
        log.0.display()
    );
    assert!(
        !quiet_log.contains("WARN"),
        "no warning without a lease; log={}",
        log.0.display()
    );

    // A launch now writes a nomad-job lease; the next pass picks it up.
    intend_lease(
        &store,
        "lease-nomad",
        LeaseKind::SessionInstance,
        "nomad-job",
    )
    .await;
    let captured = CapturedLog::default();
    let gated_in = r.reconcile_once().with_subscriber(captured.subscriber()).await;
    let gated_in_log = captured.text();
    log.write(&format!(
        "pass without leases: {quiet:?}\n--- log ---\n{quiet_log}\n\
         pass with a lease: {gated_in:?}\ncalls: {:?}\n--- log ---\n{gated_in_log}",
        cloud.calls()
    ));
    assert_eq!(
        cloud.list_tagged_calls(),
        1,
        "a lease brings the orchestrator back into the inventory; log={}",
        log.0.display()
    );
    assert_eq!(
        gated_in.deferred_orchestrators,
        vec!["nomad-job".to_string()],
        "an unreachable agent that holds a lease is deferred; log={}",
        log.0.display()
    );
    assert!(
        gated_in_log.contains("WARN") && gated_in_log.contains("M3: inventory list failed"),
        "and it warns; log={}",
        log.0.display()
    );

    // The create is given up on: the lease is now terminal, but the job may
    // still come up, so Nomad stays in the inventory.
    store.mark_failed("lease-nomad").await.expect("mark failed");
    assert!(
        store.list_active_by_orchestrator("nomad-job").await.expect("list").is_empty(),
        "no active nomad-job lease remains"
    );
    let after_failed = r.reconcile_once().await;
    log.write(&format!(
        "pass without leases: {quiet:?}\n--- log ---\n{quiet_log}\n\
         pass with a lease: {gated_in:?}\n--- log ---\n{gated_in_log}\n\
         pass after the lease failed: {after_failed:?}\ncalls: {:?}",
        cloud.calls()
    ));
    assert_eq!(
        cloud.list_tagged_calls(),
        2,
        "a terminal lease keeps the orchestrator in the inventory; log={}",
        log.0.display()
    );
    assert_eq!(
        after_failed.deferred_orchestrators,
        vec!["nomad-job".to_string()],
        "log={}",
        log.0.display()
    );
}

/// The gate's purpose: a job a `failed` create left behind is still found.
/// Its lease is terminal, so with an active-lease gate nothing would ever
/// list Nomad again; with the any-lease gate the job is seen as an unknown
/// resource and quarantined.
#[tokio::test]
async fn lease_gated_orchestrator_finds_a_job_left_by_a_failed_create() {
    let db = Database::open_in_memory().await.expect("db");
    let pool = db.pool().clone();
    let store = LeaseStore::new(&pool);
    let cloud = MockCloud::new("nomad-job");
    intend_lease(
        &store,
        "lease-late",
        LeaseKind::SessionInstance,
        "nomad-job",
    )
    .await;
    store.mark_failed("lease-late").await.expect("mark failed");
    // The slow create completes after the lease was given up on.
    cloud.seed_tagged("job-late", "lease-late", VmState::Running);
    let r = gated_nomad_reconciler(pool, cloud.clone(), config());

    let report = r.reconcile_once().await;
    assert_eq!(cloud.list_tagged_calls(), 1, "{report:?}");
    assert!(
        report.quarantined.contains(&"job-late".to_string()),
        "the leaked job is held as unknown: {report:?}"
    );
}

/// An orchestrator that is NOT lease-gated (configured explicitly) is
/// inventoried with no lease at all, as before: its inventory is how unknown
/// resources are found.
#[tokio::test]
async fn ungated_orchestrator_is_inventoried_without_a_lease() {
    let db = Database::open_in_memory().await.expect("db");
    let pool = db.pool().clone();
    let cloud = MockCloud::new("nomad-job");
    cloud.set_unreachable(true);
    let liveness = StubLiveness::new(&[]) as Arc<dyn SessionLiveness>;
    let r = reconciler(pool, cloud.clone(), liveness, config());

    let report = r.reconcile_once().await;
    assert_eq!(cloud.list_tagged_calls(), 1);
    assert_eq!(report.deferred_orchestrators, vec!["nomad-job".to_string()]);
}

/// The DB-restore runbook ignores the gate: a restored database lacks exactly
/// the post-horizon leases the gate would consult, and the runbook must
/// inventory every provider account (`Durable-Execution-State-and-HA.md` §3,
/// "Database restore"). An unreachable gated endpoint therefore defers and
/// blocks `reconciliation_complete`, as any un-inventoried account does.
#[tokio::test]
async fn restore_runbook_inventories_a_lease_gated_orchestrator_without_leases() {
    let db = Database::open_in_memory().await.expect("db");
    let pool = db.pool().clone();
    let cloud = MockCloud::new("nomad-job");
    cloud.set_unreachable(true);
    let restore = ah_cli::agent::reconciler::RestoreMode::new("2026-01-01T00:00:00.000Z");
    let r = gated_nomad_reconciler(pool, cloud.clone(), config().with_restore_mode(restore));

    let report = r.run_restore_runbook().await;
    assert_eq!(cloud.list_tagged_calls(), 1, "inventoried with no lease");
    assert_eq!(
        report.deferred_orchestrators,
        vec!["nomad-job".to_string()],
        "{report:?}"
    );
    assert!(!report.reconciliation_complete, "{report:?}");
}

/// Record a session-scoped SVID issued for `lease_id` (what a per-session VM's
/// redemption writes, Executor-Enrollment §3.1.1).
async fn record_session_svid(pool: &AnyPool, serial: &str, lease_id: &str, session_id: &str) {
    let now = chrono::Utc::now().timestamp();
    ah_local_db::IssuedSvidStore::new(pool)
        .record_issued(&ah_local_db::IssuedSvidRow {
            serial_hex: serial.to_string(),
            tenant: "tenant-1".to_string(),
            team_id: None,
            owner_user_id: None,
            project: None,
            vm_id: format!("vm-of-{lease_id}"),
            spiffe_id: format!("spiffe://ah.local/ah/executor/vm-of-{lease_id}"),
            issued_at: now - 10,
            expires_at: now + 3_000,
            revoked_at: None,
            session: Some(ah_local_db::SvidSessionScope {
                session_id: session_id.to_string(),
                lease_id: Some(lease_id.to_string()),
                deadline: Some(now + 3_000),
            }),
            managed: None,
        })
        .await
        .expect("record the session SVID");
}

async fn svid_revoked(pool: &AnyPool, serial: &str) -> bool {
    ah_local_db::IssuedSvidStore::new(pool)
        .get_by_serial(serial)
        .await
        .expect("read the SVID")
        .expect("the SVID exists")
        .revoked_at
        .is_some()
}

/// K2b (Executor-Enrollment §3.1.1, decision D5): a `session_instance` lease
/// ends at its hard deadline even while its executor is live. Past it the
/// reaper sets the goal to `terminated`, reaps the resource and revokes every
/// SVID issued for the lease. A lease recorded with a later deadline, and one
/// recorded with none whose `created_at` plus the maximum session lifetime is
/// still ahead, are left running; one with none whose `created_at` is past
/// that lifetime is ended too. Its revocation does not wait for the provider:
/// with the inventory unavailable (exit 47) the SVIDs are revoked anyway.
#[tokio::test]
async fn a_session_instance_ends_at_its_deadline_and_its_svids_are_revoked() {
    let db = Database::open_in_memory().await.expect("db");
    let pool = db.pool().clone();
    let store = LeaseStore::new(&pool);
    let cloud = MockCloud::new("aws-ec2");
    let now = chrono::Utc::now().timestamp();

    // Four live, enrolled session instances, each with its executor live.
    let cases = [
        ("lease-past", Some(now - 5), 0_i64),
        ("lease-ahead", Some(now + 3_600), 0),
        ("lease-legacy-fresh", None, 0),
        ("lease-legacy-old", None, -2 * 3_600),
    ];
    for (lease_id, deadline, created_offset) in cases {
        store
            .intend(&IntendParams {
                lease_id: lease_id.to_string(),
                org_id: "tenant-1".to_string(),
                team_id: None,
                orchestrator: "aws-ec2".to_string(),
                lease_kind: LeaseKind::SessionInstance,
                session_id: Some(format!("session-{lease_id}")),
                session_group_id: None,
                shard_id: None,
                region: None,
                attributes: None,
                expires_at: deadline.map(ah_local_db::unix_to_lease_timestamp),
            })
            .await
            .expect("intend");
        if created_offset != 0 {
            store.set_created_at_for_test(lease_id, created_offset).await.expect("backdate");
        }
        store
            .record_substrate_id(lease_id, Some(&format!("vm-{lease_id}")), None)
            .await
            .unwrap();
        store.mark_running(lease_id, Some(&format!("exec-{lease_id}"))).await.unwrap();
        cloud.seed_tagged(&format!("vm-{lease_id}"), lease_id, VmState::Running);
        record_session_svid(
            &pool,
            &format!("serial-{lease_id}"),
            lease_id,
            &format!("session-{lease_id}"),
        )
        .await;
    }
    let live: Vec<String> = cases.iter().map(|(id, _, _)| format!("exec-{id}")).collect();
    let live: Vec<&str> = live.iter().map(String::as_str).collect();
    // A one-hour maximum lifetime: the legacy lease created two hours ago is
    // past it, the fresh one is not.
    let config = config().with_max_session_lifetime(Duration::from_secs(3_600));

    // First pass with the inventory unavailable: the identities still end.
    cloud.set_unknown(true);
    let r = reconciler(
        pool.clone(),
        cloud.clone(),
        StubLiveness::new(&live),
        config.clone(),
    );
    let report = r.reconcile_once().await;
    let mut expired = report.deadline_expired.clone();
    expired.sort();
    assert_eq!(
        expired,
        vec!["lease-legacy-old".to_string(), "lease-past".to_string()],
        "exactly the leases past their deadline end; report={report:?}"
    );
    for lease_id in ["lease-past", "lease-legacy-old"] {
        assert!(
            svid_revoked(&pool, &format!("serial-{lease_id}")).await,
            "{lease_id}'s SVID"
        );
        assert_eq!(
            store.get(lease_id).await.unwrap().unwrap().desired.as_str(),
            "terminated",
            "{lease_id}'s goal"
        );
    }
    for lease_id in ["lease-ahead", "lease-legacy-fresh"] {
        assert!(
            !svid_revoked(&pool, &format!("serial-{lease_id}")).await,
            "{lease_id}'s SVID"
        );
        assert_eq!(
            store.get(lease_id).await.unwrap().unwrap().desired.as_str(),
            "running"
        );
    }

    // With the inventory back, the ended instances are reaped and the others
    // renewed, even though every executor is live.
    cloud.set_unknown(false);
    let r = reconciler(
        pool.clone(),
        cloud.clone(),
        StubLiveness::new(&live),
        config,
    );
    let report = r.reconcile_once().await;
    for lease_id in ["lease-past", "lease-legacy-old"] {
        assert!(
            report.reaped.contains(&lease_id.to_string()),
            "{lease_id}; report={report:?}"
        );
        assert!(
            !cloud.present(&format!("vm-{lease_id}")),
            "{lease_id}'s VM is gone"
        );
        assert_eq!(
            store.get(lease_id).await.unwrap().unwrap().state,
            LeaseState::Terminated
        );
    }
    for lease_id in ["lease-ahead", "lease-legacy-fresh"] {
        assert!(
            cloud.present(&format!("vm-{lease_id}")),
            "{lease_id}'s VM stays"
        );
        assert_eq!(
            store.get(lease_id).await.unwrap().unwrap().state,
            LeaseState::Running
        );
    }
}

/// Batch K2c-1 (Executor-Enrollment §3.1.1, decision D8): a session instance
/// past its deadline is also ended on the executor its session was placed
/// on, so a guest-mode host destroys its guest: the reaper enqueues the
/// session's `EndSession`, once however many passes see it. A session ahead
/// of its deadline is not ended.
#[tokio::test]
async fn a_session_past_its_deadline_is_ended_on_its_executor() {
    let db = Database::open_in_memory().await.expect("db");
    let pool = db.pool().clone();
    let store = LeaseStore::new(&pool);
    let cloud = MockCloud::new("aws-ec2");
    let now = chrono::Utc::now().timestamp();
    let tenant = ah_local_db::TenantContext::default();
    for (lease_id, deadline) in [("lease-over", now - 5), ("lease-young", now + 3_600)] {
        let session_id = format!("session-{lease_id}");
        store
            .intend(&IntendParams {
                lease_id: lease_id.to_string(),
                org_id: tenant.org_id().as_ref().to_string(),
                team_id: None,
                orchestrator: "aws-ec2".to_string(),
                lease_kind: LeaseKind::SessionInstance,
                session_id: Some(session_id.clone()),
                session_group_id: None,
                shard_id: None,
                region: None,
                attributes: None,
                expires_at: Some(ah_local_db::unix_to_lease_timestamp(deadline)),
            })
            .await
            .expect("intend");
        store
            .record_substrate_id(lease_id, Some(&format!("vm-{lease_id}")), None)
            .await
            .unwrap();
        store.mark_running(lease_id, Some(&format!("exec-{lease_id}"))).await.unwrap();
        cloud.seed_tagged(&format!("vm-{lease_id}"), lease_id, VmState::Running);
        let mut record: ah_local_db::SessionRecord = placed_session_record(&session_id);
        record.status = "running".to_string();
        ah_local_db::SessionStore::new(&pool, &tenant)
            .insert(&record)
            .await
            .expect("session");
        ah_local_db::HostedExecutorAssignmentStore::new(&pool)
            .assign(ah_local_db::NewHostedExecutorAssignment {
                session_id: &session_id,
                org_id: tenant.org_id().as_ref(),
                team_id: None,
                executor_id: "managed-host",
                executor_session_id: &session_id,
                command_id: &format!("launch-{session_id}"),
                request_payload: r#"{"method":"heartbeat","executor_id":"x"}"#,
            })
            .await
            .expect("assign");
    }
    let live = ["exec-lease-over", "exec-lease-young"];
    for _ in 0..2 {
        let r = reconciler(
            pool.clone(),
            cloud.clone(),
            StubLiveness::new(&live),
            config(),
        );
        r.reconcile_once().await;
    }
    let commands = ah_local_db::CommandStore::new(&pool);
    let mut ends = Vec::new();
    while let Some(command) = commands
        .claim_next_for(
            "gw",
            &[ah_local_db::OwnedExecutor::untenanted("managed-host")],
            60,
        )
        .await
        .expect("claim")
    {
        ends.push(command);
    }
    assert_eq!(ends.len(), 1, "{ends:?}");
    assert_eq!(
        ends[0].command_id,
        ah_local_db::end_session_command_id("session-lease-over")
    );
    assert_eq!(ends[0].verb, "end_session");
}

/// Batch K2c-2 (Executor-Enrollment §3.1.1, D5 and D8): a hosted session past
/// its hard deadline (placed plus the maximum session lifetime) is ended on
/// its executor whether or not it has a `session_instance` lease. A session
/// placed on a managed host has none, and before K2c-2 the reaper ended only
/// sessions that had one, so a guest-mode host's guest outlived the session
/// until the host's own deadline sweep. One `EndSession` however many passes
/// see it; a session within its deadline is not ended.
#[tokio::test]
async fn a_hosted_session_past_its_deadline_is_ended_without_a_lease() {
    let db = Database::open_in_memory().await.expect("db");
    let pool = db.pool().clone();
    let cloud = MockCloud::new("aws-ec2");
    let tenant = ah_local_db::TenantContext::default();
    let mut config = config();
    config.max_session_lifetime = Duration::from_secs(3_600);
    // Placed two hours ago (past its one-hour lifetime), and placed just now.
    let placements = [
        (
            "session-old",
            chrono::Utc::now() - chrono::Duration::hours(2),
        ),
        ("session-new", chrono::Utc::now()),
    ];
    for (session_id, placed_at) in placements {
        let mut record: ah_local_db::SessionRecord = placed_session_record(session_id);
        record.status = "completed".to_string();
        ah_local_db::SessionStore::new(&pool, &tenant)
            .insert(&record)
            .await
            .expect("session");
        ah_local_db::HostedExecutorAssignmentStore::new(&pool)
            .assign(ah_local_db::NewHostedExecutorAssignment {
                session_id,
                org_id: tenant.org_id().as_ref(),
                team_id: None,
                executor_id: "managed-host",
                executor_session_id: session_id,
                command_id: &format!("launch-{session_id}"),
                request_payload: r#"{"method":"heartbeat","executor_id":"x"}"#,
            })
            .await
            .expect("assign");
        sqlx::query("UPDATE hosted_executor_assignments SET assigned_at = ? WHERE session_id = ?")
            .bind(placed_at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
            .bind(session_id)
            .execute(&pool)
            .await
            .expect("backdate the placement");
    }
    let mut ended = Vec::new();
    for _ in 0..2 {
        let r = reconciler(
            pool.clone(),
            cloud.clone(),
            StubLiveness::new(&[]),
            config.clone(),
        );
        ended.extend(r.reconcile_once().await.sessions_ended_at_deadline);
    }
    assert_eq!(
        ended,
        vec!["session-old".to_string()],
        "ended once, by the first pass"
    );
    let commands = ah_local_db::CommandStore::new(&pool);
    let mut ends = Vec::new();
    while let Some(command) = commands
        .claim_next_for(
            "gw",
            &[ah_local_db::OwnedExecutor::untenanted("managed-host")],
            60,
        )
        .await
        .expect("claim")
    {
        ends.push(command);
    }
    assert_eq!(ends.len(), 1, "{ends:?}");
    assert_eq!(
        ends[0].command_id,
        ah_local_db::end_session_command_id("session-old")
    );
    assert_eq!(ends[0].verb, "end_session");
}

fn placed_session_record(id: &str) -> ah_local_db::SessionRecord {
    ah_local_db::SessionRecord {
        id: id.to_string(),
        task_id: None,
        role: None,
        project_id: None,
        repo_id: None,
        workspace_id: None,
        agent_id: None,
        runtime_id: None,
        multiplexer_kind: None,
        mux_session: None,
        mux_window: None,
        pane_left: None,
        pane_right: None,
        pid_agent: None,
        status: "queued".to_string(),
        log_path: None,
        workspace_path: None,
        started_at: "2026-11-05T00:00:00Z".to_string(),
        ended_at: None,
        agent_config: None,
        runtime_config: None,
        parent_session_ids: None,
        continues_from: None,
        forked_from_session_id: None,
        forked_from_moment_id: None,
        forked_from_snapshot_id: None,
        agentharborfs_branch_id: None,
        base_snapshot_id: None,
        head_snapshot_id: None,
        starting_point_selection_kind: None,
        starting_point_artifact_identity: None,
        starting_point_fallback_reason: None,
        associated_account: None,
        associated_provider: None,
        account_lineage: Vec::new(),
        effective_allowed_providers: None,
        effective_allowed_accounts: None,
        history_exposed_repositories: Vec::new(),
        priority: Default::default(),
        origin_front_end: Default::default(),
        workspace_facts: None,
        governing_data_sources: Vec::new(),
    }
}

/// FHA-M8 (G5), FHA-AREQ8: every effect of a reconcile pass carries the term
/// of the reconciler's singleton lease. A replica whose term a peer has
/// superseded (it was released, or it expired and the peer claimed the job)
/// must take no effect: the orphan stays, the lease is untouched and the pass
/// reports it stopped. The current holder then reaps it. Fails if the pass
/// does not check its term before acting.
#[tokio::test]
async fn a_reconcile_pass_under_a_superseded_term_takes_no_effect() {
    use ah_cli::agent::reconciler::RECONCILER_JOB;
    use ah_local_db::SingletonLeaseStore;

    let db = Database::open_in_memory().await.expect("db");
    let pool = db.pool().clone();
    let store = LeaseStore::new(&pool);
    let cloud = MockCloud::new("aws-ec2");
    let lease_id = "lease-orphan-fenced";
    intend_lease(&store, lease_id, LeaseKind::SessionInstance, "aws-ec2").await;
    cloud.seed_tagged("vm-orphan-fenced", lease_id, VmState::Running);
    tokio::time::sleep(Duration::from_millis(5)).await;
    let before = store.get(lease_id).await.unwrap().unwrap();

    // Replica `a` held the job; `b` holds it now.
    let leases = SingletonLeaseStore::new(&pool, DEPLOYMENT);
    let a_term = leases.claim(RECONCILER_JOB, "a", 30).await.unwrap().expect("a holds");
    assert!(leases.release(RECONCILER_JOB, "a", a_term).await.unwrap());
    let b_term = leases.claim(RECONCILER_JOB, "b", 30).await.unwrap().expect("b takes over");
    assert_ne!(a_term, b_term);

    let liveness = StubLiveness::new(&[]) as Arc<dyn SessionLiveness>;
    let stale = reconciler(pool.clone(), cloud.clone(), liveness.clone(), config()).with_fence(
        RECONCILER_JOB,
        leases.clone(),
        "a".to_string(),
    );
    let report = stale.reconcile_once_as(Some(a_term)).await;
    assert!(
        report.fenced_out,
        "the stale holder's pass must stop; report={report:?}"
    );
    assert!(report.reaped.is_empty(), "report={report:?}");
    assert!(
        cloud.present("vm-orphan-fenced"),
        "the stale holder deleted nothing"
    );
    assert!(
        !cloud.calls().iter().any(|c| c.starts_with("delete_vm")),
        "calls={:?}",
        cloud.calls()
    );
    let after = store.get(lease_id).await.unwrap().unwrap();
    assert_eq!(
        after.state, before.state,
        "the stale holder left the lease as it was"
    );
    assert_eq!(after.vm_id, before.vm_id);

    let current = reconciler(pool.clone(), cloud.clone(), liveness, config()).with_fence(
        RECONCILER_JOB,
        leases,
        "b".to_string(),
    );
    let report = current.reconcile_once_as(Some(b_term)).await;
    assert!(!report.fenced_out, "report={report:?}");
    assert!(
        report.reaped.contains(&lease_id.to_string()),
        "report={report:?}"
    );
    assert!(!cloud.present("vm-orphan-fenced"));
}

/// FHA-M9 (G2): `reconciler_on_a_does_not_reap_bs_executor`. Replica A runs the
/// reconciler; two executors of one organization are connected to replica B,
/// so A's own presence registry sees neither. Only `exec-on-b` still holds its
/// own `executor_gateways` row live (B renews it); `exec-gone`'s row has
/// expired. A must keep `exec-on-b`'s session and reap `exec-gone`'s: the
/// liveness is the executor's own row, never another executor's of the same
/// organization. The presence rows are the real `executor_gateways` store and
/// database time; only the cloud is the M3 mock (see this file's header).
#[tokio::test]
async fn reconciler_on_a_does_not_reap_bs_executor() {
    use ah_cli::agent::reconciler::PresenceLiveness;
    use ah_local_db::{DEFAULT_CELL_ID, ExecutorGatewayStore};
    use ah_rest_server::config::DeploymentMode;
    use ah_rest_server::executor_presence::{ExecutorPresenceRegistry, PresenceConfig};

    let db = Database::open_in_memory().await.expect("db");
    let pool = db.pool().clone();
    let store = LeaseStore::new(&pool);
    let cloud = MockCloud::new("aws-ec2");
    for (lease_id, vm, executor) in [
        ("lease-on-b", "vm-on-b", "exec-on-b"),
        ("lease-gone", "vm-gone", "exec-gone"),
    ] {
        intend_lease(&store, lease_id, LeaseKind::SessionInstance, "aws-ec2").await;
        store.record_substrate_id(lease_id, Some(vm), None).await.unwrap();
        store.mark_running(lease_id, Some(executor)).await.unwrap();
        cloud.seed_tagged(vm, lease_id, VmState::Running);
    }
    let org = store.get("lease-on-b").await.unwrap().unwrap().org_id;
    // Replica B is a registered node (`executor_gateways.owner_node` names one).
    ah_local_db::ServerNodeStore::new(&pool)
        .register("replica-b", "v", "internal")
        .await
        .unwrap();
    let gateways = ExecutorGatewayStore::new(&pool);
    // B holds exec-on-b's connection; exec-gone's row is B's but expired.
    gateways
        .claim(DEFAULT_CELL_ID, "exec-on-b", &org, "replica-b", 30)
        .await
        .unwrap();
    gateways
        .claim(DEFAULT_CELL_ID, "exec-gone", &org, "replica-b", -60)
        .await
        .unwrap();

    // Replica A's registry: neither executor is connected here.
    let registry = Arc::new(ExecutorPresenceRegistry::new(PresenceConfig::production()));
    let liveness = PresenceLiveness::with_peers(registry, DeploymentMode::SingleUser, pool.clone())
        as Arc<dyn SessionLiveness>;
    let report = reconciler(pool.clone(), cloud.clone(), liveness, config())
        .reconcile_once()
        .await;

    assert!(
        !report.reaped.contains(&"lease-on-b".to_string()),
        "A must not reap an executor connected to B; report={report:?}"
    );
    assert!(cloud.present("vm-on-b"), "exec-on-b's resource stays");
    assert_eq!(
        store.get("lease-on-b").await.unwrap().unwrap().state,
        LeaseState::Running
    );
    assert!(
        report.reaped.contains(&"lease-gone".to_string()),
        "another executor's live row does not keep exec-gone live; report={report:?}"
    );
    assert!(!cloud.present("vm-gone"));
}

/// Seed the restore scenario on `pool`: a `running` lease the operator asked
/// to terminate, with its resource still at the provider, and an unknown
/// resource (tagged with a lease the restored database does not have).
async fn seed_restore_scenario(pool: &AnyPool, cloud: &MockCloud) {
    let store = LeaseStore::new(pool);
    intend_lease(
        &store,
        "lease-terminated",
        LeaseKind::SessionInstance,
        "aws-ec2",
    )
    .await;
    store
        .record_substrate_id("lease-terminated", Some("vm-terminated"), None)
        .await
        .unwrap();
    store.mark_running("lease-terminated", Some("exec-gone")).await.unwrap();
    store.mark_desired_terminated("lease-terminated").await.unwrap();
    cloud.seed_tagged("vm-terminated", "lease-terminated", VmState::Running);
    cloud.seed_tagged("vm-unknown", "lease-the-restore-lost", VmState::Running);
}

/// M20: `restore_barrier_holds_a_replica_started_mid_restore`. With the
/// durable restore barrier closed, a replica started with its normal
/// reconciler configuration (no restore mode) finds a lease the operator
/// asked to terminate and an unknown resource past its quarantine threshold,
/// and deletes neither: its passes reconcile the restore instead (inventory
/// progress recorded, the restore marked reconciled). After the operator's
/// approval opens the barrier, the reaper deletes the terminated lease's
/// resource. Control: with no restore row the same reconciler reaps at once.
#[tokio::test]
async fn restore_barrier_holds_a_replica_started_mid_restore() {
    use ah_local_db::RestoreBarrierStore;

    // Control: no restore row, the same scenario, the same configuration.
    let control_db = Database::open_in_memory().await.expect("db");
    let control_cloud = MockCloud::new("aws-ec2");
    seed_restore_scenario(control_db.pool(), &control_cloud).await;
    let liveness = StubLiveness::new(&[]) as Arc<dyn SessionLiveness>;
    let control = reconciler(
        control_db.pool().clone(),
        control_cloud.clone(),
        liveness.clone(),
        config(),
    )
    .reconcile_once()
    .await;
    assert!(!control.restore_barrier_closed);
    assert!(
        !control_cloud.present("vm-terminated"),
        "no barrier: the reaper deletes as today"
    );

    let db = Database::open_in_memory().await.expect("db");
    let cloud = MockCloud::new("aws-ec2");
    seed_restore_scenario(db.pool(), &cloud).await;
    let barrier = RestoreBarrierStore::new(db.pool());
    barrier.raise("restore-1", "2026-01-01T00:00:00Z").await.unwrap();

    // The replica's normal configuration: no restore mode, tight quarantine
    // thresholds (1 ms, two scans), so only the barrier stands in the way.
    let replica = reconciler(db.pool().clone(), cloud.clone(), liveness, config());
    for pass in 0..3 {
        let report = replica.reconcile_once().await;
        assert!(report.restore_barrier_closed, "pass {pass}: {report:?}");
        assert!(report.reaped.is_empty(), "pass {pass}: {report:?}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(
        cloud.present("vm-terminated"),
        "the terminated lease's resource is kept"
    );
    assert!(cloud.present("vm-unknown"), "the unknown resource is kept");
    assert!(
        !cloud
            .calls()
            .iter()
            .any(|c| c.starts_with("delete_vm") || c.starts_with("stop_vm")),
        "no destructive provider call under a closed barrier: {:?}",
        cloud.calls()
    );
    let row = barrier.list().await.unwrap().remove(0);
    assert!(
        row.inventory_progress.get("aws-ec2").is_some_and(|progress| matches!(
            progress,
            ah_local_db::restore_barriers::InventoryProgress::Inventoried { .. }
        )),
        "the pass recorded the account's inventory: {row:?}"
    );
    assert!(
        row.reconciled_at.is_some(),
        "every account inventoried: reconciled"
    );

    // The operator approves (runbook step 5): the reaper resumes.
    barrier.approve("restore-1", "ops", Some("reviewed")).await.unwrap();
    let report = replica.reconcile_once().await;
    assert!(!report.restore_barrier_closed, "{report:?}");
    assert!(
        report.reaped.contains(&"lease-terminated".to_string()),
        "the reaper deletes the terminated lease's resource once approved: {report:?}"
    );
    assert!(!cloud.present("vm-terminated"));
}
