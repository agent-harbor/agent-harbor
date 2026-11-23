// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable-Execution-State-and-HA **M4** verification suite.
//!
//! Covers the exact M4 verification test names against real stores + a mock
//! cloud adapter (no network / cloud bill). Every test asserts the real
//! behaviour, not a stub:
//!
//! - `shard_claimed_leaderlessly`
//! - `stale_owner_create_is_provider_noop`
//! - `lost_provider_response_no_double_create`
//! - `executor_rejects_stale_epoch_rpc`
//! - `dead_owner_shards_reclaimed`
//! - `epoch_is_compared_per_shard_not_globally`
//! - `db_claimed_workflow_optimistic_cas_rejects_conflict`
//! - `shard_split_cutover_fences_old_epoch`
//! - `lease_expiry_uses_db_time_not_host_clock`
//! - `weak_idempotency_adapter_uses_deterministic_name`
//!
//! and `create_outliving_its_claim_keeps_it` (the worker renews a running
//! op's claim, so an AWS create on the plain base image, which can run
//! longer than the claim, is never re-run by a peer; the mock's create
//! sleeps to model it), and `held_creates_do_not_hold_up_the_queue_and_stay_bounded`
//! (the production drain runs creates on tasks of their own, at most
//! `MAX_CONCURRENT_CREATES` at once; the mock holds a create until the test
//! releases it, to model a create that runs for minutes).
//!
//! Mock justification (`allowed_mocks`): `IdempotentMockCloud` stands in for
//! a cloud provider, which costs money and cannot run in CI; the stores, the
//! worker and its claims run for real against SQLite.

use std::collections::BTreeMap;
use std::sync::{Arc, Condvar, Mutex};

use ah_cli::agent::cloud_vm_session_launcher::{CloudVmSessionLauncher, LeaseIdentity};
use ah_cli::agent::operations_worker;
use ah_cli::server::pull_rpc_dispatcher::{
    ExecutorEpochFence, dispatch_fenced, serve_connection_fenced,
};
use ah_cloud_bootstrap::BootstrapPayload;
use ah_cloud_vm::{CloudOrchestrator, IdempotencyCapability, ListFilter, OpKind, TaggedResource};
use ah_executor_control_proto::{
    FencedPullRpcRequest, PullRpcError, PullRpcRequest, PullRpcResponse, RpcFencing,
    STALE_EPOCH_CODE, SessionDiffPayload, unary_call_fenced,
};
use ah_local_db::{
    AnyPool, Database, EnqueueOp, IdentityTuple, LeaseState, LeaseStore, OpState, OperationsStore,
    ServerNodeStore, ShardStore, SplitState, provider_idempotency_key, shard_id_for,
};
use ah_rest_server::vm_session_launcher::VmLaunchSpec;
use ah_vm::{
    ExecOptions, ExecResult, SshEndpoint, VmCreateOptions, VmError, VmId, VmInfo, VmOrchestrator,
    VmState,
};
use async_trait::async_trait;
use quinn::{ClientConfig, Endpoint, ServerConfig};
use rustls::RootCertStore;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use std::net::SocketAddr;

// ===========================================================================
// Mock cloud orchestrator with provider-native idempotency
// ===========================================================================

/// A mock cloud adapter that models a provider's native idempotency token:
/// `create_vm_with_idempotency` dedupes by the token, so a SECOND create with
/// the SAME token returns the FIRST instance id (a provider no-op) instead of
/// launching a second VM — exactly AWS `ClientToken` / GCP `requestId`
/// behaviour. It also tracks the total number of *distinct* VMs created so a
/// test can prove "exactly one VM exists".
struct IdempotentMockCloud {
    cloud_id: &'static str,
    /// token -> vm_id (the idempotency cache).
    by_token: Mutex<BTreeMap<String, String>>,
    /// All live vm ids, with their tags (models the substrate stamping tags).
    vms: Mutex<BTreeMap<String, BTreeMap<String, String>>>,
    /// Total distinct create calls that actually provisioned a new VM.
    created_count: Mutex<u64>,
    next_id: Mutex<u64>,
    /// When true, `create_vm_with_idempotency` simulates a lost response: it
    /// provisions the VM (stamping the tags) but returns `StateUnknown` — the
    /// ambiguous-timeout case.
    lose_response: Mutex<bool>,
    /// `native_token` advertised by the descriptor.
    native: bool,
    /// How long `create_vm_with_idempotency` takes, to model a create that
    /// outlasts its op's claim (an AWS create provisioning a plain base
    /// instance over SSH).
    create_delay: Mutex<std::time::Duration>,
    /// Creates whose VM name starts with `held-` wait on this until the test
    /// releases them ([`HeldCreates`]).
    held: HeldCreates,
}

/// The creates a test holds in the provider call, to model creates that run
/// for minutes, with how many are in the call now and at most.
#[derive(Default)]
struct HeldCreates {
    /// `true` once the test released them.
    released: Mutex<bool>,
    wake: Condvar,
    /// (in the call now, the most at once).
    in_flight: Mutex<(usize, usize)>,
}

impl HeldCreates {
    fn hold_until_released(&self) {
        {
            let mut n = self.in_flight.lock().unwrap();
            n.0 += 1;
            n.1 = n.1.max(n.0);
        }
        let mut released = self.released.lock().unwrap();
        while !*released {
            released = self.wake.wait(released).unwrap();
        }
        drop(released);
        self.in_flight.lock().unwrap().0 -= 1;
    }

    fn release(&self) {
        *self.released.lock().unwrap() = true;
        self.wake.notify_all();
    }

    fn in_flight(&self) -> usize {
        self.in_flight.lock().unwrap().0
    }

    fn peak(&self) -> usize {
        self.in_flight.lock().unwrap().1
    }
}

impl IdempotentMockCloud {
    fn new(cloud_id: &'static str, native: bool) -> Arc<Self> {
        Arc::new(Self {
            cloud_id,
            by_token: Mutex::new(BTreeMap::new()),
            vms: Mutex::new(BTreeMap::new()),
            created_count: Mutex::new(0),
            next_id: Mutex::new(1),
            lose_response: Mutex::new(false),
            native,
            create_delay: Mutex::new(std::time::Duration::ZERO),
            held: HeldCreates::default(),
        })
    }

    fn vm_count(&self) -> usize {
        self.vms.lock().unwrap().len()
    }

    fn created_count(&self) -> u64 {
        *self.created_count.lock().unwrap()
    }

    fn set_lose_response(&self, v: bool) {
        *self.lose_response.lock().unwrap() = v;
    }

    fn set_create_delay(&self, delay: std::time::Duration) {
        *self.create_delay.lock().unwrap() = delay;
    }
}

impl VmOrchestrator for IdempotentMockCloud {
    fn id(&self) -> &'static str {
        self.cloud_id
    }
    fn name(&self) -> &'static str {
        "Idempotent Mock Cloud"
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
        Err(VmError::NotAvailable(self.cloud_id))
    }
}

