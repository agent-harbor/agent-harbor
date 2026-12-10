// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable-Execution-State-and-HA M2 verification tests.
//!
//! These drive the [`CloudVmSessionLauncher`] write-through against a
//! MOCK cloud adapter (a `CloudOrchestrator` backed by an in-memory VM
//! table) so the §5 lease sequence is exercised with real assertions and
//! no network / cloud bill.
//!
//! Covered (exact M2 verification names):
//! - `cloud_launcher_records_lease_then_creates`
//! - `cloud_launcher_terminal_after_delete_confirmed`
//! - `routing_launcher_dispatches_cloud_ids`
//!
//! And AWP2's `aws_daemon_teardown_tears_the_run_down_from_its_ledger`
//! (`milestones/2026-11-25-AWS-Provisioning-Contract.milestones.org`), whose
//! AWS endpoints are recording mock servers.
//!
//! And Agent Session Supervision M4 deliverable 9's
//! `test_session_supervision_cloud_vm_outbox_launch_claims_no_ledger_row`,
//! which uses the same mock cloud (and the file's `RecordingLauncher` as the
//! router's unused local-VM leg) to show that a cloud launch claims no
//! session obligation in its ledger.

use std::sync::{Arc, Mutex};

use ah_cli::agent::cloud_vm_session_launcher::{CloudVmSessionLauncher, LeaseIdentity};
use ah_cli::agent::devcontainer_session_launcher::RoutingVmSessionLauncher;
use ah_cloud_bootstrap::BootstrapPayload;
use ah_cloud_vm::CloudOrchestrator;
use ah_local_db::{AnyPool, Database, IntendParams, LeaseKind, LeaseState, LeaseStore};
use ah_rest_server::vm_session_launcher::{VmLaunchSpec, VmSessionLauncher};
use ah_vm::{
    BootstrapCarrierPolicy, ExecOptions, ExecResult, SshEndpoint, VmCreateOptions, VmError, VmId,
    VmInfo, VmOrchestrator, VmState,
};

// ---------------------------------------------------------------------------
// Mock cloud orchestrator
// ---------------------------------------------------------------------------

/// A `CloudOrchestrator` whose `create_vm_with_bootstrap` records, at the
/// moment it runs, whether the durable `creating` lease row already
/// existed — so a test can prove the launcher committed `intend()`
/// BEFORE calling the substrate (§5 step 1 → step 2 ordering, I1).
///
/// It also tracks the in-memory VM table so `delete_vm` + `list_vms`
/// model the I3 "confirm gone" inventory.
struct MockCloudOrchestrator {
    cloud_id: &'static str,
    /// The pool the launcher writes leases through; the mock reads it
    /// inside `create_vm_with_bootstrap` to observe lease state.
    pool: AnyPool,
    /// The lease id the launcher will use, so the mock can look it up.
    expected_lease_id: String,
    /// Runtime handle captured at construction so the synchronous
    /// `create_vm_with_bootstrap` (which runs on a `spawn_blocking`
    /// thread) can drive an async lease read without nesting runtimes.
    rt: tokio::runtime::Handle,
    /// Observed lease state at the instant `create_vm_with_bootstrap`
    /// ran. `Some(Some(state))` = row existed in that state;
    /// `Some(None)` = no row yet; `None` = create never ran.
    lease_state_at_create: Mutex<Option<Option<LeaseState>>>,
    /// In-memory VM table: ids currently "live" in the cloud.
    vms: Mutex<Vec<VmId>>,
    /// Ordered log of substrate method names the launcher invoked.
    calls: Mutex<Vec<String>>,
    /// Monotonic id source.
    next_id: Mutex<u64>,
    /// I2: the tag map the launcher passed to
    /// `create_vm_with_bootstrap`, recorded so a test can prove the
    /// `ah-lease-id` / `ah-owner` tags actually reached the create call
    /// and were stamped onto the (modelled) created resource.
    tags_at_create: Mutex<Option<std::collections::BTreeMap<String, String>>>,
    /// I2: per-vm tag map, modelling the substrate stamping the tags onto
    /// the created resource (so the resource "carries" the tags).
    resource_tags:
        Mutex<std::collections::HashMap<VmId, std::collections::BTreeMap<String, String>>>,
    /// S6: the `opts.image` the launcher passed at create time, recorded so a
    /// test can prove the base image is threaded (and the session id is NOT
    /// overloaded as the image).
    image_at_create: Mutex<Option<String>>,
}

impl MockCloudOrchestrator {
    fn new(cloud_id: &'static str, pool: AnyPool, expected_lease_id: String) -> Arc<Self> {
        Arc::new(Self {
            cloud_id,
            pool,
            expected_lease_id,
            rt: tokio::runtime::Handle::current(),
            lease_state_at_create: Mutex::new(None),
            vms: Mutex::new(Vec::new()),
            calls: Mutex::new(Vec::new()),
            next_id: Mutex::new(1),
            tags_at_create: Mutex::new(None),
            resource_tags: Mutex::new(std::collections::HashMap::new()),
            image_at_create: Mutex::new(None),
        })
    }

    fn record(&self, m: &str) {
        self.calls.lock().unwrap().push(m.to_string());
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn lease_state_at_create(&self) -> Option<Option<LeaseState>> {
        *self.lease_state_at_create.lock().unwrap()
    }

    /// The tag map observed at create time (I2 proof).
    fn tags_at_create(&self) -> Option<std::collections::BTreeMap<String, String>> {
        self.tags_at_create.lock().unwrap().clone()
    }

    /// The tag map stamped onto a created resource (I2 proof).
    fn resource_tags(&self, vm_id: &str) -> Option<std::collections::BTreeMap<String, String>> {
        self.resource_tags.lock().unwrap().get(vm_id).cloned()
    }

    /// The `opts.image` observed at create time (S6 proof).
    fn image_at_create(&self) -> Option<String> {
        self.image_at_create.lock().unwrap().clone()
    }
}

impl VmOrchestrator for MockCloudOrchestrator {
    fn id(&self) -> &'static str {
        self.cloud_id
    }
    fn name(&self) -> &'static str {
        "Mock Cloud Orchestrator"
    }
    fn supported_platforms(&self) -> &'static [&'static str] {
        &["linux", "macos", "windows"]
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
    fn create_vm_with_bootstrap_carrier_policy(
        &self,
        _opts: &VmCreateOptions,
        _policy: BootstrapCarrierPolicy,
    ) -> Result<VmId, VmError> {
        self.record("create_vm_with_bootstrap_carrier_policy");
        Err(VmError::Other(
            "production cloud launcher selected local image-build bootstrap policy".to_string(),
        ))
    }
    fn start_vm(&self, _vm: &VmId) -> Result<(), VmError> {
        Ok(())
    }
    fn stop_vm(&self, _vm: &VmId, _force: bool) -> Result<(), VmError> {
        Ok(())
    }
    fn delete_vm(&self, vm: &VmId, _force: bool) -> Result<(), VmError> {
        self.record("delete_vm");
        let mut vms = self.vms.lock().unwrap();
        if let Some(pos) = vms.iter().position(|v| v == vm) {
            vms.remove(pos);
            Ok(())
        } else {
            Err(VmError::NotFound(vm.clone()))
        }
    }
    fn get_vm(&self, vm: &VmId) -> Result<VmInfo, VmError> {
        let vms = self.vms.lock().unwrap();
        if vms.iter().any(|v| v == vm) {
            Ok(vm_info(vm))
        } else {
            Err(VmError::NotFound(vm.clone()))
        }
    }
    fn list_vms(&self) -> Result<Vec<VmInfo>, VmError> {
        self.record("list_vms");
        Ok(self.vms.lock().unwrap().iter().map(|v| vm_info(v)).collect())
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
        Err(VmError::NotAvailable(self.cloud_id))
    }
}

