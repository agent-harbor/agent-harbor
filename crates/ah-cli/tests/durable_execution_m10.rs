// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable-Execution-State-and-HA **M10** verification suite: multi-tenant
//! executor isolation posture (advisory + conservative defaults).
//!
//! These exercise the REAL production session placement/launch path
//! ([`CloudVmSessionLauncher::launch_via_outbox`] → the operations-worker
//! create → the durable lease + substrate tags) and the real per-session
//! credential teardown path ([`CloudVmSessionLauncher::teardown_via_outbox`]).
//! No behaviour is stubbed: the isolation decision, the always-on labeling,
//! the co-tenancy warning (log + durable audit), and the credential teardown
//! all run on the wired launcher.
//!
//! Covered (exact M10 verification names):
//! - `default_untrusted_tenants_get_per_session_microvm`
//! - `relaxed_sharing_requires_explicit_optin_and_warns`
//! - `no_tenant_state_persists_across_sessions`

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use ah_cli::agent::cloud_vm_session_launcher::{CloudVmSessionLauncher, LeaseIdentity};
use ah_cli::agent::operations_worker;
use ah_cli::agent::session_isolation::{
    AH_DISK_ENCRYPTION_TAG, AH_EGRESS_POLICY_TAG, AH_ISOLATION_BOUNDARY_TAG, AH_TENANT_TAG,
    DEFAULT_EGRESS_POLICY, IsolationBoundary, SessionIsolationConfig, TenantTrust,
};
use ah_cloud_bootstrap::BootstrapPayload;
use ah_cloud_vm::{CloudOrchestrator, IdempotencyCapability, ListFilter, OpKind, TaggedResource};
use ah_local_db::{
    AnyPool, AuditEventFilter, AuditEventStore, AuditEventType, Database, LeaseStore,
    ServerNodeStore, TenantContext,
};
use ah_rest_server::vm_session_launcher::VmLaunchSpec;
use ah_vm::{
    ExecOptions, ExecResult, SshEndpoint, VmCreateOptions, VmError, VmId, VmInfo, VmOrchestrator,
    VmState,
};

// ===========================================================================
// Shared-capacity mock cloud
// ===========================================================================

/// A `CloudOrchestrator` modelling a single pool of shared physical capacity:
/// every created VM records the tags it was stamped with, so a test can prove
/// what isolation labeling actually reached the substrate, and can reason about
/// which sessions shared a "bare executor OS" vs got a fresh boundary.
struct SharedMockCloud {
    cloud_id: &'static str,
    /// vm_id → stamped tags.
    vms: Mutex<BTreeMap<String, BTreeMap<String, String>>>,
    next_id: Mutex<u64>,
}

impl SharedMockCloud {
    fn new(cloud_id: &'static str) -> Arc<Self> {
        Arc::new(Self {
            cloud_id,
            vms: Mutex::new(BTreeMap::new()),
            next_id: Mutex::new(0),
        })
    }
    fn tags_for(&self, vm_id: &str) -> Option<BTreeMap<String, String>> {
        self.vms.lock().unwrap().get(vm_id).cloned()
    }
    fn vm_ids(&self) -> Vec<String> {
        self.vms.lock().unwrap().keys().cloned().collect()
    }
}

impl VmOrchestrator for SharedMockCloud {
    fn id(&self) -> &'static str {
        self.cloud_id
    }
    fn name(&self) -> &'static str {
        "Shared Mock Cloud"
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
        Err(VmError::NotAvailable("shared-mock"))
    }
    fn start_vm(&self, _vm: &VmId) -> Result<(), VmError> {
        Ok(())
    }
    fn stop_vm(&self, _vm: &VmId, _force: bool) -> Result<(), VmError> {
        Ok(())
    }
    fn delete_vm(&self, vm: &VmId, _force: bool) -> Result<(), VmError> {
        self.vms.lock().unwrap().remove(vm);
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
        Ok(self.vms.lock().unwrap().keys().map(|id| vm_info(id)).collect())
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
        Err(VmError::NotAvailable("shared-mock"))
    }
}