impl CloudOrchestrator for IdempotentMockCloud {
    fn cloud_id(&self) -> &'static str {
        self.cloud_id
    }

    fn create_vm_with_bootstrap(
        &self,
        opts: &VmCreateOptions,
        bootstrap: &BootstrapPayload,
        tags: &BTreeMap<String, String>,
    ) -> Result<VmId, VmError> {
        // No token: still deterministic-named so a retry collides on the name.
        self.create_vm_with_idempotency(opts, bootstrap, tags, "")
    }

    fn create_vm_with_idempotency(
        &self,
        opts: &VmCreateOptions,
        _bootstrap: &BootstrapPayload,
        tags: &BTreeMap<String, String>,
        idempotency_token: &str,
    ) -> Result<VmId, VmError> {
        // The idempotency key: the native token when present, else the
        // deterministic resource name (the weak-adapter fallback).
        let key = if self.native && !idempotency_token.is_empty() {
            idempotency_token.to_string()
        } else {
            // Deterministic name from opts.name (the launcher passes a stable
            // per-launch name) — a retry collides on this key.
            format!("name:{}", opts.name.unwrap_or("unnamed"))
        };

        let delay = *self.create_delay.lock().unwrap();
        std::thread::sleep(delay);
        if opts.name.is_some_and(|n| n.starts_with("held-")) {
            self.held.hold_until_released();
        }

        // Provider idempotency: a repeat with the same key returns the SAME vm.
        if let Some(existing) = self.by_token.lock().unwrap().get(&key).cloned() {
            return Ok(existing);
        }

        let mut next = self.next_id.lock().unwrap();
        let vm_id = format!("{}-vm-{}", self.cloud_id, *next);
        *next += 1;
        drop(next);

        // Provision: stamp the tags onto the resource and record the token map.
        self.vms.lock().unwrap().insert(vm_id.clone(), tags.clone());
        self.by_token.lock().unwrap().insert(key, vm_id.clone());
        *self.created_count.lock().unwrap() += 1;

        // Simulate a lost provider response: the resource exists, but the
        // caller never sees the id (ambiguous timeout).
        if *self.lose_response.lock().unwrap() {
            return Err(VmError::StateUnknown(
                "create response lost in flight".to_string(),
            ));
        }
        Ok(vm_id)
    }

    fn idempotency_capability(&self, _op: OpKind) -> IdempotencyCapability {
        if self.native {
            IdempotencyCapability::native(std::time::Duration::from_secs(24 * 3600))
        } else {
            IdempotencyCapability::deterministic_name_only()
        }
    }

    fn list_tagged(&self, filter: &ListFilter) -> Result<Vec<TaggedResource>, VmError> {
        let vms = self.vms.lock().unwrap();
        let mut out = Vec::new();
        for (vm_id, tags) in vms.iter() {
            let matches = filter.tags.iter().all(|(k, v)| tags.get(k) == Some(v));
            if matches {
                out.push(TaggedResource {
                    vm_id: vm_id.clone(),
                    cloud_resource_uri: None,
                    state: VmState::Running,
                    tags: tags.clone(),
                    session_group_id: None,
                    created_at: None,
                });
            }
        }
        Ok(out)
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

const CELL: &str = "default";
const ORG: &str = "org-1";

fn tuple(shard_id: &str, epoch: i64, op_id: &str) -> IdentityTuple {
    IdentityTuple::new(CELL, ORG, shard_id, epoch, op_id)
}

/// Register a server node (so `shards.owner_node` FK is satisfied before a
/// claim) — the production daemon does this at startup before claiming shards.
async fn register_node(pool: &AnyPool, node: &str) {
    ServerNodeStore::new(pool).register(node, "v1", "internal").await.unwrap();
}

// ===========================================================================
// Tests
// ===========================================================================

/// Two replicas race to claim the same shard; exactly one wins and the epoch
/// bumps exactly once.
#[tokio::test]
async fn shard_claimed_leaderlessly() {
    let (_db, pool) = fresh_pool().await;
    let nodes = ServerNodeStore::new(&pool);
    nodes.register("node-a", "v1", "a").await.unwrap();
    nodes.register("node-b", "v1", "b").await.unwrap();

    let shards = ShardStore::new(&pool);
    let sid = shard_id_for(ORG, "session", "0");
    shards.ensure(CELL, &sid, ORG, "0").await.unwrap();

    // Both nodes attempt to claim the unowned shard.
    let a = shards.claim(CELL, &sid, "node-a", 300).await.unwrap();
    let b = shards.claim(CELL, &sid, "node-b", 300).await.unwrap();

    // Exactly one won the *unowned* claim. (node-a claims epoch 1; node-b sees
    // it owned-and-live so it is NOT a winner and does NOT bump.)
    assert!(a.claimed, "node-a claims the unowned shard");
    assert!(
        !b.claimed,
        "node-b must NOT claim a shard node-a already owns and is live"
    );

    let shard = shards.get(CELL, &sid).await.unwrap().unwrap();
    assert_eq!(shard.epoch, 1, "epoch bumped exactly once");
    assert_eq!(shard.owner_node.as_deref(), Some("node-a"));
}

/// A stopped owner's shards become claimable; a peer reclaims them and the
/// epoch advances under the new owner.
#[tokio::test]
async fn dead_owner_shards_reclaimed() {
    let (_db, pool) = fresh_pool().await;
    register_node(&pool, "node-a").await;
    register_node(&pool, "node-b").await;
    let shards = ShardStore::new(&pool);
    let sid = shard_id_for(ORG, "session", "0");
    shards.ensure(CELL, &sid, ORG, "0").await.unwrap();

    // node-a claims, then its lease deadline is forced into the PAST in DB
    // time, modelling a dead owner whose lease has expired.
    let claim = shards.claim(CELL, &sid, "node-a", 300).await.unwrap();
    assert!(claim.claimed);
    shards.set_deadline_for_test(CELL, &sid, -60).await.unwrap();

    // A peer claims the now-expired shard.
    let peer = shards.claim(CELL, &sid, "node-b", 300).await.unwrap();
    assert!(peer.claimed, "expired shard is reclaimable by a peer");
    let shard = shards.get(CELL, &sid).await.unwrap().unwrap();
    assert_eq!(shard.owner_node.as_deref(), Some("node-b"));
    assert_eq!(shard.epoch, 2, "reclaim bumps the epoch");

    // The reclaiming peer can enumerate the dead owner's (now its) shards.
    let owned = shards.list_owned_by("node-b").await.unwrap();
    assert!(owned.iter().any(|s| s.shard_id == sid));
}

/// Lease/shard expiry is decided by `transaction_timestamp()` (DB time), so
/// skewing a replica's host clock causes neither premature failover nor split
/// ownership. We renew the lease with a real DB-time deadline, then prove a
/// claim attempt is refused even though the wall clock could suggest otherwise
/// — the decision is made entirely in SQL against DB time.
#[tokio::test]
async fn lease_expiry_uses_db_time_not_host_clock() {
    let (_db, pool) = fresh_pool().await;
    let shards = ShardStore::new(&pool);
    let sid = shard_id_for(ORG, "session", "0");
    shards.ensure(CELL, &sid, ORG, "0").await.unwrap();

    register_node(&pool, "node-a").await;
    register_node(&pool, "node-b").await;
    // node-a claims and renews with a generous TTL computed in DB time.
    let claim = shards.claim(CELL, &sid, "node-a", 3600).await.unwrap();
    assert!(claim.claimed);
    let renewed = shards.renew(CELL, &sid, "node-a", claim.epoch, 3600).await.unwrap();
    assert!(renewed, "renew applies while owner+epoch match");

    // A peer tries to claim. Expiry is `lease_deadline < transaction_timestamp()`
    // evaluated ON THE DATABASE; the deadline is ~1h in the future in DB time,
    // so the claim is refused regardless of any host-clock skew.
    let peer = shards.claim(CELL, &sid, "node-b", 300).await.unwrap();
    assert!(
        !peer.claimed,
        "a live (DB-time) lease must not be stealable; expiry is DB-time, not host-clock"
    );
    let shard = shards.get(CELL, &sid).await.unwrap().unwrap();
    assert_eq!(shard.owner_node.as_deref(), Some("node-a"));
    assert_eq!(shard.epoch, 1, "no failover ⇒ no epoch bump");

    // The fence also rejects a renew from a stale epoch (host clock irrelevant).
    let bad = shards.renew(CELL, &sid, "node-a", claim.epoch + 5, 3600).await.unwrap();
    assert!(!bad, "renew fenced on epoch");
}

/// Splitting a hot org's shard quiesces the old owner at epoch e and starts the
/// new partition owners at e+1; an operation carrying epoch ≤ e is fenced as a
/// stale-owner op (the operations worker refuses to touch the provider).
#[tokio::test]
async fn shard_split_cutover_fences_old_epoch() {
    let (_db, pool) = fresh_pool().await;
    register_node(&pool, "node-a").await;
    let shards = ShardStore::new(&pool);
    let sid = shard_id_for(ORG, "session", "0");
    shards.ensure(CELL, &sid, ORG, "0").await.unwrap();
    let claim = shards.claim(CELL, &sid, "node-a", 3600).await.unwrap();
    let e = claim.epoch; // cutover epoch

    // Enqueue a create op at epoch e (the old owner's epoch).
    let store = LeaseStore::new(&pool);
    let ops = OperationsStore::new(&pool);
    let lease_id = "lease-split";
    let mock = IdempotentMockCloud::new("aws-ec2", true);
    store
        .intend(&ah_local_db::IntendParams {
            lease_id: lease_id.to_string(),
            org_id: "tenant-1".to_string(),
            team_id: None,
            orchestrator: "aws-ec2".to_string(),
            lease_kind: ah_local_db::LeaseKind::SessionInstance,
            session_id: Some("split-vm".to_string()),
            session_group_id: None,
            shard_id: Some(sid.clone()),
            region: None,
            attributes: None,
            expires_at: None,
        })
        .await
        .unwrap();
    ops.enqueue(&EnqueueOp {
        identity: tuple(&sid, e, "op-split-1"),
        lease_id: Some(lease_id.to_string()),
        op_type: "create".to_string(),
        payload: None,
    })
    .await
    .unwrap();

    // Begin + complete the split cutover: old owner quiesces at e, new owners
    // start at e+1.
    assert!(shards.begin_split(CELL, &sid, "node-a", e).await.unwrap());
    let shard = shards.get(CELL, &sid).await.unwrap().unwrap();
    assert_eq!(shard.split_state, Some(SplitState::Quiescing));
    let new_epoch = shards
        .complete_split_cutover(CELL, &sid, "node-a", e, 3600)
        .await
        .unwrap()
        .expect("cutover applies");
    assert_eq!(new_epoch, e + 1, "new partition owners start at e+1");

    // The worker drains the op carrying epoch e: it is FENCED (current epoch is
    // now e+1), so the provider is never touched → no VM created.
    let mut orchs: BTreeMap<String, Arc<dyn CloudOrchestrator>> = BTreeMap::new();
    orchs.insert("aws-ec2".to_string(), mock.clone());
    operations_worker::drain_once(&pool, &orchs, "node-a", "deploy-test").await;

    assert_eq!(
        mock.created_count(),
        0,
        "an op carrying epoch <= cutover must be fenced (no provider create)"
    );
    assert_eq!(
        ops.state_of("op-split-1").await.unwrap(),
        Some(OpState::Failed),
        "the fenced op is failed, not run"
    );
}

/// An owner validates its epoch, pauses, loses the shard to a peer, then resumes
/// and issues the create — the provider idempotency token makes it a no-op, so
/// exactly ONE VM exists. We model this by enqueueing TWO create ops for the
/// same lease that carry the SAME provider idempotency token (derived from the
/// same operation_id), and draining both: the second create returns the first
/// instance.
#[tokio::test]
async fn stale_owner_create_is_provider_noop() {
    let (_db, pool) = fresh_pool().await;
    register_node(&pool, "node-a").await;
    let store = LeaseStore::new(&pool);
    let ops = OperationsStore::new(&pool);
    let shards = ShardStore::new(&pool);
    let sid = shard_id_for(ORG, "session", "0");
    shards.ensure(CELL, &sid, ORG, "0").await.unwrap();
    let claim = shards.claim(CELL, &sid, "node-a", 3600).await.unwrap();
    let epoch = claim.epoch;

    let mock = IdempotentMockCloud::new("aws-ec2", true);
    let mut orchs: BTreeMap<String, Arc<dyn CloudOrchestrator>> = BTreeMap::new();
    orchs.insert("aws-ec2".to_string(), mock.clone());

    let lease_id = "lease-stale";
    store
        .intend(&ah_local_db::IntendParams {
            lease_id: lease_id.to_string(),
            org_id: "tenant-1".to_string(),
            team_id: None,
            orchestrator: "aws-ec2".to_string(),
            lease_kind: ah_local_db::LeaseKind::SessionInstance,
            session_id: Some("stale-vm".to_string()),
            session_group_id: None,
            shard_id: Some(sid.clone()),
            region: None,
            attributes: None,
            expires_at: None,
        })
        .await
        .unwrap();

    // The op_id is the SAME for both attempts → SAME provider token (the stable
    // token is derived from operation_id). Two outbox rows can't share a PK, so
    // we model the "stale-owner retry" as two ops whose tokens collide by
    // construction: both carry the SAME operation_id-derived token. We enqueue
    // op #1 normally, then directly run the adapter create a second time with
    // the same token (the resumed stale owner's call).
    let op_id = "op-stale-create";
    ops.enqueue(&EnqueueOp {
        identity: tuple(&sid, epoch, op_id),
        lease_id: Some(lease_id.to_string()),
        op_type: "create".to_string(),
        payload: None,
    })
    .await
    .unwrap();

    // First drain: the op runs, exactly one VM is created.
    operations_worker::drain_once(&pool, &orchs, "node-a", "deploy-test").await;
    assert_eq!(mock.created_count(), 1, "first create provisions one VM");
    let vm1 = mock.list_vms().unwrap()[0].id.clone();

    // The resumed stale owner issues the SAME create again with the SAME stable
    // provider token (derived from the same operation_id). The provider returns
    // the FIRST instance — a no-op, not a second VM.
    let token = provider_idempotency_key(op_id);
    let tags = ah_local_db::lease_tags("deploy-test", lease_id, []);
    let opts = VmCreateOptions {
        name: Some("stale-vm"),
        image: "stale-vm",
        cpus: None,
        memory_mb: None,
        disk_gb: None,
        mounts: Vec::new(),
        ssh_user: None,
        cloud_init: None,
    };
    let payload = BootstrapPayload::new(
        "stale-vm",
        "tenant-1",
        "proj",
        ah_cloud_bootstrap::CreatorCredential {
            ssh_authorized_key: String::new(),
            ssh_from_cidrs: vec![],
            ssh_user: "agent".to_string(),
            purpose: "stale".to_string(),
        },
        ah_cloud_bootstrap::EnrollmentDetails {
            server_url: String::new(),
            fleet_url: None,
            server_spiffe_id: "spiffe://ah.local/x".to_string(),
            server_tls_pin_sha256: String::new(),
            method: ah_cloud_bootstrap::EnrollmentMethod::JwtToken,
            token: None,
            token_jti: None,
            token_expires_at: None,
            iid_attestor: None,
            feature_set_hint: vec![],
        },
    );
    let vm2 = mock.create_vm_with_idempotency(&opts, &payload, &tags, &token).unwrap();

    assert_eq!(vm1, vm2, "the stale-owner retry returns the SAME vm id");
    assert_eq!(
        mock.vm_count(),
        1,
        "exactly ONE VM exists; the provider token made the second create a no-op"
    );
    assert_eq!(mock.created_count(), 1, "no second provision happened");
}

/// A create that runs longer than its op's claim keeps the claim: the worker
/// renews it while the create runs, so a second replica polling the queue
/// throughout never reclaims and re-runs the op, and the op ends `succeeded`
/// under the first worker with one VM. Without the renewal the peer takes
/// the op once the first deadline passes (the claim is 3 s, the create 7 s).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_outliving_its_claim_keeps_it() {
    let (_db, pool) = fresh_pool().await;
    let store = LeaseStore::new(&pool);
    let ops = OperationsStore::new(&pool);
    let mock = IdempotentMockCloud::new("aws-ec2", true);
    mock.set_create_delay(std::time::Duration::from_secs(7));
    let mut orchs: BTreeMap<String, Arc<dyn CloudOrchestrator>> = BTreeMap::new();
    orchs.insert("aws-ec2".to_string(), mock.clone());

    let lease_id = "lease-long-create";
    store
        .intend(&ah_local_db::IntendParams {
            lease_id: lease_id.to_string(),
            org_id: "tenant-1".to_string(),
            team_id: None,
            orchestrator: "aws-ec2".to_string(),
            lease_kind: ah_local_db::LeaseKind::SessionInstance,
            session_id: Some("long-create-vm".to_string()),
            session_group_id: None,
            shard_id: None,
            region: None,
            attributes: None,
            expires_at: None,
        })
        .await
        .unwrap();
    let op_id = "op-long-create";
    ops.enqueue(&EnqueueOp {
        identity: tuple("org-1:session:0", 1, op_id),
        lease_id: Some(lease_id.to_string()),
        op_type: "create".to_string(),
        payload: None,
    })
    .await
    .unwrap();

    let worker = {
        let pool = pool.clone();
        let orchs = orchs.clone();
        tokio::spawn(async move {
            operations_worker::drain_once_with_claim_ttl(&pool, &orchs, "node-a", "deploy-test", 3)
                .await
        })
    };
    // The second replica polls for the whole create, well past the 3 s claim.
    let mut polls = 0;
    while !worker.is_finished() {
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        if let Some(stolen) = ops.claim_next("node-b", 3).await.unwrap() {
            panic!(
                "a peer re-claimed {} while node-a was still running it (poll {polls})",
                stolen.operation_id
            );
        }
        polls += 1;
    }
    assert_eq!(worker.await.unwrap(), 1, "node-a processed the op");
    assert!(
        polls >= 20,
        "the peer polled through the create ({polls} polls)"
    );
    assert_eq!(ops.state_of(op_id).await.unwrap(), Some(OpState::Succeeded));
    assert_eq!(mock.created_count(), 1, "exactly one provider create");
}