impl CloudOrchestrator for MockCloudOrchestrator {
    fn cloud_id(&self) -> &'static str {
        self.cloud_id
    }

    fn create_vm_with_bootstrap(
        &self,
        opts: &VmCreateOptions,
        _bootstrap: &BootstrapPayload,
        tags: &std::collections::BTreeMap<String, String>,
    ) -> Result<VmId, VmError> {
        self.record("create_vm_with_bootstrap");
        // S6: record the image the launcher passed so a test can prove the
        // base image is threaded and the session id is NOT used as the image.
        *self.image_at_create.lock().unwrap() = Some(opts.image.to_string());

        // ---- I2 ASSERTION POINT ----
        // Record the tag map the launcher passed so a test can prove the
        // `ah-lease-id` / `ah-owner` tags reached the create call (not
        // dropped). A real adapter stamps these onto the substrate; we
        // model that by attaching them to the created resource below.
        *self.tags_at_create.lock().unwrap() = Some(tags.clone());

        // ---- ORDERING ASSERTION POINT (I1) ----
        // Observe the durable lease state at the exact moment the
        // substrate create runs. If the launcher honoured "intend before
        // action", the `creating` row is already committed here.
        let observed = self.rt.block_on(async {
            let store = LeaseStore::new(&self.pool);
            store.get(&self.expected_lease_id).await.unwrap().map(|l| l.state)
        });
        *self.lease_state_at_create.lock().unwrap() = Some(observed);

        let mut next = self.next_id.lock().unwrap();
        let vm_id = format!("mock-cloud-vm-{}", *next);
        *next += 1;
        self.vms.lock().unwrap().push(vm_id.clone());
        // Model the substrate stamping the tags onto the created resource.
        self.resource_tags.lock().unwrap().insert(vm_id.clone(), tags.clone());
        Ok(vm_id)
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

// ---------------------------------------------------------------------------
// Recording stub for the routing test
// ---------------------------------------------------------------------------

/// A trivial `VmSessionLauncher` that records the orchestrator id of
/// every `launch()` it receives. Used to prove the router dispatched a
/// given id to a given substrate.
struct RecordingLauncher {
    label: &'static str,
    seen: Mutex<Vec<String>>,
}

impl RecordingLauncher {
    fn new(label: &'static str) -> Arc<Self> {
        Arc::new(Self {
            label,
            seen: Mutex::new(Vec::new()),
        })
    }
    fn seen(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl VmSessionLauncher for RecordingLauncher {
    async fn launch(&self, spec: &VmLaunchSpec) -> Result<(), String> {
        self.seen.lock().unwrap().push(spec.vm_orchestrator.clone());
        let _ = self.label;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn spec(orchestrator: &str, jti: &str) -> VmLaunchSpec {
    VmLaunchSpec {
        vm_orchestrator: orchestrator.to_string(),
        vm_name: "session-vm".to_string(),
        allow_kvm: None,
        base_image: None,
        starting_point_selection: None,
        cpus: None,
        memory_mb: None,
        disk_gb: None,
        bootstrap_jwt: "jwt".to_string(),
        bootstrap_jti: jti.to_string(),
        server_url: "https://127.0.0.1:4111".to_string(),
        fleet_url: Some("https://127.0.0.1:4433".to_string()),
        server_ca_pin_sha256: String::new(),
        org_id: "tenant-1".to_string(),
        project_id: Some("proj-1".to_string()),
        runtime_env: std::collections::BTreeMap::new(),
        session_id: None,
        session_deadline_unix: None,
        fs_snapshots: None,
    }
}

fn identity() -> LeaseIdentity {
    LeaseIdentity {
        deployment_id: "deploy-test".to_string(),
        org_id: "tenant-1".to_string(),
        team_id: "org-1".to_string(),
        region: Some("us-east-1".to_string()),
        tenant_trust: ah_cli::agent::session_isolation::TenantTrust::MutuallyUntrusted,
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// M2: launching a cloud session writes a `creating` lease BEFORE the
/// adapter create call. We assert ordering directly: the mock adapter
/// records the lease state observed AT THE INSTANT
/// `create_vm_with_bootstrap` runs, and it must already be `creating`.
#[tokio::test]
async fn cloud_launcher_records_lease_then_creates() {
    let db = Database::open_in_memory().await.expect("in-memory db");
    let pool = db.pool().clone();
    let jti = "ordering-jti";
    let lease_id = format!("lease-{jti}");

    let mock = MockCloudOrchestrator::new("aws-ec2", pool.clone(), lease_id.clone());
    let launcher = CloudVmSessionLauncher::new(mock.clone(), pool.clone(), identity());

    // Before launch: no lease row exists.
    let store = LeaseStore::new(&pool);
    assert!(
        store.get(&lease_id).await.unwrap().is_none(),
        "no lease should exist before launch"
    );

    let handle = launcher.intend_and_create(&spec("aws-ec2", jti)).await.expect("launch");

    // The mock observed the `creating` row AT create time → intend() was
    // committed strictly before the substrate create (I1).
    assert_eq!(
        mock.lease_state_at_create(),
        Some(Some(LeaseState::Creating)),
        "the `creating` lease row must exist before create_vm_with_bootstrap runs"
    );

    // And the substrate create did run (it returned a vm id recorded on
    // the lease).
    assert!(mock.calls().iter().any(|c| c == "create_vm_with_bootstrap"));
    assert!(
        !mock.calls().iter().any(|c| c == "create_vm_with_bootstrap_carrier_policy"),
        "production cloud sessions must use the provider carrier-bearing create path"
    );
    let lease = store.get(&lease_id).await.unwrap().expect("lease row");
    assert_eq!(lease.state, LeaseState::Creating);
    assert_eq!(lease.vm_id.as_deref(), Some(handle.vm_id.as_str()));
    assert_eq!(lease.orchestrator, "aws-ec2");
}

/// M2: the lease reaches `terminated` only after `delete_vm` + a `list`
/// confirms absence (I3). We assert: (a) before delete, the resource is
/// listed and the lease is NOT terminal; (b) after teardown, `delete_vm`
/// AND `list_vms` were both invoked and the lease is terminal.
#[tokio::test]
async fn cloud_launcher_terminal_after_delete_confirmed() {
    let db = Database::open_in_memory().await.expect("in-memory db");
    let pool = db.pool().clone();
    let jti = "teardown-jti";
    let lease_id = format!("lease-{jti}");

    let mock = MockCloudOrchestrator::new("hetzner-cloud", pool.clone(), lease_id.clone());
    let launcher = CloudVmSessionLauncher::new(mock.clone(), pool.clone(), identity());
    let store = LeaseStore::new(&pool);

    let handle = launcher.intend_and_create(&spec("hetzner-cloud", jti)).await.expect("launch");
    launcher.mark_enrolled(&handle, Some("exec-1")).await.expect("enroll");

    // Running, and the resource is present in the cloud inventory.
    let lease = store.get(&lease_id).await.unwrap().unwrap();
    assert_eq!(lease.state, LeaseState::Running);
    assert!(
        mock.list_vms().unwrap().iter().any(|v| v.id == handle.vm_id),
        "the resource is present before teardown"
    );
    assert_ne!(lease.state, LeaseState::Terminated);

    // Teardown: delete + confirm-gone → terminal.
    let report = launcher.teardown(&handle).await.expect("teardown");
    assert!(
        report.is_none(),
        "a substrate other than a contract AWS run verifies no run teardown"
    );

    // Both delete AND a confirming list ran, in that order.
    let calls = mock.calls();
    let del = calls.iter().position(|c| c == "delete_vm").expect("delete_vm called");
    let lst = calls
        .iter()
        .enumerate()
        .skip(del + 1)
        .find(|(_, c)| *c == "list_vms")
        .map(|(i, _)| i)
        .expect("list_vms called after delete_vm");
    assert!(lst > del, "list must confirm absence AFTER delete");

    // The resource is gone, and the lease is terminal.
    assert!(
        !mock.list_vms().unwrap().iter().any(|v| v.id == handle.vm_id),
        "resource must be absent after delete"
    );
    let lease = store.get(&lease_id).await.unwrap().unwrap();
    assert_eq!(
        lease.state,
        LeaseState::Terminated,
        "lease terminal only after delete + list confirmed absence (I3)"
    );
    assert_eq!(lease.desired.as_str(), "terminated");
}

/// M2 / I2: the lease+owner tags actually reach the created cloud
/// resource. The mock adapter inspects the tag map passed to
/// `create_vm_with_bootstrap` (it does NOT ignore it) and records the
/// tags it stamps onto the created resource; we assert both
/// `ah-lease-id=<lease_id>` and `ah-owner=<deployment-id>` are present —
/// the reconciler-by-tag invariant (I2) for the wired path.
#[tokio::test]
async fn cloud_launcher_create_carries_lease_and_owner_tags() {
    let db = Database::open_in_memory().await.expect("in-memory db");
    let pool = db.pool().clone();
    let jti = "tags-jti";
    let lease_id = format!("lease-{jti}");

    let mock = MockCloudOrchestrator::new("aws-ec2", pool.clone(), lease_id.clone());
    let launcher = CloudVmSessionLauncher::new(mock.clone(), pool.clone(), identity());

    let handle = launcher.intend_and_create(&spec("aws-ec2", jti)).await.expect("launch");

    // The tags reached the create call (not dropped).
    let at_create = mock.tags_at_create().expect("create ran and recorded tags");
    assert_eq!(
        at_create.get("ah-lease-id").map(String::as_str),
        Some(lease_id.as_str()),
        "ah-lease-id tag must reach create_vm_with_bootstrap (I2); got {at_create:?}"
    );
    assert_eq!(
        at_create.get("ah-owner").map(String::as_str),
        Some("deploy-test"),
        "ah-owner tag must reach create_vm_with_bootstrap (I2); got {at_create:?}"
    );

    // And the created resource actually carries those tags (the mock
    // models the substrate stamping them, exactly as a real adapter does).
    let stamped = mock.resource_tags(&handle.vm_id).expect("resource carries tags");
    assert_eq!(
        stamped.get("ah-lease-id").map(String::as_str),
        Some(lease_id.as_str())
    );
    assert_eq!(
        stamped.get("ah-owner").map(String::as_str),
        Some("deploy-test")
    );
}

/// S6: a launch carrying an explicit `base_image` threads it into
/// `VmCreateOptions.image`; a launch WITHOUT one must NOT overload the session
/// id (`vm_name`) as the image — it falls back to the `"default"` sentinel so
/// the adapter resolves its own base image (the bug: GCP/OCI/Hetzner/Azure/DO/
/// OpenStack got `image=session_id` → image-not-found).
#[tokio::test]
async fn launch_threads_base_image_and_never_uses_session_id_as_image() {
    // (a) explicit base image is threaded verbatim.
    {
        let db = Database::open_in_memory().await.expect("in-memory db");
        let pool = db.pool().clone();
        let jti = "img-jti";
        let lease_id = format!("lease-{jti}");
        let mock = MockCloudOrchestrator::new("aws-ec2", pool.clone(), lease_id.clone());
        let launcher = CloudVmSessionLauncher::new(mock.clone(), pool.clone(), identity());
        let mut s = spec("aws-ec2", jti);
        s.base_image = Some("ami-deadbeef".to_string());
        launcher.intend_and_create(&s).await.expect("launch");
        assert_eq!(
            mock.image_at_create().as_deref(),
            Some("ami-deadbeef"),
            "explicit base_image must reach VmCreateOptions.image"
        );
    }
    // (b) no base image → the `"default"` sentinel, NEVER the session id.
    {
        let db = Database::open_in_memory().await.expect("in-memory db");
        let pool = db.pool().clone();
        let jti = "noimg-jti";
        let lease_id = format!("lease-{jti}");
        let mock = MockCloudOrchestrator::new("aws-ec2", pool.clone(), lease_id.clone());
        let launcher = CloudVmSessionLauncher::new(mock.clone(), pool.clone(), identity());
        let s = spec("aws-ec2", jti); // base_image: None, vm_name: "session-vm"
        launcher.intend_and_create(&s).await.expect("launch");
        let image = mock.image_at_create().expect("create ran");
        assert_ne!(
            image, s.vm_name,
            "the session id must NEVER be used as the image"
        );
        assert_eq!(
            image, "default",
            "no base image → the adapter-resolved default sentinel"
        );
    }
}

/// M2/M4: the PRODUCTION handler/session-driver path drives the full §5
/// lease lifecycle THROUGH THE OPERATIONS OUTBOX. This test exercises the
/// exact trait calls the REST handler
/// (`crates/ah-rest-server/src/handlers/vm_sessions.rs`) makes, in the same
/// order — `launch()` → (worker creates) → `on_enrolled()` (post-enrollment)
/// → `teardown()` (post agent-run) → (worker deletes) — against the SAME
/// production object the daemon installs on `AppState` (the
/// `RoutingVmSessionLauncher`).
///
/// As of M4 `launch()`/`teardown()` no longer touch the provider INLINE:
/// `launch()` commits the `creating` lease + a create `operations` row in one
/// txn, and the **operations worker** performs the provider create (with the
/// stable idempotency token, only while the shard epoch is current). Teardown
/// flips the goal + enqueues a delete op the worker performs (delete → confirm
/// gone → terminal, I3). This test drives the worker between the trait calls,
/// proving the same invariants the inline path proved — now via the outbox:
/// intent-before-create ordering (I1), tags reach create (I2), terminal only
/// after delete+confirm (I3) — and the lease progresses
/// `creating → running → desired_terminated → terminated`.
#[tokio::test]
async fn handler_path_drives_lease_creating_to_terminated() {
    let db = Database::open_in_memory().await.expect("in-memory db");
    let pool = db.pool().clone();
    let jti = "handler-path-jti";
    let lease_id = format!("lease-{jti}");

    let mock = MockCloudOrchestrator::new("aws-ec2", pool.clone(), lease_id.clone());
    // The production object: a RoutingVmSessionLauncher with the cloud
    // launcher wired in (exactly what the daemon installs on AppState).
    let cloud = CloudVmSessionLauncher::new(mock.clone(), pool.clone(), identity())
        as Arc<dyn VmSessionLauncher>;
    let local_vm = RecordingLauncher::new("vm") as Arc<dyn VmSessionLauncher>;
    let router: Arc<dyn VmSessionLauncher> =
        RoutingVmSessionLauncher::with_cloud(local_vm, None, Some(cloud));

    let store = LeaseStore::new(&pool);
    let launch_spec = spec("aws-ec2", jti);

    // The worker's orchestrator registry (the daemon resolves these from env;
    // here we inject the same mock the launcher uses, keyed by cloud id).
    let mut orchs: std::collections::BTreeMap<String, Arc<dyn CloudOrchestrator>> =
        std::collections::BTreeMap::new();
    orchs.insert("aws-ec2".to_string(), mock.clone());

    // --- Step (2) in the handler: launch() commits `creating` + create OP.
    //     The provider is NOT touched yet (the worker does that). ---
    router.launch(&launch_spec).await.expect("handler launch");
    let lease = store.get(&lease_id).await.unwrap().expect("lease exists after launch");
    assert_eq!(
        lease.state,
        LeaseState::Creating,
        "launch commits `creating`"
    );
    assert!(
        lease.vm_id.is_none(),
        "launch does NOT create inline; vm_id is only set once the worker runs"
    );
    assert!(
        !mock.calls().iter().any(|c| c == "create_vm_with_bootstrap"),
        "the provider was NOT called inline by launch()"
    );

    // --- The OPERATIONS WORKER claims the create op and performs the provider
    //     create (with the stable token), recording vm_id on the lease. ---
    ah_cli::agent::operations_worker::drain_once(&pool, &orchs, "node-a", "deploy-test").await;

    // I1: the `creating` lease row existed BEFORE the substrate create ran
    // (the worker observed `creating` at create time — intent-before-create).
    assert_eq!(
        mock.lease_state_at_create(),
        Some(Some(LeaseState::Creating)),
        "the worker-driven create saw the `creating` lease already committed (I1)"
    );
    let lease = store.get(&lease_id).await.unwrap().unwrap();
    let vm_id = lease.vm_id.clone().expect("vm_id recorded after worker-driven create");
    assert!(
        mock.list_vms().unwrap().iter().any(|v| v.id == vm_id),
        "the resource exists after the worker create"
    );
    // I2: the durable tags reached the create call the worker issued.
    let at_create = mock.tags_at_create().expect("worker create recorded tags");
    assert_eq!(
        at_create.get("ah-lease-id").map(String::as_str),
        Some(lease_id.as_str())
    );
    assert_eq!(
        at_create.get("ah-owner").map(String::as_str),
        Some("deploy-test")
    );

    // --- Step (3) in the handler: on_enrolled() after the presence
    //     registry reports the executor enrolled → lease `running`. ---
    router
        .on_enrolled(&launch_spec, Some("exec-handler"))
        .await
        .expect("handler on_enrolled");
    let lease = store.get(&lease_id).await.unwrap().unwrap();
    assert_eq!(
        lease.state,
        LeaseState::Running,
        "on_enrolled advances to `running`"
    );
    assert_eq!(lease.executor_id.as_deref(), Some("exec-handler"));

    // --- Steps (4)+(5) in the handler: teardown() flips desired + enqueues a
    //     delete op; the worker performs delete → confirm gone → terminal. ---
    router.teardown(&launch_spec).await.expect("handler teardown");
    let lease = store.get(&lease_id).await.unwrap().unwrap();
    assert_eq!(
        lease.desired.as_str(),
        "terminated",
        "teardown flips desired (step 4)"
    );
    assert_ne!(
        lease.state,
        LeaseState::Terminated,
        "teardown alone does NOT mark terminal; the worker does after confirm-gone (I3)"
    );

    // The worker drains the delete op: delete → list-confirm-gone → terminal.
    ah_cli::agent::operations_worker::drain_once(&pool, &orchs, "node-a", "deploy-test").await;
    let lease = store.get(&lease_id).await.unwrap().unwrap();
    assert_eq!(
        lease.state,
        LeaseState::Terminated,
        "lease terminal only after delete + confirm gone (I3, step 5)"
    );

    // The substrate resource was deleted + confirmed absent.
    let calls = mock.calls();
    assert!(
        calls.iter().any(|c| c == "delete_vm"),
        "delete_vm ran: {calls:?}"
    );
    assert!(
        calls.iter().any(|c| c == "list_vms"),
        "list confirmed gone: {calls:?}"
    );
    assert!(
        !mock.list_vms().unwrap().iter().any(|v| v.id == vm_id),
        "resource is gone after teardown"
    );
}

/// M2 / I2: tearing down a lease that has NO recorded `vm_id` (create was
/// intended but never returned/persisted an id) must still flip the goal to
/// `terminated`, so the durable record reflects the teardown intent and the
/// reconciler can resolve + clean up any orphaned resource by its
/// `ah-lease-id`/`ah-owner` tags. It must NOT attempt a substrate `delete_vm`
/// (there is no id to delete) and must NOT mark the lease terminal (only the
/// I3 delete+confirm path may do that).
#[tokio::test]
async fn teardown_with_no_vm_id_flips_desired_terminated() {
    let db = Database::open_in_memory().await.expect("in-memory db");
    let pool = db.pool().clone();
    let jti = "no-vmid-jti";
    let lease_id = format!("lease-{jti}");

    let mock = MockCloudOrchestrator::new("aws-ec2", pool.clone(), lease_id.clone());
    let cloud = CloudVmSessionLauncher::new(mock.clone(), pool.clone(), identity())
        as Arc<dyn VmSessionLauncher>;

    // Intend a `creating` lease directly (NO create call → no vm_id), mirroring
    // a crash between intend() and create returning an id.
    let store = LeaseStore::new(&pool);
    let id = identity();
    store
        .intend(&IntendParams {
            lease_id: lease_id.clone(),
            org_id: id.org_id.clone(),
            team_id: None,
            orchestrator: "aws-ec2".to_string(),
            lease_kind: LeaseKind::SessionInstance,
            session_id: Some("no-vmid-session".to_string()),
            session_group_id: None,
            shard_id: None,
            region: id.region.clone(),
            attributes: None,
            expires_at: None,
        })
        .await
        .expect("intend lease without vm_id");

    let lease = store.get(&lease_id).await.unwrap().expect("lease exists");
    assert!(
        lease.vm_id.is_none(),
        "precondition: lease has no recorded vm_id"
    );
    assert_ne!(
        lease.desired.as_str(),
        "terminated",
        "precondition: goal not yet terminated"
    );

    // Trait-level teardown (the handler path) on a lease with no vm_id.
    cloud.teardown(&spec("aws-ec2", jti)).await.expect("teardown no-vm_id");

    // The goal flipped to terminated…
    let lease = store.get(&lease_id).await.unwrap().unwrap();
    assert_eq!(
        lease.desired.as_str(),
        "terminated",
        "teardown must flip desired=terminated even with no vm_id (records intent for reconciler)"
    );
    // …but the lease is NOT terminal (no delete+confirm happened)…
    assert_ne!(
        lease.state,
        LeaseState::Terminated,
        "lease must not be marked terminal without an I3 delete+confirm"
    );
    // …and no substrate delete was attempted (there was no id to delete).
    assert!(
        !mock.calls().iter().any(|c| c == "delete_vm"),
        "no delete_vm should run when there is no vm_id; calls: {:?}",
        mock.calls()
    );
}

/// M2: the routing launcher sends each cloud orchestrator id to the
/// cloud launcher, and container ids to the devcontainer launcher.
#[tokio::test]
async fn routing_launcher_dispatches_cloud_ids() {
    let cloud = RecordingLauncher::new("cloud");
    let devcontainer = RecordingLauncher::new("devcontainer");
    let local_vm = RecordingLauncher::new("vm");

    let router = RoutingVmSessionLauncher::with_cloud(
        local_vm.clone() as Arc<dyn VmSessionLauncher>,
        Some(devcontainer.clone() as Arc<dyn VmSessionLauncher>),
        Some(cloud.clone() as Arc<dyn VmSessionLauncher>),
    );

    let cloud_ids = [
        "aws-ec2",
        "gcp-compute",
        "azure-vm",
        "oci-compute",
        "hetzner-cloud",
        "digitalocean",
        "ovh-cloud",
        "openstack",
        "kube-pod",
        "kubevirt",
        "nomad-job",
    ];
    for (i, id) in cloud_ids.iter().enumerate() {
        router.launch(&spec(id, &format!("jti-{i}"))).await.expect("route cloud id");
    }

    // Containers route to the devcontainer launcher.
    for (i, id) in ["devcontainer", "docker", "podman"].iter().enumerate() {
        router.launch(&spec(id, &format!("dc-{i}"))).await.expect("route container id");
    }

    // Every cloud id reached the cloud launcher (and nothing else did).
    assert_eq!(cloud.seen(), cloud_ids.to_vec());
    assert_eq!(
        devcontainer.seen(),
        vec![
            "devcontainer".to_string(),
            "docker".to_string(),
            "podman".to_string()
        ]
    );
    // Local VM launcher saw none of the cloud / container ids.
    assert!(
        local_vm.seen().is_empty(),
        "no cloud/container id should reach the local VM launcher; saw {:?}",
        local_vm.seen()
    );
}

/// K2a (Durable-Execution-State-and-HA §2 I1, Executor-Enrollment §3.1.1):
/// the handler reserves a session's instance lease **before** it mints the
/// bootstrap token, so the token can name it. The reservation commits the
/// `creating` intent with its isolation posture and fencing shard, and no
/// create op; the launch that follows reuses that intent and only adds the
/// op, which the worker then creates under the reserved lease.
#[tokio::test]
async fn a_reserved_instance_lease_is_committed_before_the_token_and_reused_by_the_launch() {
    let db = Database::open_in_memory().await.expect("in-memory db");
    let pool = db.pool().clone();
    let jti = "k2a-reserve-jti";
    let lease_id = format!("lease-{jti}");
    let create_op = format!("op-create-{jti}");

    let mock = MockCloudOrchestrator::new("aws-ec2", pool.clone(), lease_id.clone());
    let cloud = CloudVmSessionLauncher::new(mock.clone(), pool.clone(), identity())
        as Arc<dyn VmSessionLauncher>;
    let local_vm = RecordingLauncher::new("vm") as Arc<dyn VmSessionLauncher>;
    let router: Arc<dyn VmSessionLauncher> =
        RoutingVmSessionLauncher::with_cloud(local_vm, None, Some(cloud));
    let store = LeaseStore::new(&pool);
    let ops = ah_local_db::OperationsStore::new(&pool);

    // The handler's view at reservation time: the launch, without its token.
    let mut unminted = spec("aws-ec2", jti);
    unminted.bootstrap_jwt = String::new();
    let reserved = router.reserve_instance_lease(&unminted).await.expect("reserve the lease");
    assert_eq!(
        reserved.as_deref(),
        Some(lease_id.as_str()),
        "the cloud launcher names the session's lease"
    );
    let lease = store.get(&lease_id).await.unwrap().expect("the intent is committed");
    assert_eq!(lease.state, LeaseState::Creating);
    assert_eq!(lease.desired.as_str(), "running");
    assert_eq!(lease.lease_kind, LeaseKind::SessionInstance);
    assert!(
        lease.shard_id.is_some(),
        "the intent records the shard the create op is fenced with"
    );
    assert!(
        lease.attributes.as_deref().is_some_and(|a| a.contains("isolation")),
        "the intent records the isolation posture: {:?}",
        lease.attributes
    );
    assert!(
        ops.state_of(&create_op).await.unwrap().is_none(),
        "no create op exists before the token does"
    );
    let reserved_attributes = lease.attributes.clone();
    let reserved_at = lease.created_at.clone();

    // The launch, now with its token: it reuses the intent and adds the op.
    router
        .launch(&spec("aws-ec2", jti))
        .await
        .expect("launch under the reserved lease");
    let lease = store.get(&lease_id).await.unwrap().expect("still one lease");
    assert_eq!(
        lease.created_at, reserved_at,
        "the launch records no second intent"
    );
    assert_eq!(lease.attributes, reserved_attributes);
    assert!(
        ops.state_of(&create_op).await.unwrap().is_some(),
        "the launch enqueued the create op"
    );

    let mut orchs: std::collections::BTreeMap<String, Arc<dyn CloudOrchestrator>> =
        std::collections::BTreeMap::new();
    orchs.insert("aws-ec2".to_string(), mock.clone());
    ah_cli::agent::operations_worker::drain_once(&pool, &orchs, "node-a", "deploy-test").await;
    assert_eq!(
        mock.lease_state_at_create(),
        Some(Some(LeaseState::Creating)),
        "the create ran under the reserved, still-creating lease"
    );
    assert_eq!(
        mock.tags_at_create()
            .expect("the create recorded its tags")
            .get("ah-lease-id")
            .map(String::as_str),
        Some(lease_id.as_str()),
        "the resource is tagged with the reserved lease"
    );
}

/// K2a: a reservation the handler gave up on (or a concurrent stop tore
/// down) must never get a substrate resource: the launch refuses to create
/// under a lease that is no longer `creating` with goal `running`.
#[tokio::test]
async fn a_torn_down_reservation_never_gets_a_resource() {
    let db = Database::open_in_memory().await.expect("in-memory db");
    let pool = db.pool().clone();
    let jti = "k2a-abandoned-jti";
    let lease_id = format!("lease-{jti}");

    let mock = MockCloudOrchestrator::new("aws-ec2", pool.clone(), lease_id.clone());
    let cloud = CloudVmSessionLauncher::new(mock.clone(), pool.clone(), identity())
        as Arc<dyn VmSessionLauncher>;
    let local_vm = RecordingLauncher::new("vm") as Arc<dyn VmSessionLauncher>;
    let router: Arc<dyn VmSessionLauncher> =
        RoutingVmSessionLauncher::with_cloud(local_vm, None, Some(cloud));

    let mut unminted = spec("aws-ec2", jti);
    unminted.bootstrap_jwt = String::new();
    router.reserve_instance_lease(&unminted).await.expect("reserve the lease");
    router.teardown(&unminted).await.expect("release the reservation");

    let refused = router.launch(&spec("aws-ec2", jti)).await;
    assert!(
        refused.as_ref().is_err_and(|e| e.contains("refusing to create")),
        "a launch under a released reservation must be refused: {refused:?}"
    );
    let ops = ah_local_db::OperationsStore::new(&pool);
    assert!(
        ops.state_of(&format!("op-create-{jti}")).await.unwrap().is_none(),
        "no create op may be enqueued under a released reservation"
    );
    let mut orchs: std::collections::BTreeMap<String, Arc<dyn CloudOrchestrator>> =
        std::collections::BTreeMap::new();
    orchs.insert("aws-ec2".to_string(), mock.clone());
    ah_cli::agent::operations_worker::drain_once(&pool, &orchs, "node-a", "deploy-test").await;
    assert!(
        !mock.calls().iter().any(|c| c == "create_vm_with_bootstrap"),
        "nothing was created: {:?}",
        mock.calls()
    );
}

/// K2a: a cloud id on a deployment with no cloud launcher reserves no lease,
/// so the handler goes on to the launch, which reports the routing error as
/// before (and the session is recorded as failed), instead of the
/// reservation answering it as a lease-store outage.
#[tokio::test]
async fn an_unrouted_launch_reserves_nothing_and_fails_at_launch() {
    let local_vm = RecordingLauncher::new("vm") as Arc<dyn VmSessionLauncher>;
    let router: Arc<dyn VmSessionLauncher> =
        RoutingVmSessionLauncher::with_cloud(local_vm, None, None);
    let mut unminted = spec("aws-ec2", "k2a-unrouted-jti");
    unminted.bootstrap_jwt = String::new();
    assert_eq!(
        router.reserve_instance_lease(&unminted).await,
        Ok(None),
        "nothing to reserve without a launcher"
    );
    let launched = router.launch(&spec("aws-ec2", "k2a-unrouted-jti")).await;
    assert!(
        launched.as_ref().is_err_and(|e| e.contains("no cloud launcher")),
        "the launch reports the missing launcher: {launched:?}"
    );

    // The daemon's cloud launcher likewise reserves nothing for a launch it
    // cannot resolve an orchestrator for; its launch reports why.
    let db = Database::open_in_memory().await.expect("in-memory db");
    let daemon = ah_cli::agent::cloud_vm_session_launcher::DaemonCloudVmSessionLauncher::new(
        db.pool().clone(),
        identity(),
    );
    let mut not_cloud = spec("tart", "k2a-unresolved-jti");
    not_cloud.bootstrap_jwt = String::new();
    assert_eq!(daemon.reserve_instance_lease(&not_cloud).await, Ok(None));
    assert!(daemon.launch(&spec("tart", "k2a-unresolved-jti")).await.is_err());
}

/// K2a review: a stop that lands between a launch's reservation check and the
/// worker's claim of its create op must never get a substrate resource. The
/// handler reserves a session's lease before the token, so such a stop finds
/// the lease, flips its goal to `terminated` and enqueues its delete; the
/// worker then refuses the create, whichever of the two ops runs first.
///
/// Case A: the launch enqueued its create before the stop (the claim order
/// of the outbox). Case B, the race the reservation opened: the stop's delete
/// ran (finding no resource) before the launch, which had already passed its
/// reservation check, enqueued the create; the launch's own second teardown
/// is the same, already finished delete op, so a resource created then would
/// be left behind.
#[tokio::test]
async fn a_create_op_never_runs_under_a_lease_torn_down_before_its_claim() {
    use ah_local_db::{DEFAULT_CELL_ID, EnqueueOp, IdentityTuple, OperationsStore, ShardStore};

    // ---- Case A: create enqueued, then the stop, then the worker. ----
    let db = Database::open_in_memory().await.expect("in-memory db");
    let pool = db.pool().clone();
    let jti = "k2a-review-stop-before-claim";
    let lease_id = format!("lease-{jti}");
    let mock = MockCloudOrchestrator::new("aws-ec2", pool.clone(), lease_id.clone());
    let router: Arc<dyn VmSessionLauncher> = RoutingVmSessionLauncher::with_cloud(
        RecordingLauncher::new("vm") as Arc<dyn VmSessionLauncher>,
        None,
        Some(
            CloudVmSessionLauncher::new(mock.clone(), pool.clone(), identity())
                as Arc<dyn VmSessionLauncher>,
        ),
    );
    let mut unminted = spec("aws-ec2", jti);
    unminted.bootstrap_jwt = String::new();
    router.reserve_instance_lease(&unminted).await.expect("reserve the lease");
    router
        .launch(&spec("aws-ec2", jti))
        .await
        .expect("launch under the reservation");
    router.teardown(&spec("aws-ec2", jti)).await.expect("the concurrent stop");
    let mut orchs: std::collections::BTreeMap<String, Arc<dyn CloudOrchestrator>> =
        std::collections::BTreeMap::new();
    orchs.insert("aws-ec2".to_string(), mock.clone());
    ah_cli::agent::operations_worker::drain_once(&pool, &orchs, "node-a", "deploy-test").await;
    assert!(
        !mock.calls().iter().any(|c| c == "create_vm_with_bootstrap"),
        "case A: nothing may be created under a torn-down lease: {:?}",
        mock.calls()
    );

    // ---- Case B: the stop's delete runs before the create is enqueued. ----
    let db = Database::open_in_memory().await.expect("in-memory db");
    let pool = db.pool().clone();
    let jti = "k2a-review-delete-before-create";
    let lease_id = format!("lease-{jti}");
    let mock = MockCloudOrchestrator::new("aws-ec2", pool.clone(), lease_id.clone());
    let router: Arc<dyn VmSessionLauncher> = RoutingVmSessionLauncher::with_cloud(
        RecordingLauncher::new("vm") as Arc<dyn VmSessionLauncher>,
        None,
        Some(
            CloudVmSessionLauncher::new(mock.clone(), pool.clone(), identity())
                as Arc<dyn VmSessionLauncher>,
        ),
    );
    let mut unminted = spec("aws-ec2", jti);
    unminted.bootstrap_jwt = String::new();
    router.reserve_instance_lease(&unminted).await.expect("reserve the lease");
    router.teardown(&unminted).await.expect("the concurrent stop");
    let mut orchs: std::collections::BTreeMap<String, Arc<dyn CloudOrchestrator>> =
        std::collections::BTreeMap::new();
    orchs.insert("aws-ec2".to_string(), mock.clone());
    ah_cli::agent::operations_worker::drain_once(&pool, &orchs, "node-a", "deploy-test").await;
    // The launch had passed its reservation check: its create op lands now,
    // stamped with the live shard epoch exactly as `launch_via_outbox` does.
    let shard_id = LeaseStore::new(&pool)
        .get(&lease_id)
        .await
        .unwrap()
        .expect("the reserved lease")
        .shard_id
        .expect("the reservation records its shard");
    let epoch = ShardStore::new(&pool)
        .current_epoch(DEFAULT_CELL_ID, &shard_id)
        .await
        .unwrap()
        .unwrap_or(0);
    let create_op = format!("op-create-{jti}");
    OperationsStore::new(&pool)
        .enqueue(&EnqueueOp {
            identity: IdentityTuple::new(
                DEFAULT_CELL_ID,
                identity().team_id,
                shard_id,
                epoch,
                create_op.clone(),
            ),
            lease_id: Some(lease_id.clone()),
            op_type: "create".to_string(),
            payload: None,
        })
        .await
        .expect("the late create op");
    ah_cli::agent::operations_worker::drain_once(&pool, &orchs, "node-a", "deploy-test").await;
    assert!(
        !mock.calls().iter().any(|c| c == "create_vm_with_bootstrap"),
        "case B: a create enqueued after the lease was torn down must not run: {:?}",
        mock.calls()
    );
    assert_eq!(
        OperationsStore::new(&pool)
            .state_of(&create_op)
            .await
            .unwrap()
            .map(|s| s.as_str().to_string()),
        Some("failed".to_string()),
        "the refused create is failed, not left queued"
    );
}

/// K2b (Durable-Execution-State-and-HA §2): the session instance's lease
/// names the session the VM runs, not the VM. The VM keeps its own name: the
/// lease records it as `attributes.vm_name`, which the operations worker
/// creates the resource under (`operations_worker::vm_name_for_lease`, unit
/// tested in `agent::operations_worker::tests`).
#[tokio::test]
async fn the_session_instance_lease_names_its_session_and_the_vm_keeps_its_name() {
    let db = Database::open_in_memory().await.expect("in-memory db");
    let pool = db.pool().clone();
    let jti = "k2b-session-jti";
    let lease_id = format!("lease-{jti}");
    let session_id = format!("vm-session-session-vm-{jti}");

    let mock = MockCloudOrchestrator::new("aws-ec2", pool.clone(), lease_id.clone());
    let cloud = CloudVmSessionLauncher::new(mock.clone(), pool.clone(), identity())
        as Arc<dyn VmSessionLauncher>;
    let mut launch = spec("aws-ec2", jti);
    launch.session_id = Some(session_id.clone());
    let mut unminted = launch.clone();
    unminted.bootstrap_jwt = String::new();

    cloud.reserve_instance_lease(&unminted).await.expect("reserve the lease");
    let lease = LeaseStore::new(&pool).get(&lease_id).await.unwrap().expect("the lease");
    assert_eq!(
        lease.session_id.as_deref(),
        Some(session_id.as_str()),
        "the lease names the session the VM runs, never the VM's name"
    );
    let attributes: serde_json::Value =
        serde_json::from_str(lease.attributes.as_deref().expect("attributes")).unwrap();
    assert_eq!(attributes["vm_name"], "session-vm", "{attributes}");

    // The launch reuses the reservation: the lease still names the session.
    cloud.launch(&launch).await.expect("launch under the reserved lease");
    let lease = LeaseStore::new(&pool).get(&lease_id).await.unwrap().expect("the lease");
    assert_eq!(lease.session_id.as_deref(), Some(session_id.as_str()));
}

/// K2b (Executor-Enrollment §3.1.1, decision D5): the session instance's
/// lease records the session's hard deadline the launch names, the instant
/// its token carries, which the reaper enforces.
#[tokio::test]
async fn the_session_instance_lease_records_its_sessions_deadline() {
    let db = Database::open_in_memory().await.expect("in-memory db");
    let pool = db.pool().clone();
    let jti = "k2b-deadline-jti";
    let lease_id = format!("lease-{jti}");
    let deadline = chrono::Utc::now().timestamp() + 86_400;

    let mock = MockCloudOrchestrator::new("aws-ec2", pool.clone(), lease_id.clone());
    let cloud = CloudVmSessionLauncher::new(mock.clone(), pool.clone(), identity())
        as Arc<dyn VmSessionLauncher>;
    let mut unminted = spec("aws-ec2", jti);
    unminted.session_deadline_unix = Some(deadline);
    unminted.bootstrap_jwt = String::new();

    cloud.reserve_instance_lease(&unminted).await.expect("reserve the lease");
    let lease = LeaseStore::new(&pool).get(&lease_id).await.unwrap().expect("the lease");
    assert_eq!(
        lease.expires_at.as_deref(),
        Some(ah_local_db::unix_to_lease_timestamp(deadline).as_str()),
        "the lease records the session's hard deadline"
    );
}

/// AWP2 (`specs/Cloud-VM-AWS-Account-Contract.md`, AWC-AREQ5 L1, "The
/// ledger" and "Teardown verification"): the daemon launcher's inline
/// teardown ([`CloudVmSessionLauncher::teardown`]) on an AWS adapter that
/// mints contract sessions goes through the run's ledger, as the operations
/// worker's delete does, not through `delete_vm` on the shared adapter.
///
/// Run `lease-daemon-a`'s ledger holds its instance and an image of it; the
/// lease names the instance alone. After the teardown `TerminateInstances`
/// named the instance, `DeregisterImage` named the image (which only the
/// ledger knows), both are closed in the ledger with layer `teardown`, and
/// the lease is terminal. The run's teardown verification follows and is
/// returned: the endpoint keeps one volume of the run, so the report is
/// unverified and names it, while the instance's teardown still succeeded
/// (a verification that finds leftovers never masks the instance's result).
///
/// Vacuity guard: the ledger held both resources open before the teardown,
/// and every describe of the verification is filtered by this run's tag.
/// Negative control: run `lease-daemon-b`'s ledger file is byte for byte
/// unchanged, and its instance and image reach no EC2 call.
///
/// Mocks: STS and EC2 are recording `MockServer`s (AWS has no local mode,
/// EC2 costs money); the database is the in-memory one, and the launcher,
/// the minted-session adapter, the ledger and the verification are the
/// production code. Falsifying mutation (milestone file): restoring the old
/// `delete_vm` call on the shared adapter turns it red.
#[tokio::test(flavor = "multi_thread")]
async fn aws_daemon_teardown_tears_the_run_down_from_its_ledger() {
    use ah_cloud_vm::aws::{AwsEc2Config, AwsEc2Orchestrator, AwsEnvironment};
    use ah_cloud_vm::aws_ledger::{LedgerEvent, LedgerRecord, RunLedger, ledger_file_name};
    use ah_cloud_vm::aws_session::{
        AwsCredentialConfig, AwsCredentialSource, CredentialSelection, WebIdentityConfig,
    };
    use ah_cloud_vm::aws_teardown::{RemainingResource, TeardownPolicy};
    use ah_cloud_vm::mock_http::{CannedResponse, Method, MockServer};
    use std::collections::BTreeMap;

    const RUN: &str = "lease-daemon-a";
    const OTHER_RUN: &str = "lease-daemon-b";
    const KEPT_VOLUME: &str = "vol-0daemonkept";
    let temp = tempfile::TempDir::new().unwrap();
    let token_file = temp.path().join("oidc-token");
    std::fs::write(&token_file, "daemon-oidc-token").unwrap();
    let sts = MockServer::start();
    sts.route(Method::Post, "/", |req| {
        let n = req.body.len();
        CannedResponse::ok_xml(format!(
            "<AssumeRoleWithWebIdentityResponse><AssumeRoleWithWebIdentityResult>\
             <Credentials><AccessKeyId>ASIADAEMON{n:010}</AccessKeyId>\
             <SecretAccessKey>daemon-session-secret</SecretAccessKey>\
             <SessionToken>daemon-session-token</SessionToken>\
             <Expiration>{}</Expiration></Credentials>\
             </AssumeRoleWithWebIdentityResult></AssumeRoleWithWebIdentityResponse>",
            (chrono::Utc::now() + chrono::Duration::hours(1))
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
        ))
    });
    let ec2 = MockServer::start();
    ec2.route(Method::Post, "/", |req| {
        let form: BTreeMap<String, String> =
            url::form_urlencoded::parse(&req.body).into_owned().collect();
        match form.get("Action").map(String::as_str) {
            Some("TerminateInstances") => CannedResponse::ok_xml("<TerminateInstancesResponse/>"),
            Some("DeregisterImage") => CannedResponse::ok_xml("<DeregisterImageResponse/>"),
            // The endpoint keeps one volume of the run after termination.
            Some("DescribeVolumes")
                if form.get("Filter.1.Value.1").map(String::as_str) == Some(RUN) =>
            {
                CannedResponse::ok_xml(format!(
                    "<DescribeVolumesResponse><volumeSet><item><volumeId>{KEPT_VOLUME}\
                     </volumeId></item></volumeSet></DescribeVolumesResponse>"
                ))
            }
            // Every instance is gone once terminated; nothing else remains.
            Some("DescribeInstances") => CannedResponse::ok_xml(
                "<DescribeInstancesResponse><reservationSet/></DescribeInstancesResponse>",
            ),
            Some(action) => CannedResponse::ok_xml(format!("<{action}Response/>")),
            None => CannedResponse::err(400, "no Action"),
        }
    });

    // Each run's ledger, as its launch left it: the instance and an image of
    // it.
    let ledger_dir = temp.path().join("ledger");
    for (run, instance, image) in [
        (RUN, "i-0daemona", "ami-0daemona"),
        (OTHER_RUN, "i-0daemonb", "ami-0daemonb"),
    ] {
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
    let ledger_of = |run: &str| RunLedger::new(&ledger_dir, run).read().unwrap();
    let other_file = ledger_dir.join(ledger_file_name(OTHER_RUN));
    let other_before = std::fs::read(&other_file).unwrap();
    // Vacuity guard: the run's ledger holds both open before the teardown.
    let before = ledger_of(RUN);
    let mut open: Vec<&str> = before.open().iter().map(|r| r.id.as_str()).collect();
    open.sort_unstable();
    assert_eq!(open, ["ami-0daemona", "i-0daemona"], "{before:#?}");

    let (sts_url, ec2_url) = (sts.base_url.clone(), ec2.base_url.clone());
    let adapter_ledger_dir = ledger_dir.clone();
    let shared: Arc<dyn CloudOrchestrator> = tokio::task::spawn_blocking(move || {
        ah_cli::agent::cloud_vm_session_launcher::async_safe_cloud_orchestrator(
            AwsEc2Orchestrator::from_session_credentials(
                AwsEnvironment {
                    endpoint_sts: Some(sts_url),
                    region: Some("us-east-1".to_string()),
                    ..AwsEnvironment::default()
                },
                AwsEc2Config {
                    endpoint_override: Some(ec2_url),
                    credential: AwsCredentialConfig {
                        selection: CredentialSelection::Session(AwsCredentialSource::WebIdentity),
                        role_arn: Some("arn:aws:iam::123456789012:role/ah-provisioner".to_string()),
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

    let db = Database::open_in_memory().await.expect("in-memory db");
    let pool = db.pool().clone();
    let store = LeaseStore::new(&pool);
    store
        .intend(&IntendParams {
            lease_id: RUN.to_string(),
            org_id: "tenant-1".to_string(),
            team_id: None,
            orchestrator: "aws-ec2".to_string(),
            lease_kind: LeaseKind::SessionInstance,
            session_id: Some("session-daemon-a".to_string()),
            session_group_id: None,
            shard_id: None,
            region: None,
            attributes: None,
            expires_at: None,
        })
        .await
        .unwrap();
    store.record_substrate_id(RUN, Some("i-0daemona"), None).await.unwrap();
    let launcher = CloudVmSessionLauncher::new(shared, pool.clone(), identity());
    let handle = launcher
        .handle_for_spec(&spec("aws-ec2", "daemon-a"))
        .await
        .unwrap()
        .expect("the lease's handle");
    assert_eq!(
        (handle.lease_id.as_str(), handle.vm_id.as_str()),
        (RUN, "i-0daemona")
    );

    let policy = TeardownPolicy {
        attempts: 2,
        first_backoff: std::time::Duration::from_millis(10),
        max_backoff: std::time::Duration::from_millis(10),
    };
    let report = launcher
        .teardown_with_policy(&handle, policy)
        .await
        .expect("the instance's teardown succeeds whatever the verification finds")
        .expect("a contract run's teardown is verified");

    let requests: Vec<BTreeMap<String, String>> = ec2
        .captured()
        .iter()
        .map(|r| url::form_urlencoded::parse(&r.body).into_owned().collect())
        .collect();
    let sent = |action: &str, field: &str| -> Vec<String> {
        requests
            .iter()
            .filter(|f| f.get("Action").map(String::as_str) == Some(action))
            .filter_map(|f| f.get(field).cloned())
            .collect()
    };
    assert_eq!(sent("TerminateInstances", "InstanceId.1"), ["i-0daemona"]);
    assert_eq!(
        sent("DeregisterImage", "ImageId"),
        ["ami-0daemona"],
        "the image reaches DeregisterImage from the run's ledger alone"
    );

    // The run's ledger: both closed by the teardown, nothing open.
    let after = ledger_of(RUN);
    assert!(after.open().is_empty(), "{after:#?}");
    let mut closed: Vec<(&str, Option<&str>)> =
        after.closed().map(|r| (r.id.as_str(), r.layer.as_deref())).collect();
    closed.sort_unstable();
    assert_eq!(
        closed,
        [
            ("ami-0daemona", Some("teardown")),
            ("i-0daemona", Some("teardown"))
        ],
        "{after:#?}"
    );
    assert!(
        !after.records.iter().any(|r| r.event == LedgerEvent::TeardownFailed),
        "{after:#?}"
    );
    let lease = store.get(RUN).await.unwrap().unwrap();
    assert_eq!(lease.state, LeaseState::Terminated);

    // The verification's result, apart from the instance's: the kept volume
    // is named, after both attempts, and every describe was by this run.
    assert_eq!(report.run, RUN);
    assert!(!report.verified, "{report:?}");
    assert_eq!(report.attempts, 2, "{report:?}");
    assert_eq!(
        report.remaining,
        [RemainingResource {
            kind: "volume".to_string(),
            id: KEPT_VOLUME.to_string(),
        }]
    );
    // The verification's describes are those by a tag's value (the
    // instance inventory `list_vms` reads is filtered by a tag key).
    let describes: Vec<&BTreeMap<String, String>> = requests
        .iter()
        .filter(|f| f.get("Action").is_some_and(|a| a.starts_with("Describe")))
        .filter(|f| f.get("Filter.1.Name").is_some_and(|n| n.starts_with("tag:")))
        .collect();
    assert_eq!(
        describes.len(),
        16,
        "eight kinds described twice: {describes:?}"
    );
    for describe in describes {
        assert_eq!(
            (
                describe.get("Filter.1.Name").map(String::as_str),
                describe.get("Filter.1.Value.1").map(String::as_str)
            ),
            (Some("tag:ah:run"), Some(RUN)),
            "{describe:?}"
        );
    }

    // Negative control: the other run is untouched.
    assert_eq!(
        std::fs::read(&other_file).unwrap(),
        other_before,
        "another run's ledger is unchanged"
    );
    for id in ["i-0daemonb", "ami-0daemonb"] {
        assert!(
            !requests.iter().any(|f| f.values().any(|v| v == id)),
            "{id} reached no EC2 call"
        );
    }
}

/// Agent Session Supervision M4, deliverable 9 (the `CloudVmOutbox` part of
/// `test_session_supervision_launch_inventory_surfaces_admitted_or_unmanaged`):
/// a cloud session launch, which `PRODUCTION_LAUNCH_INVENTORY` records as
/// `UnmanagedUntilRouted`, commits its lease and create operation and the
/// operations worker creates the VM, and no session obligation is claimed in
/// the same ledger ("A surface not yet routed stays unmanaged ... and claims
/// no ledger row"). The cloud is this file's `MockCloudOrchestrator` (header:
/// no network, no cloud bill); the launcher, the router the daemon installs,
/// the operations worker and the ledger schema are the production ones. The
/// agent itself would run inside the VM (`InVmExecuteAgent`), which this test
/// does not boot.
#[tokio::test]
async fn test_session_supervision_cloud_vm_outbox_launch_claims_no_ledger_row() {
    use ah_session_supervision::{
        ProductionLaunchClassification, ProductionLaunchSurface, production_launch_entry,
    };
    let entry = production_launch_entry(ProductionLaunchSurface::CloudVmOutbox)
        .expect("the surface is inventoried");
    assert!(
        matches!(
            entry.classification,
            ProductionLaunchClassification::UnmanagedUntilRouted { .. }
        ),
        "CloudVmOutbox is no longer recorded as unmanaged ({:?}); a routed surface claims a \
         ledger row, so this test must change with it",
        entry.classification
    );

    let db = Database::open_in_memory().await.expect("in-memory db");
    let pool = db.pool().clone();
    let jti = "unrouted-cloud-jti";
    let lease_id = format!("lease-{jti}");
    let session_id = format!("vm-session-session-vm-{jti}");
    let obligations = || async {
        sqlx::query_scalar::<_, String>("SELECT session_id FROM session_obligations")
            .fetch_all(&pool)
            .await
            .expect("read session_obligations (the ledger table exists)")
    };
    assert!(
        obligations().await.is_empty(),
        "a fresh ledger holds no obligation"
    );

    let mock = MockCloudOrchestrator::new("aws-ec2", pool.clone(), lease_id.clone());
    let cloud = CloudVmSessionLauncher::new(mock.clone(), pool.clone(), identity())
        as Arc<dyn VmSessionLauncher>;
    let router: Arc<dyn VmSessionLauncher> = RoutingVmSessionLauncher::with_cloud(
        RecordingLauncher::new("vm") as Arc<dyn VmSessionLauncher>,
        None,
        Some(cloud),
    );
    let mut launch = spec("aws-ec2", jti);
    launch.session_id = Some(session_id.clone());
    router.launch(&launch).await.expect("cloud launch");
    let mut orchs: std::collections::BTreeMap<String, Arc<dyn CloudOrchestrator>> =
        std::collections::BTreeMap::new();
    orchs.insert("aws-ec2".to_string(), mock.clone());
    ah_cli::agent::operations_worker::drain_once(&pool, &orchs, "node-a", "deploy-test").await;

    // The launch ran: its lease names the session, and the worker created
    // the VM it records.
    let lease = LeaseStore::new(&pool).get(&lease_id).await.unwrap().expect("the lease");
    assert_eq!(lease.session_id.as_deref(), Some(session_id.as_str()));
    let vm_id = lease.vm_id.clone().expect("the worker created the VM");
    assert!(
        mock.list_vms().unwrap().iter().any(|vm| vm.id == vm_id),
        "the VM exists after the worker's create"
    );

    let rows = obligations().await;
    assert!(
        rows.is_empty(),
        "an unrouted cloud launch claimed a ledger row: {rows:?}"
    );
}