impl CloudOrchestrator for SharedMockCloud {
    fn cloud_id(&self) -> &'static str {
        self.cloud_id
    }
    fn create_vm_with_bootstrap(
        &self,
        opts: &VmCreateOptions,
        bootstrap: &BootstrapPayload,
        tags: &BTreeMap<String, String>,
    ) -> Result<VmId, VmError> {
        self.create_vm_with_idempotency(opts, bootstrap, tags, "")
    }
    fn create_vm_with_idempotency(
        &self,
        opts: &VmCreateOptions,
        _bootstrap: &BootstrapPayload,
        tags: &BTreeMap<String, String>,
        _idempotency_token: &str,
    ) -> Result<VmId, VmError> {
        let mut next = self.next_id.lock().unwrap();
        let vm_id = format!(
            "{}-vm-{}-{}",
            self.cloud_id,
            opts.name.unwrap_or("unnamed"),
            *next
        );
        *next += 1;
        drop(next);
        self.vms.lock().unwrap().insert(vm_id.clone(), tags.clone());
        Ok(vm_id)
    }
    fn idempotency_capability(&self, _op: OpKind) -> IdempotencyCapability {
        IdempotencyCapability::deterministic_name_only()
    }
    fn list_tagged(&self, filter: &ListFilter) -> Result<Vec<TaggedResource>, VmError> {
        let vms = self.vms.lock().unwrap();
        Ok(vms
            .iter()
            .filter(|(_, tags)| filter.tags.iter().all(|(k, v)| tags.get(k) == Some(v)))
            .map(|(vm_id, tags)| TaggedResource {
                vm_id: vm_id.clone(),
                cloud_resource_uri: None,
                state: VmState::Running,
                tags: tags.clone(),
                session_group_id: None,
                created_at: None,
            })
            .collect())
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

// ===========================================================================
// Helpers
// ===========================================================================

async fn fresh_pool() -> (Database, AnyPool) {
    let db = Database::open_in_memory().await.expect("in-memory db");
    let pool = db.pool().clone();
    (db, pool)
}

fn spec(orchestrator: &str, jti: &str, vm_name: &str) -> VmLaunchSpec {
    VmLaunchSpec {
        vm_orchestrator: orchestrator.to_string(),
        vm_name: vm_name.to_string(),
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
        org_id: "ignored-by-launcher".to_string(),
        project_id: Some("proj-1".to_string()),
        runtime_env: std::collections::BTreeMap::new(),
        session_id: None,
        session_deadline_unix: None,
        fs_snapshots: None,
    }
}

/// Build a launcher for `org_id` over the SHARED cloud + pool, with an
/// explicit isolation config + trust (so tests do not depend on process env).
fn launcher_for(
    cloud: Arc<SharedMockCloud>,
    pool: &AnyPool,
    org_id: &str,
    team_id: &str,
    config: SessionIsolationConfig,
    trust: TenantTrust,
) -> Arc<CloudVmSessionLauncher> {
    let identity = LeaseIdentity {
        deployment_id: "deploy-test".to_string(),
        org_id: org_id.to_string(),
        team_id: team_id.to_string(),
        region: Some("us-east-1".to_string()),
        tenant_trust: trust,
    };
    CloudVmSessionLauncher::with_isolation(cloud, pool.clone(), identity, config)
}

async fn register_node(pool: &AnyPool, node: &str) {
    ServerNodeStore::new(pool).register(node, "v1", "internal").await.unwrap();
}

/// Drive a launch to a substrate-created VM the way production does: enqueue the
/// create op via the launcher's outbox, then drain the operations worker (which
/// performs the real provider create with the labeling tags). Returns the
/// substrate vm_id.
async fn launch_and_drain(
    launcher: &CloudVmSessionLauncher,
    cloud: &Arc<SharedMockCloud>,
    pool: &AnyPool,
    s: &VmLaunchSpec,
) -> String {
    launcher.launch_via_outbox(s).await.expect("enqueue create op");
    let mut orchs: BTreeMap<String, Arc<dyn CloudOrchestrator>> = BTreeMap::new();
    orchs.insert(
        cloud.cloud_id().to_string(),
        cloud.clone() as Arc<dyn CloudOrchestrator>,
    );
    operations_worker::drain_once(pool, &orchs, "node-a", "deploy-test").await;
    let lease_id = format!("lease-{}", s.bootstrap_jti);
    let lease = LeaseStore::new(pool).get(&lease_id).await.unwrap().expect("lease row");
    lease.vm_id.expect("vm_id recorded by operations worker")
}

// ===========================================================================
// Tests
// ===========================================================================

/// M10: with DEFAULT settings, two mutually-untrusted tenants never share a
/// bare executor OS; each session gets a fresh isolated boundary.
///
/// We launch a session for two different tenants on the SAME shared cloud with
/// the conservative default config. Each lands a *distinct* fresh VM whose
/// recorded isolation boundary is `per-session-fresh-boundary` and whose disk
/// is tenant-labelled + encrypted — i.e. neither shares a bare executor OS.
#[tokio::test]
async fn default_untrusted_tenants_get_per_session_microvm() {
    let (_db, pool) = fresh_pool().await;
    register_node(&pool, "node-a").await;
    let cloud = SharedMockCloud::new("aws-ec2");

    // DEFAULT config (conservative): no env, no opt-in.
    let cfg = SessionIsolationConfig::default();
    assert!(
        !cfg.allow_cross_tenant_bare_executor_sharing,
        "the DEFAULT must NOT allow cross-tenant bare-executor sharing"
    );

    let l_a = launcher_for(
        cloud.clone(),
        &pool,
        "tenant-a",
        "org-a",
        cfg.clone(),
        TenantTrust::MutuallyUntrusted,
    );
    let l_b = launcher_for(
        cloud.clone(),
        &pool,
        "tenant-b",
        "org-b",
        cfg.clone(),
        TenantTrust::MutuallyUntrusted,
    );

    let vm_a = launch_and_drain(&l_a, &cloud, &pool, &spec("aws-ec2", "jti-a", "sess-a")).await;
    let vm_b = launch_and_drain(&l_b, &cloud, &pool, &spec("aws-ec2", "jti-b", "sess-b")).await;

    // Two distinct fresh substrate boundaries — never the same bare executor.
    assert_ne!(vm_a, vm_b, "each tenant must get its OWN fresh VM boundary");
    assert_eq!(cloud.vm_ids().len(), 2, "exactly two fresh per-session VMs");

    // Each VM is stamped with the per-session fresh boundary + its OWN tenant
    // label + encryption + egress policy (always-on labeling).
    let tags_a = cloud.tags_for(&vm_a).expect("tags on vm_a");
    let tags_b = cloud.tags_for(&vm_b).expect("tags on vm_b");
    assert_eq!(
        tags_a.get(AH_ISOLATION_BOUNDARY_TAG).map(String::as_str),
        Some(IsolationBoundary::PerSessionFreshBoundary.as_str())
    );
    assert_eq!(
        tags_b.get(AH_ISOLATION_BOUNDARY_TAG).map(String::as_str),
        Some(IsolationBoundary::PerSessionFreshBoundary.as_str())
    );
    assert_eq!(
        tags_a.get(AH_TENANT_TAG).map(String::as_str),
        Some("tenant-a")
    );
    assert_eq!(
        tags_b.get(AH_TENANT_TAG).map(String::as_str),
        Some("tenant-b")
    );
    assert_ne!(
        tags_a.get(AH_TENANT_TAG),
        tags_b.get(AH_TENANT_TAG),
        "the two boundaries must be labelled with DIFFERENT tenants"
    );
    // Always-on encryption + egress policy.
    assert_eq!(
        tags_a.get(AH_DISK_ENCRYPTION_TAG).map(String::as_str),
        Some("on")
    );
    assert_eq!(
        tags_b.get(AH_DISK_ENCRYPTION_TAG).map(String::as_str),
        Some("on")
    );
    assert_eq!(
        tags_a.get(AH_EGRESS_POLICY_TAG).map(String::as_str),
        Some(DEFAULT_EGRESS_POLICY)
    );

    // And NO co-tenancy warning was emitted (the default never warns).
    let warned = count_audit(&pool, "co_tenancy_warning").await;
    assert_eq!(
        warned, 0,
        "the DEFAULT posture must not emit a co-tenancy warning"
    );
}

/// M10: enabling cross-tenant bare-executor sharing requires the explicit
/// setting AND emits the documented co-tenancy warning; it is never the silent
/// default.
#[tokio::test]
async fn relaxed_sharing_requires_explicit_optin_and_warns() {
    let (_db, pool) = fresh_pool().await;
    register_node(&pool, "node-a").await;
    let cloud = SharedMockCloud::new("aws-ec2");

    // First prove the DEFAULT does NOT warn and does NOT share (the negative
    // half of "never the silent default").
    let default_launcher = launcher_for(
        cloud.clone(),
        &pool,
        "tenant-a",
        "org-a",
        SessionIsolationConfig::default(),
        TenantTrust::MutuallyUntrusted,
    );
    let vm_default = launch_and_drain(
        &default_launcher,
        &cloud,
        &pool,
        &spec("aws-ec2", "jti-d", "sess-d"),
    )
    .await;
    let default_tags = cloud.tags_for(&vm_default).unwrap();
    assert_eq!(
        default_tags.get(AH_ISOLATION_BOUNDARY_TAG).map(String::as_str),
        Some(IsolationBoundary::PerSessionFreshBoundary.as_str()),
        "default placement must be a fresh per-session boundary"
    );
    assert_eq!(
        count_audit(&pool, "co_tenancy_warning").await,
        0,
        "no warning may be emitted without the explicit opt-in"
    );

    // Now the EXPLICIT opt-in: allow cross-tenant bare-executor sharing of
    // mutually-untrusted tenants. The placement becomes a shared bare executor
    // AND the documented warning is emitted to the durable audit facility.
    let relaxed_cfg = SessionIsolationConfig {
        allow_cross_tenant_bare_executor_sharing: true,
        ..SessionIsolationConfig::default()
    };
    let relaxed_launcher = launcher_for(
        cloud.clone(),
        &pool,
        "tenant-b",
        "org-b",
        relaxed_cfg,
        TenantTrust::MutuallyUntrusted,
    );
    let vm_relaxed = launch_and_drain(
        &relaxed_launcher,
        &cloud,
        &pool,
        &spec("aws-ec2", "jti-r", "sess-r"),
    )
    .await;
    let relaxed_tags = cloud.tags_for(&vm_relaxed).unwrap();
    assert_eq!(
        relaxed_tags.get(AH_ISOLATION_BOUNDARY_TAG).map(String::as_str),
        Some(IsolationBoundary::SharedBareExecutor.as_str()),
        "the opt-in placement runs on a shared bare executor"
    );

    // The documented co-tenancy warning is now in the durable audit log, with
    // the documented reason text.
    let events = audit_events(&pool, "co_tenancy_warning").await;
    assert_eq!(
        events.len(),
        1,
        "exactly one co-tenancy warning was emitted (only on opt-in)"
    );
    let ev = &events[0];
    assert!(
        ev.reason
            .as_deref()
            .unwrap_or_default()
            .contains("cross-tenant bare-executor sharing is enabled"),
        "the warning must carry the documented co-tenancy risk text; got {:?}",
        ev.reason
    );
    // It is tied to the session that opted in.
    assert_eq!(ev.session_id.as_deref(), Some("sess-r"));
}

/// M10: caches, home dirs, credentials, and namespaces from one tenant's
/// session are absent in the next tenant's session on the same host.
///
/// With the conservative default, tenant A's session is placed on a fresh
/// boundary and torn down (its per-session credentials destroyed); tenant B's
/// subsequent session on the same shared capacity gets a brand-new boundary
/// that carries NONE of A's tenant label / credentials / state. We prove:
/// (a) A's VM is reaped at teardown (no leftover writable boundary to inherit),
/// (b) B's fresh VM is a different substrate id labelled with B (not A),
/// (c) A's per-session credential teardown was recorded (credentials destroyed).
#[tokio::test]
async fn no_tenant_state_persists_across_sessions() {
    let (_db, pool) = fresh_pool().await;
    register_node(&pool, "node-a").await;
    let cloud = SharedMockCloud::new("aws-ec2");
    let cfg = SessionIsolationConfig::default();

    // ---- Tenant A: launch, then teardown (credentials destroyed). ----
    let l_a = launcher_for(
        cloud.clone(),
        &pool,
        "tenant-a",
        "org-a",
        cfg.clone(),
        TenantTrust::MutuallyUntrusted,
    );
    let spec_a = spec("aws-ec2", "jti-a", "sess-a");
    let vm_a = launch_and_drain(&l_a, &cloud, &pool, &spec_a).await;
    let tags_a = cloud.tags_for(&vm_a).expect("A's VM tags");
    assert_eq!(
        tags_a.get(AH_TENANT_TAG).map(String::as_str),
        Some("tenant-a")
    );

    // Teardown A: flips the lease goal, enqueues delete, records credential
    // teardown. Then drain so the worker actually reaps A's VM.
    let handle_a = l_a.handle_for_spec(&spec_a).await.unwrap().expect("A handle");
    l_a.teardown_via_outbox(&handle_a).await.expect("A teardown");
    let mut orchs: BTreeMap<String, Arc<dyn CloudOrchestrator>> = BTreeMap::new();
    orchs.insert(
        "aws-ec2".to_string(),
        cloud.clone() as Arc<dyn CloudOrchestrator>,
    );
    operations_worker::drain_once(&pool, &orchs, "node-a", "deploy-test").await;

    // A's writable boundary is GONE — there is nothing for B to inherit.
    assert!(
        !cloud.vm_ids().contains(&vm_a),
        "tenant A's session VM (and its caches/home/credentials/namespaces) must be reaped at teardown"
    );

    // A's per-session credentials were destroyed at teardown (durable record).
    assert!(
        count_audit(&pool, "session_credential_teardown").await >= 1,
        "tenant A's per-session credential teardown must be recorded"
    );

    // ---- Tenant B: a NEW session on the SAME shared capacity. ----
    let l_b = launcher_for(
        cloud.clone(),
        &pool,
        "tenant-b",
        "org-b",
        cfg.clone(),
        TenantTrust::MutuallyUntrusted,
    );
    let vm_b = launch_and_drain(&l_b, &cloud, &pool, &spec("aws-ec2", "jti-b", "sess-b")).await;

    // B's boundary is a brand-new substrate id (not A's recycled one).
    assert_ne!(
        vm_b, vm_a,
        "B must get a FRESH boundary, not A's reaped one"
    );

    // B's boundary carries NONE of A's tenant state: it is labelled with B,
    // never A, and is a fresh per-session boundary.
    let tags_b = cloud.tags_for(&vm_b).expect("B's VM tags");
    assert_eq!(
        tags_b.get(AH_TENANT_TAG).map(String::as_str),
        Some("tenant-b"),
        "B's boundary must be labelled with tenant B"
    );
    assert_ne!(
        tags_b.get(AH_TENANT_TAG).map(String::as_str),
        Some("tenant-a"),
        "B's boundary must NOT carry tenant A's label / state"
    );
    assert_eq!(
        tags_b.get(AH_ISOLATION_BOUNDARY_TAG).map(String::as_str),
        Some(IsolationBoundary::PerSessionFreshBoundary.as_str()),
        "B gets a fresh per-session boundary"
    );
}

// ===========================================================================
// Audit helpers
// ===========================================================================

async fn audit_events(pool: &AnyPool, event_type: &str) -> Vec<ah_local_db::AuditEventRecord> {
    let tenant = TenantContext::default();
    let store = AuditEventStore::new(pool, &tenant);
    let filter = AuditEventFilter {
        event_type: Some(AuditEventType::Other(event_type.to_string())),
        limit: Some(1000),
        ..Default::default()
    };
    store.list(&filter).await.expect("list audit events")
}

async fn count_audit(pool: &AnyPool, event_type: &str) -> usize {
    audit_events(pool, event_type).await.len()
}