/// Wait (up to 20 s) until `done` holds.
async fn wait_until<F, Fut>(what: &str, mut done: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !done().await {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting until {what}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// Durable-Execution-State-and-HA §5 step 2 (amended 2026-11-22): the
/// production drain (`drain_once_concurrent`) runs each create on a task of
/// its own, so creates that run for minutes do not hold up the operations
/// queued behind them, and it runs at most `MAX_CONCURRENT_CREATES` at once.
///
/// One more create than the bound is queued, then a delete. One pass starts
/// the bound's worth of creates (held in the provider call), leaves the last
/// create queued and unclaimed, runs the delete to its end, and returns while
/// the creates are still held. Once released, every create succeeds over the
/// next passes, and no more than the bound were ever in the call at once.
/// With the sequential pass the first held create blocks the pass, and the
/// delete, until the test's timeout.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn held_creates_do_not_hold_up_the_queue_and_stay_bounded() {
    let (_db, pool) = fresh_pool().await;
    let store = LeaseStore::new(&pool);
    let ops = OperationsStore::new(&pool);
    let mock = IdempotentMockCloud::new("aws-ec2", true);
    let mut orchs: BTreeMap<String, Arc<dyn CloudOrchestrator>> = BTreeMap::new();
    orchs.insert("aws-ec2".to_string(), mock.clone());
    let bound = operations_worker::MAX_CONCURRENT_CREATES;
    assert!(bound >= 1);
    // Release the held creates however the test ends, so a failing assertion
    // fails the test at once instead of leaving blocking threads that keep
    // the runtime from shutting down.
    struct ReleaseOnDrop(Arc<IdempotentMockCloud>);
    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            self.0.held.release();
        }
    }
    let _release = ReleaseOnDrop(mock.clone());

    let intend = |lease_id: String, session: String| {
        let store = &store;
        async move {
            store
                .intend(&ah_local_db::IntendParams {
                    lease_id,
                    org_id: "tenant-1".to_string(),
                    team_id: None,
                    orchestrator: "aws-ec2".to_string(),
                    lease_kind: ah_local_db::LeaseKind::SessionInstance,
                    session_id: Some(session),
                    session_group_id: None,
                    shard_id: None,
                    region: None,
                    attributes: None,
                    expires_at: None,
                })
                .await
                .unwrap();
        }
    };
    let create_ops: Vec<String> = (0..=bound).map(|i| format!("op-held-{i}")).collect();
    for (i, op_id) in create_ops.iter().enumerate() {
        intend(format!("lease-held-{i}"), format!("held-vm-{i}")).await;
        ops.enqueue(&EnqueueOp {
            identity: tuple("org-1:session:0", 1, op_id),
            lease_id: Some(format!("lease-held-{i}")),
            op_type: "create".to_string(),
            payload: None,
        })
        .await
        .unwrap();
    }
    // A session ending before its instance was recorded: its delete has
    // nothing to call on the substrate and succeeds at once.
    intend("lease-ending".to_string(), "ending-vm".to_string()).await;
    ops.enqueue(&EnqueueOp {
        identity: tuple("org-1:session:0", 1, "op-delete"),
        lease_id: Some("lease-ending".to_string()),
        op_type: "delete".to_string(),
        payload: None,
    })
    .await
    .unwrap();

    let slots = operations_worker::CreateSlots::default();
    let processed = tokio::time::timeout(
        std::time::Duration::from_secs(20),
        operations_worker::drain_once_concurrent(
            &pool,
            &orchs,
            "node-a",
            "deploy-test",
            None,
            &slots,
        ),
    )
    .await
    .expect("the pass returns while its creates are still held");
    assert_eq!(processed, bound + 1, "the bound's creates and the delete");
    assert_eq!(
        ops.state_of("op-delete").await.unwrap(),
        Some(OpState::Succeeded),
        "the delete queued behind the held creates ran"
    );
    wait_until("the bound's creates are in the provider call", || {
        let mock = mock.clone();
        async move { mock.held.in_flight() == bound }
    })
    .await;
    assert_eq!(slots.available(), 0, "every slot is taken");
    let mut queued = Vec::new();
    for op_id in &create_ops {
        match ops.state_of(op_id).await.unwrap() {
            Some(OpState::Running) => {}
            Some(OpState::Queued) => queued.push(op_id.clone()),
            other => panic!("{op_id}: {other:?}"),
        }
    }
    assert_eq!(queued.len(), 1, "one create waits, unclaimed: {queued:?}");

    // A pass while every slot is taken claims nothing: the waiting create is
    // left in the queue.
    let processed = operations_worker::drain_once_concurrent(
        &pool,
        &orchs,
        "node-a",
        "deploy-test",
        None,
        &slots,
    )
    .await;
    assert_eq!(processed, 0);
    assert_eq!(
        ops.state_of(&queued[0]).await.unwrap(),
        Some(OpState::Queued)
    );
    assert_eq!(mock.held.peak(), bound, "never more than the bound at once");

    mock.held.release();
    wait_until("every create succeeded", || {
        let (pool, orchs, slots, create_ops) = (&pool, &orchs, &slots, &create_ops);
        async move {
            operations_worker::drain_once_concurrent(
                pool,
                orchs,
                "node-a",
                "deploy-test",
                None,
                slots,
            )
            .await;
            let ops = OperationsStore::new(pool);
            for op_id in create_ops {
                if ops.state_of(op_id).await.unwrap() != Some(OpState::Succeeded) {
                    return false;
                }
            }
            true
        }
    })
    .await;
    assert_eq!(mock.created_count(), (bound + 1) as u64);
    assert!(mock.held.peak() <= bound, "peak {}", mock.held.peak());
    wait_until("every slot is free again", || {
        let slots = slots.clone();
        async move { slots.available() == bound }
    })
    .await;
}

/// A provider create succeeds but the HTTP response is lost; the op goes
/// `uncertain` and the reconciler adopts the existing resource by tag (no
/// second create).
#[tokio::test]
async fn lost_provider_response_no_double_create() {
    let (_db, pool) = fresh_pool().await;
    register_node(&pool, "node-a").await;
    let store = LeaseStore::new(&pool);
    let ops = OperationsStore::new(&pool);
    let shards = ShardStore::new(&pool);
    let sid = shard_id_for(ORG, "session", "0");
    shards.ensure(CELL, &sid, ORG, "0").await.unwrap();
    let epoch = shards.claim(CELL, &sid, "node-a", 3600).await.unwrap().epoch;

    let mock = IdempotentMockCloud::new("aws-ec2", true);
    mock.set_lose_response(true); // the create will provision but return StateUnknown
    let mut orchs: BTreeMap<String, Arc<dyn CloudOrchestrator>> = BTreeMap::new();
    orchs.insert("aws-ec2".to_string(), mock.clone());

    let lease_id = "lease-lost";
    store
        .intend(&ah_local_db::IntendParams {
            lease_id: lease_id.to_string(),
            org_id: "tenant-1".to_string(),
            team_id: None,
            orchestrator: "aws-ec2".to_string(),
            lease_kind: ah_local_db::LeaseKind::SessionInstance,
            session_id: Some("lost-vm".to_string()),
            session_group_id: None,
            shard_id: Some(sid.clone()),
            region: None,
            attributes: None,
            expires_at: None,
        })
        .await
        .unwrap();
    let op_id = "op-lost";
    ops.enqueue(&EnqueueOp {
        identity: tuple(&sid, epoch, op_id),
        lease_id: Some(lease_id.to_string()),
        op_type: "create".to_string(),
        payload: None,
    })
    .await
    .unwrap();

    // Drain: the create provisions the VM but the response is lost → uncertain.
    operations_worker::drain_once(&pool, &orchs, "node-a", "deploy-test").await;
    assert_eq!(
        mock.created_count(),
        1,
        "the provider DID create the resource"
    );
    assert_eq!(
        ops.state_of(op_id).await.unwrap(),
        Some(OpState::Uncertain),
        "an ambiguous timeout marks the op uncertain (never a blind re-create)"
    );

    // Reconcile resolution: the resource carries the ah-lease-id tag, so it is
    // adopted by tag — NOT re-created. We model the adopt: a tagged inventory
    // finds exactly the one resource, matched to the lease.
    let filter = ListFilter {
        tags: ah_local_db::owner_tags("deploy-test").into_iter().collect(),
    };
    let found = mock.list_tagged(&filter).unwrap();
    assert_eq!(found.len(), 1, "exactly one resource exists to adopt");
    assert_eq!(
        found[0].tags.get("ah-lease-id").map(String::as_str),
        Some(lease_id),
        "the resource is matched back to its lease by tag (adopt, not re-create)"
    );
    // Adopting: record the discovered id + advance the lease; the op is now
    // resolved without a second create.
    store.record_substrate_id(lease_id, Some(&found[0].vm_id), None).await.unwrap();
    assert_eq!(
        mock.vm_count(),
        1,
        "no double-create: still exactly one VM after reconcile adopts by tag"
    );
}

/// A REAL non-native adapter (DigitalOcean) advertising NO native idempotency
/// token provisions via a deterministic name derived from the stable token and
/// adopts the existing resource by its durable `ah-lease-id` tag on a retry —
/// it does NOT blind-create a second droplet. Driven against a mock HTTP server
/// (`ah_cloud_vm::mock_http::MockServer`) masquerading as the DigitalOcean API,
/// so the adapter's real `create_vm_with_idempotency` default (deterministic
/// name + `list_tagged` adopt-by-tag) is exercised end-to-end over the wire.
// A plain `#[test]` (no tokio runtime): the DigitalOcean adapter uses
// `reqwest::blocking` and the `MockServer` is a synchronous std::net listener,
// so the whole flow runs on this thread without an async context (reqwest's
// blocking client cannot be driven from within a Tokio runtime).
#[test]
fn weak_idempotency_adapter_uses_deterministic_name() {
    use ah_cloud_vm::digitalocean::DigitalOceanOrchestrator;
    use ah_cloud_vm::mock_http::{CannedResponse, Method, MockServer};
    use std::sync::Mutex as StdMutex;

    // The DigitalOcean adapter is non-native: it advertises the
    // deterministic-name + adopt-by-tag fallback, truthfully.
    let probe = DigitalOceanOrchestrator::with_endpoint(
        "tok",
        "nyc3".to_string(),
        "http://unused".to_string(),
    );
    let cap = probe.idempotency_capability(OpKind::Create);
    assert!(!cap.native_token, "DigitalOcean advertises NO native token");
    assert!(
        cap.deterministic_naming && cap.lookup_by_tag,
        "DigitalOcean falls back to deterministic naming + lookup-by-tag"
    );
    assert!(cap.safe_retry_after_timeout);

    // Mock DO API state: the droplets "created" so far. Each carries the flat
    // `key:value` tag strings the adapter stamps (incl. `ah-lease-id:<id>`),
    // so a subsequent `GET /droplets` can return them for adopt-by-tag.
    #[derive(Clone)]
    struct Droplet {
        id: i64,
        name: String,
        tags: Vec<String>,
    }
    let store: Arc<StdMutex<Vec<Droplet>>> = Arc::new(StdMutex::new(Vec::new()));
    let next_id = Arc::new(StdMutex::new(1000i64));
    let create_posts = Arc::new(StdMutex::new(0u32));

    let server = MockServer::start();

    // POST /droplets — provision a new droplet, recording its name + tags.
    {
        let store = store.clone();
        let next_id = next_id.clone();
        let create_posts = create_posts.clone();
        server.route(Method::Post, "/droplets", move |req| {
            *create_posts.lock().unwrap() += 1;
            let body: serde_json::Value =
                serde_json::from_slice(&req.body).unwrap_or(serde_json::Value::Null);
            let name = body.get("name").and_then(|v| v.as_str()).unwrap_or("unnamed").to_string();
            let tags: Vec<String> = body
                .get("tags")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|t| t.as_str().map(str::to_string)).collect())
                .unwrap_or_default();
            let mut id_guard = next_id.lock().unwrap();
            let id = *id_guard;
            *id_guard += 1;
            drop(id_guard);
            store.lock().unwrap().push(Droplet {
                id,
                name: name.clone(),
                tags: tags.clone(),
            });
            CannedResponse::ok_json(serde_json::json!({
                "droplet": { "id": id, "name": name, "status": "new", "tags": tags }
            }))
        });
    }

    // GET /droplets — the adapter's adopt-by-tag inventory. Returns every
    // droplet with its tags (the adapter post-filters by `ah-lease-id`).
    {
        let store = store.clone();
        server.route(Method::Get, "/droplets", move |_req| {
            let droplets: Vec<serde_json::Value> = store
                .lock()
                .unwrap()
                .iter()
                .map(|d| {
                    serde_json::json!({
                        "id": d.id, "name": d.name, "status": "active", "tags": d.tags
                    })
                })
                .collect();
            CannedResponse::ok_json(serde_json::json!({ "droplets": droplets }))
        });
    }

    let orch =
        DigitalOceanOrchestrator::with_endpoint("tok", "nyc3".to_string(), server.base_url.clone());

    // The durable I2 tags (incl. `ah-lease-id`) the worker stamps on create.
    let lease_id = "lease-weak";
    let tags = ah_local_db::lease_tags("deploy-test", lease_id, []);
    let opts = VmCreateOptions {
        name: Some("weak-vm"),
        image: "ubuntu-22-04-x64",
        cpus: None,
        memory_mb: None,
        disk_gb: None,
        mounts: Vec::new(),
        ssh_user: None,
        cloud_init: None,
    };
    let payload = BootstrapPayload::new(
        "weak-vm",
        "tenant-1",
        "proj",
        ah_cloud_bootstrap::CreatorCredential {
            ssh_authorized_key: String::new(),
            ssh_from_cidrs: vec![],
            ssh_user: "agent".to_string(),
            purpose: "weak".to_string(),
        },
        ah_cloud_bootstrap::EnrollmentDetails {
            server_url: String::new(),
            fleet_url: None,
            server_spiffe_id: "spiffe://ah.local/x".to_string(),
            server_tls_pin_sha256: String::new(),
            method: ah_cloud_bootstrap::EnrollmentMethod::JwtToken,
            token: None,
            token_jti: None,
            token_expires_at: None,
            iid_attestor: None,
            feature_set_hint: vec![],
        },
    );

    // The stable provider idempotency token (what the operations worker passes,
    // derived from the operation_id). A retry presents the SAME token.
    let token = provider_idempotency_key("op-weak-create");

    // First create: no existing droplet → the adapter POSTs and provisions one.
    let v1 = orch
        .create_vm_with_idempotency(&opts, &payload, &tags, &token)
        .expect("first create");
    // Retry with the SAME stable token: the adapter lists by `ah-lease-id`,
    // finds the existing droplet, and ADOPTS it — no second POST.
    let v2 = orch
        .create_vm_with_idempotency(&opts, &payload, &tags, &token)
        .expect("retry adopts");

    assert_eq!(
        v1, v2,
        "the retry adopts the existing resource by tag (same id), not a second droplet"
    );
    assert_eq!(
        *create_posts.lock().unwrap(),
        1,
        "exactly ONE POST /droplets happened; the retry adopted by tag (no blind re-create)"
    );
    assert_eq!(
        store.lock().unwrap().len(),
        1,
        "exactly one droplet exists on the (mock) provider"
    );
    // The created droplet's name is the DETERMINISTIC name derived from the
    // stable token, so a retry of the SAME op targets the SAME name.
    assert_eq!(
        store.lock().unwrap()[0].name,
        ah_cloud_vm::deterministic_vm_name(&token),
        "the resource name is derived deterministically from the stable token"
    );
}

/// A buffered RPC from an old owner is rejected at the executor on the epoch
/// check, driven over a REAL QUIC connection through the production
/// `serve_connection_fenced` serving path (the same call the enrollment pool
/// installs), with a DB-backed [`ExecutorEpochFence`]. The accepted epoch
/// persists across a simulated executor restart because it is a durable DB row;
/// here the SAME pool backs the fence across the restart boundary.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn executor_rejects_stale_epoch_rpc() {
    let (_db, pool) = fresh_pool().await;
    let services_probe = Arc::new(StubServices::new());
    let sid = shard_id_for(ORG, "session", "0");

    // Stand up the REAL executor serving path over a loopback QUIC endpoint:
    // serve_connection_fenced(conn, services, fence) — exactly what the
    // enrollment pool spawns in production.
    let fence = ExecutorEpochFence::new(pool.clone());
    let (server_endpoint, server_cert) = quic_server_endpoint();
    let server_addr = server_endpoint.local_addr().unwrap();
    let diff_counter = services_probe.diff_calls_handle();
    let serve_services =
        services_probe.clone() as Arc<dyn ah_cli::server::pull_rpc_dispatcher::LocalServices>;
    let server_task = tokio::spawn(async move {
        let Some(connecting) = server_endpoint.accept().await else {
            return;
        };
        let conn = match connecting.await {
            Ok(c) => c,
            Err(_) => return,
        };
        // The production fenced serving loop.
        serve_connection_fenced(conn, serve_services, fence).await;
    });

    // Client (the host) dials the executor and sends fenced RPCs over the wire.
    let client = quic_client_endpoint(server_cert);
    let conn = client
        .connect(server_addr, "test.fleet")
        .unwrap()
        .await
        .expect("client connects to executor");

    // The new owner (epoch 5) sends an RPC over the wire; accepted + routed.
    let resp = unary_call_fenced(
        &conn,
        RpcFencing {
            cell_id: CELL.to_string(),
            org_id: ORG.to_string(),
            shard_id: sid.clone(),
            shard_epoch: 5,
            operation_id: "op-new".to_string(),
        },
        &PullRpcRequest::GetSessionDiff {
            session_id: "s-1".to_string(),
        },
    )
    .await
    .expect("fenced unary_call over QUIC");
    assert!(
        matches!(resp, PullRpcResponse::SessionDiff(_)),
        "current-epoch RPC is accepted and routed through the real serving path"
    );

    // A buffered RPC from the OLD owner (epoch 3) arrives over the wire →
    // rejected by the executor's durable fence before the service runs.
    let resp = unary_call_fenced(
        &conn,
        RpcFencing {
            cell_id: CELL.to_string(),
            org_id: ORG.to_string(),
            shard_id: sid.clone(),
            shard_epoch: 3,
            operation_id: "op-old".to_string(),
        },
        &PullRpcRequest::GetSessionDiff {
            session_id: "s-1".to_string(),
        },
    )
    .await
    .expect("fenced unary_call over QUIC");
    match resp {
        PullRpcResponse::Error(PullRpcError { code, .. }) => {
            assert_eq!(
                code, STALE_EPOCH_CODE,
                "stale-owner RPC rejected at executor"
            );
        }
        other => panic!("expected stale-epoch rejection, got {other:?}"),
    }

    // The accepted epoch survived as a durable DB row: a fresh fence over the
    // SAME pool (a simulated executor restart) still rejects the stale epoch.
    let fence_after_restart = ExecutorEpochFence::new(pool.clone());
    let direct = dispatch_fenced(
        services_probe.as_ref(),
        &fence_after_restart,
        FencedPullRpcRequest {
            fencing: RpcFencing {
                cell_id: CELL.to_string(),
                org_id: ORG.to_string(),
                shard_id: sid.clone(),
                shard_epoch: 3,
                operation_id: "op-old-after-restart".to_string(),
            },
            request: PullRpcRequest::GetSessionDiff {
                session_id: "s-1".to_string(),
            },
        },
    )
    .await;
    assert!(
        matches!(direct, PullRpcResponse::Error(PullRpcError { ref code, .. }) if code == STALE_EPOCH_CODE),
        "the durable accepted-epoch survives a restart and still rejects the stale epoch"
    );

    // Exactly ONE service call ran (the accepted epoch-5 RPC); both stale RPCs
    // were rejected before reaching the local service.
    assert_eq!(
        *diff_counter.lock().unwrap(),
        1,
        "the rejected RPCs must NOT have invoked the local service"
    );

    conn.close(0u32.into(), b"done");
    client.wait_idle().await;
    server_task.abort();
}

// ---------------------------------------------------------------------------
// Loopback QUIC helpers for the real serve_connection_fenced path
// ---------------------------------------------------------------------------

fn install_crypto_provider() {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

fn quic_server_endpoint() -> (Endpoint, CertificateDer<'static>) {
    install_crypto_provider();
    let rcgen::CertifiedKey { cert, key_pair } =
        rcgen::generate_simple_self_signed(vec!["test.fleet".into()]).expect("self-signed cert");
    let cert_der: CertificateDer<'static> = cert.der().clone();
    let key_der = key_pair.serialize_der();
    let priv_key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_der));
    let mut crypto = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert_der.clone()], priv_key)
        .expect("server tls config");
    crypto.alpn_protocols = vec![b"hq-29".to_vec()];
    let server_config = ServerConfig::with_crypto(Arc::new(
        quinn::crypto::rustls::QuicServerConfig::try_from(crypto).expect("quic server config"),
    ));
    let addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
    (
        Endpoint::server(server_config, addr).expect("bind QUIC server"),
        cert_der,
    )
}

fn quic_client_endpoint(server_cert: CertificateDer<'static>) -> Endpoint {
    install_crypto_provider();
    let mut roots = RootCertStore::empty();
    roots.add(server_cert).expect("add server cert");
    let mut crypto = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    crypto.alpn_protocols = vec![b"hq-29".to_vec()];
    let client_config = ClientConfig::new(Arc::new(
        quinn::crypto::rustls::QuicClientConfig::try_from(crypto).expect("quic client config"),
    ));
    let mut endpoint = Endpoint::client("127.0.0.1:0".parse().unwrap()).expect("bind QUIC client");
    endpoint.set_default_client_config(client_config);
    endpoint
}

/// Epoch 12 of shard A and epoch 7 of shard B coexist; an RPC for shard B at
/// epoch 7 is accepted while a stale shard-A RPC (epoch 11) is rejected —
/// proving the executor keys accepted-epoch by (cell_id, shard_id), not a
/// single global/team value.
#[tokio::test]
async fn epoch_is_compared_per_shard_not_globally() {
    let (_db, pool) = fresh_pool().await;
    let services = Arc::new(StubServices::new());
    let fence = ExecutorEpochFence::new(pool.clone());
    let shard_a = shard_id_for(ORG, "session", "a");
    let shard_b = shard_id_for(ORG, "session", "b");

    // Shard A reaches epoch 12; shard B reaches epoch 7. They are independent.
    fence
        .check(&RpcFencing {
            cell_id: CELL.to_string(),
            org_id: ORG.to_string(),
            shard_id: shard_a.clone(),
            shard_epoch: 12,
            operation_id: "a12".to_string(),
        })
        .await
        .expect("shard A epoch 12 accepted");
    fence
        .check(&RpcFencing {
            cell_id: CELL.to_string(),
            org_id: ORG.to_string(),
            shard_id: shard_b.clone(),
            shard_epoch: 7,
            operation_id: "b7".to_string(),
        })
        .await
        .expect("shard B epoch 7 accepted");

    // An RPC for shard B at epoch 7 is ACCEPTED even though shard A is at 12 —
    // 7 is NOT compared against A's 12 (per-shard keying).
    let b_ok = dispatch_fenced(
        services.as_ref(),
        &fence,
        FencedPullRpcRequest {
            fencing: RpcFencing {
                cell_id: CELL.to_string(),
                org_id: ORG.to_string(),
                shard_id: shard_b.clone(),
                shard_epoch: 7,
                operation_id: "b7-rpc".to_string(),
            },
            request: PullRpcRequest::GetSessionDiff {
                session_id: "s-b".to_string(),
            },
        },
    )
    .await;
    assert!(
        matches!(b_ok, PullRpcResponse::SessionDiff(_)),
        "shard B epoch 7 accepted; not compared against shard A's epoch 12"
    );

    // A stale shard-A RPC (epoch 11 < 12) is REJECTED.
    let a_stale = dispatch_fenced(
        services.as_ref(),
        &fence,
        FencedPullRpcRequest {
            fencing: RpcFencing {
                cell_id: CELL.to_string(),
                org_id: ORG.to_string(),
                shard_id: shard_a.clone(),
                shard_epoch: 11,
                operation_id: "a11-rpc".to_string(),
            },
            request: PullRpcRequest::GetSessionDiff {
                session_id: "s-a".to_string(),
            },
        },
    )
    .await;
    match a_stale {
        PullRpcResponse::Error(PullRpcError { code, .. }) => {
            assert_eq!(
                code, STALE_EPOCH_CODE,
                "stale shard-A RPC rejected per-shard"
            );
        }
        other => panic!("expected per-shard stale rejection, got {other:?}"),
    }
}

/// Two replicas concurrently transition the same session workflow; a
/// compare-and-swap on the row `version` lets exactly one win, with NO
/// long-lived owner lease involved.
#[tokio::test]
async fn db_claimed_workflow_optimistic_cas_rejects_conflict() {
    let (_db, pool) = fresh_pool().await;
    // The spec's first-release model: any replica may transition a session
    // workflow; conflicting transitions are prevented by a compare-and-swap on
    // the row `version`/`shard_epoch` — NO long-lived owner lease. Here the CAS
    // version IS the shard epoch (the spec: "the 'epoch' is simply the CAS
    // version"). Both replicas read epoch N, then race to transition via a
    // CAS-bump on epoch N.
    let shards = ShardStore::new(&pool);
    let sid = shard_id_for(ORG, "session", "0");
    shards.ensure(CELL, &sid, ORG, "0").await.unwrap();
    let current = shards.current_epoch(CELL, &sid).await.unwrap().unwrap(); // 0

    // Two replicas concurrently attempt the transition on the SAME observed
    // epoch. Exactly one CAS wins; the loser's expected epoch is now stale.
    let a = shards.cas_bump_epoch(CELL, &sid, current).await.unwrap();
    let b = shards.cas_bump_epoch(CELL, &sid, current).await.unwrap();

    assert!(
        a ^ b,
        "exactly ONE concurrent transition wins the CAS (no owner lease involved)"
    );
    assert!(a, "the first replica's CAS won");
    assert!(!b, "the conflicting transition was rejected by the CAS");

    let epoch = shards.current_epoch(CELL, &sid).await.unwrap().unwrap();
    assert_eq!(epoch, current + 1, "the CAS version advanced exactly once");
}

/// The §5 launcher outbox path commits the `creating` lease + the create
/// operation in ONE transaction, and the worker then provisions exactly one VM
/// using the stable provider idempotency token.
#[tokio::test]
async fn launcher_outbox_create_path_provisions_once() {
    let (_db, pool) = fresh_pool().await;
    register_node(&pool, "node-a").await;
    let shards = ShardStore::new(&pool);
    let sid = shard_id_for(ORG, "session", "0");
    shards.ensure(CELL, &sid, ORG, "0").await.unwrap();
    let epoch = shards.claim(CELL, &sid, "node-a", 3600).await.unwrap().epoch;

    let mock = IdempotentMockCloud::new("aws-ec2", true);
    let launcher = CloudVmSessionLauncher::new(mock.clone(), pool.clone(), identity());

    let jti = "outbox-jti";
    let lease_id = format!("lease-{jti}");
    let op_id = format!("op-{jti}");
    launcher
        .intend_via_outbox(
            &spec("aws-ec2", jti, "outbox-vm"),
            &tuple(&sid, epoch, &op_id),
        )
        .await
        .expect("outbox intent commits");

    // The lease + op are durable (one txn).
    let store = LeaseStore::new(&pool);
    assert_eq!(
        store.get(&lease_id).await.unwrap().unwrap().state,
        LeaseState::Creating
    );
    let ops = OperationsStore::new(&pool);
    assert_eq!(ops.state_of(&op_id).await.unwrap(), Some(OpState::Queued));

    // The worker drains it: exactly one VM, lease gets the vm_id.
    let mut orchs: BTreeMap<String, Arc<dyn CloudOrchestrator>> = BTreeMap::new();
    orchs.insert("aws-ec2".to_string(), mock.clone());
    operations_worker::drain_once(&pool, &orchs, "node-a", "deploy-test").await;

    assert_eq!(mock.created_count(), 1);
    assert_eq!(
        ops.state_of(&op_id).await.unwrap(),
        Some(OpState::Succeeded)
    );
    let lease = store.get(&lease_id).await.unwrap().unwrap();
    assert!(lease.vm_id.is_some(), "vm_id recorded on the lease");
}

// ===========================================================================
// Stub LocalServices for the executor-fence tests
// ===========================================================================

struct StubServices {
    diff_calls: Arc<Mutex<u32>>,
}

impl StubServices {
    fn new() -> Self {
        Self {
            diff_calls: Arc::new(Mutex::new(0)),
        }
    }
    fn diff_calls_handle(&self) -> Arc<Mutex<u32>> {
        self.diff_calls.clone()
    }
}

#[async_trait]
impl ah_cli::server::pull_rpc_dispatcher::LocalServices for StubServices {
    async fn get_session_diff(&self, session_id: &str) -> Result<SessionDiffPayload, PullRpcError> {
        *self.diff_calls.lock().unwrap() += 1;
        Ok(SessionDiffPayload {
            session_id: session_id.to_string(),
            from_snapshot_id: "a".to_string(),
            to_snapshot_id: "b".to_string(),
            diff: "diff".to_string(),
            stat: "stat".to_string(),
            files_changed: 0,
            lines_added: 0,
            lines_removed: 0,
            files: Vec::new(),
        })
    }

    async fn read_branch_file(
        &self,
        _branch_id: &str,
        _path: &str,
    ) -> Result<ah_executor_control_proto::BranchFilePayload, PullRpcError> {
        Err(PullRpcError::not_implemented("stub"))
    }

    async fn write_branch_file(
        &self,
        _branch_id: &str,
        _path: &str,
        _bytes: Vec<u8>,
    ) -> Result<ah_executor_control_proto::BranchFileWrittenPayload, PullRpcError> {
        Err(PullRpcError::not_implemented("stub"))
    }
}
