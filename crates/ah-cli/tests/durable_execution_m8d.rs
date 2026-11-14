// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable-Execution-State-and-HA **M8** verification suite (chunk M8d:
//! read-routing policy, keep-transient-health-off-OLTP, the operational
//! DB-restore runbook mode, and the CI status gate).
//!
//! These drive the REAL production paths:
//!
//! - `ci_rejects_completed_with_failing_tests` — the evidence-derived status
//!   gate (`ah_cli::lint::status_gate` + the real `ah lint --status-gate` CLI)
//!   fails when a `completed` milestone has a non-passing verification test.
//! - `read_routing_strong_reads_go_to_primary` — the
//!   [`ah_local_db::ReadConsistency`] / [`ah_local_db::RoutedReads`] routing:
//!   a strong read is pinned to the writer pool, never a replica.
//! - `transient_health_checkpointed_not_per_heartbeat` — a burst of N
//!   heartbeats produces ZERO OLTP writes; only the periodic
//!   `ExecutorPresenceRegistry::checkpoint_presence` writes.
//! - `restore_runbook_quarantine_only_does_not_reap` — in the restore-runbook
//!   mode an unknown tagged resource is NOT deleted even past the normal
//!   quarantine threshold, and reaping resumes only after reconciliation
//!   completes AND the operator approves.

use ah_process_output::ReliableOutput;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_cli::agent::reconciler::{
    ReconcileConfig, Reconciler, RestoreDisposition, RestoreMode, SessionLiveness,
};
use ah_cli::lint::status_gate;
use ah_cloud_vm::{CloudOrchestrator, ListFilter, TaggedResource};
use ah_local_db::{
    AnyPool, Database, InstanceLease, LeaseStore, ReadConsistency, RoutedReads, TeamMembershipStore,
};
use ah_rest_server::executor_presence::{
    ExecutorPresenceRegistry, PresenceCheckpointSink, PresenceConfig,
};
use ah_vm::{
    ExecOptions, ExecResult, SshEndpoint, VmCreateOptions, VmError, VmId, VmInfo, VmOrchestrator,
    VmState,
};
use async_trait::async_trait;

const DEPLOYMENT: &str = "deploy-m8d";

// ===========================================================================
// 4. CI status gate — `ci_rejects_completed_with_failing_tests`
// ===========================================================================

const FIXTURE_COMPLETED_BUT_FAILING: &str = r#"#+TITLE: M8d Fixture Milestones

* Document
  :PROPERTIES:
  :next_steps: n/a
  :last_updated: 2026-06-16
  :current_milestone: M0
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: fixture for the status gate
  :related_specs: none
  :END:

* Milestones

** M0: Completed but with a non-passing test
   :PROPERTIES:
   :status: completed
   :depends_on:
   :END:

*** Deliverables
    - [x] thing

*** Verification
    - test_name: test_green
      description: a passing test
      status: passing
    - test_name: test_red
      description: a test that is not passing
      status: pending
"#;

const FIXTURE_CLEAN: &str = r#"#+TITLE: M8d Fixture Milestones

* Document
  :PROPERTIES:
  :next_steps: n/a
  :last_updated: 2026-06-16
  :current_milestone: M0
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: fixture for the status gate
  :related_specs: none
  :END:

* Milestones

** M0: Completed and consistent
   :PROPERTIES:
   :status: completed
   :depends_on:
   :END:

*** Deliverables
    - [x] thing

*** Verification
    - test_name: test_green
      description: a passing test
      status: passing
"#;

fn write_fixture(dir: &std::path::Path, name: &str, content: &str) -> std::path::PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, content).expect("write fixture");
    path
}

/// M8 verification test `ci_rejects_completed_with_failing_tests`: a milestone
/// marked `completed` whose linked verification test is not `passing` fails the
/// status-gate CI check; a clean fixture passes. Exercises BOTH the in-process
/// gate function the CLI calls AND the real `ah lint --status-gate` binary.
#[test]
fn ci_rejects_completed_with_failing_tests() {
    let tmp = tempfile::tempdir().expect("tempdir");

    // --- The failing fixture: a completed milestone with a pending test. ---
    let failing = write_fixture(
        tmp.path(),
        "failing.milestones.org",
        FIXTURE_COMPLETED_BUT_FAILING,
    );
    let violations = status_gate::check_path(&failing).expect("gate runs");
    assert_eq!(
        violations.len(),
        1,
        "the completed milestone's non-passing test must be flagged; got {violations:?}"
    );
    assert_eq!(violations[0].test_name, "test_red");
    assert_eq!(violations[0].test_status, "pending");

    // --- The clean fixture: a completed milestone whose tests all pass. ---
    let clean = write_fixture(tmp.path(), "clean.milestones.org", FIXTURE_CLEAN);
    let clean_violations = status_gate::check_path(&clean).expect("gate runs");
    assert!(
        clean_violations.is_empty(),
        "a consistent completed milestone must pass the gate; got {clean_violations:?}"
    );

    // --- The REAL CLI path: `ah lint --status-gate <file>` returns non-zero
    //     on the failing fixture and zero on the clean one. This is exactly
    //     what the pre-commit `milestone-status-gate` hook (and therefore CI)
    //     invokes. ---
    let ah = assert_cmd::cargo::cargo_bin!("ah");

    let failing_out = std::process::Command::new(ah)
        .args(["lint", "--status-gate"])
        .arg(&failing)
        .reliable_output()
        .expect("run ah lint --status-gate on failing fixture");
    assert!(
        !failing_out.status.success(),
        "status gate must FAIL (non-zero) on a completed-but-failing milestone; \
         stdout={} stderr={}",
        String::from_utf8_lossy(&failing_out.stdout),
        String::from_utf8_lossy(&failing_out.stderr),
    );

    let clean_out = std::process::Command::new(ah)
        .args(["lint", "--status-gate"])
        .arg(&clean)
        .reliable_output()
        .expect("run ah lint --status-gate on clean fixture");
    assert!(
        clean_out.status.success(),
        "status gate must PASS (zero) on a consistent completed milestone; \
         stdout={} stderr={}",
        String::from_utf8_lossy(&clean_out.stdout),
        String::from_utf8_lossy(&clean_out.stderr),
    );
}

// ===========================================================================
// 1. Read-routing policy — `read_routing_strong_reads_go_to_primary`
// ===========================================================================

/// M8d (§4): the read-routing policy pins strong reads to the writer/primary
/// and may route stale-tolerant reads to a replica. A strong read can NEVER
/// silently land on a replica.
#[tokio::test]
async fn read_routing_strong_reads_go_to_primary() {
    // Two INDEPENDENT databases stand in for the primary (writer) and a read
    // replica. They must be physically isolated stores — `open_in_memory` uses
    // SQLite shared-cache `:memory:`, which is process-global, so we use two
    // distinct temp-file SQLite databases instead. We attach the replica's pool
    // as the reader endpoint. Pool identity is established by seeding a lease
    // row on the REPLICA only — a strong read pinned to the primary physically
    // cannot see it, while a stale-tolerant read routed to the replica can.
    // This proves the routing sends each consistency class to a DIFFERENT
    // physical store, not just a different reference.
    let tmp = tempfile::tempdir().expect("tempdir");
    let primary = Database::open(
        &format!("sqlite:{}", tmp.path().join("primary.db").display()),
        &Default::default(),
    )
    .await
    .expect("primary");
    let replica = Database::open(
        &format!("sqlite:{}", tmp.path().join("replica.db").display()),
        &Default::default(),
    )
    .await
    .expect("replica");

    // Seed a lease that exists ONLY in the replica store.
    {
        let replica_store = LeaseStore::new(replica.pool());
        replica_store
            .intend(&ah_local_db::IntendParams {
                lease_id: "replica-only-lease".to_string(),
                org_id: ah_local_db::DEFAULT_TENANT_ID.to_string(),
                team_id: None,
                orchestrator: "aws-ec2".to_string(),
                lease_kind: ah_local_db::LeaseKind::SessionInstance,
                session_id: None,
                session_group_id: None,
                shard_id: None,
                region: None,
                attributes: None,
                expires_at: None,
            })
            .await
            .expect("seed replica-only lease");
    }

    let db = primary.with_reader_pool(replica.pool().clone());
    assert!(db.has_reader(), "a reader endpoint is configured");

    // The address of `db.pool()` is the canonical writer-pool reference.
    let primary_ref = db.pool() as *const AnyPool;

    // Strong reads → ALWAYS the same reference as the writer/primary pool.
    let strong = db.reader_pool(ReadConsistency::Strong) as *const AnyPool;
    assert_eq!(
        strong, primary_ref,
        "a strong read must be routed to the writer/primary pool reference"
    );
    // And it physically cannot observe replica-only state: a strong-routed
    // lease read on the primary does not find the replica-only lease.
    let strong_store = LeaseStore::new(db.reader_pool(ReadConsistency::Strong));
    assert!(
        strong_store.get("replica-only-lease").await.expect("strong read").is_none(),
        "a strong read is on the primary and must NOT see the replica-only lease"
    );

    // Stale-tolerant reads MAY use the replica when one is configured — and
    // physically observe the replica-only lease.
    let stale = db.reader_pool(ReadConsistency::StaleTolerant) as *const AnyPool;
    assert_ne!(
        stale, primary_ref,
        "a stale-tolerant read uses the replica reference, not the primary"
    );
    let stale_store = LeaseStore::new(db.reader_pool(ReadConsistency::StaleTolerant));
    assert!(
        stale_store.get("replica-only-lease").await.expect("stale read").is_some(),
        "a stale-tolerant read is routed to the replica and sees the replica-only lease"
    );

    // The store-level routing: a strong-read store (membership = authz input)
    // is pinned to the primary by its declared READ_CONSISTENCY constant.
    assert_eq!(
        TeamMembershipStore::READ_CONSISTENCY,
        ReadConsistency::Strong,
        "membership reads are strong (authorization input)"
    );
    assert_eq!(
        <ah_local_db::ShardStore as RoutedReads>::READ_CONSISTENCY,
        ReadConsistency::Strong,
        "shard-ownership reads are strong"
    );
    assert_eq!(
        <ah_local_db::LeaseStore as RoutedReads>::READ_CONSISTENCY,
        ReadConsistency::Strong,
        "lease-state reads are strong"
    );
    assert_eq!(
        <ah_local_db::OperationsStore as RoutedReads>::READ_CONSISTENCY,
        ReadConsistency::Strong,
        "operation-state reads are strong"
    );
    let membership_pool = db.store_pool::<TeamMembershipStore>() as *const AnyPool;
    assert_eq!(
        membership_pool, primary_ref,
        "the routed pool for a strong-read store is the primary, never the replica"
    );

    // And with NO replica configured, every read falls back to the primary —
    // the safe default that can never serve a stale strong read.
    let single = Database::open_in_memory().await.expect("single");
    let single_primary = single.pool() as *const AnyPool;
    assert!(!single.has_reader());
    assert_eq!(
        single.reader_pool(ReadConsistency::StaleTolerant) as *const AnyPool,
        single_primary,
        "with no replica, even a stale-tolerant read falls back to the primary"
    );
}

// ===========================================================================
// 2. Transient health off the OLTP hot path —
//    `transient_health_checkpointed_not_per_heartbeat`
// ===========================================================================

/// A checkpoint sink that COUNTS the OLTP writes the presence layer issues, so
/// the test can prove heartbeats never write and only the periodic checkpoint
/// does.
struct CountingCheckpointSink {
    writes: Arc<AtomicU64>,
}

#[async_trait]
impl PresenceCheckpointSink for CountingCheckpointSink {
    async fn checkpoint_last_seen(&self, _lease_id: &str) -> Result<(), String> {
        self.writes.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

/// M8d (§4): executor heartbeats live in gateway memory and are NEVER
/// synchronously persisted to the OLTP primary; only a periodic checkpoint
/// writes the minimum durable state. A burst of N heartbeats must produce ZERO
/// OLTP writes, and only the periodic checkpoint produces (one per live
/// executor) — never N.
#[tokio::test]
async fn transient_health_checkpointed_not_per_heartbeat() {
    let writes = Arc::new(AtomicU64::new(0));
    let registry = ExecutorPresenceRegistry::new(PresenceConfig::tight_for_tests());
    registry
        .set_checkpoint_sink(Arc::new(CountingCheckpointSink {
            writes: writes.clone(),
        }))
        .await;

    let now = std::time::Instant::now();
    registry.register_with_lease("exec-1", "vm-1", "lease-1", now).await;

    // A burst of N heartbeats — the OLTP hot path must stay untouched.
    const N: u64 = 100;
    for i in 0..N {
        registry.record_heartbeat("exec-1", now + Duration::from_millis(i)).await;
    }
    assert_eq!(
        writes.load(Ordering::SeqCst),
        0,
        "a burst of {N} heartbeats must produce ZERO OLTP writes (transient health is in-memory)"
    );

    // The periodic checkpoint writes the minimum durable state: exactly one
    // write for the one live executor — not N.
    let checkpointed = registry.checkpoint_presence().await;
    assert_eq!(checkpointed, 1, "one live executor checkpointed");
    assert_eq!(
        writes.load(Ordering::SeqCst),
        1,
        "the periodic checkpoint produces exactly one OLTP write per live executor, not one per heartbeat"
    );

    // More heartbeats after the checkpoint still don't write.
    for i in 0..N {
        registry.record_heartbeat("exec-1", now + Duration::from_millis(1000 + i)).await;
    }
    assert_eq!(
        writes.load(Ordering::SeqCst),
        1,
        "post-checkpoint heartbeats still never touch the OLTP primary"
    );

    // A second checkpoint tick writes once more (one per live executor per
    // tick), confirming writes scale with the SLOW checkpoint cadence, not the
    // heartbeat cadence.
    registry.checkpoint_presence().await;
    assert_eq!(
        writes.load(Ordering::SeqCst),
        2,
        "writes scale with the checkpoint cadence (2 ticks → 2 writes), not the {N}-heartbeat cadence"
    );
}

// ===========================================================================
// 3. DB-restore runbook mode —
//    `restore_runbook_quarantine_only_does_not_reap`
// ===========================================================================

#[derive(Clone)]
struct RestoreMockResource {
    vm_id: String,
    state: VmState,
    tags: BTreeMap<String, String>,
    created_at: Option<String>,
}

struct RestoreMockCloud {
    cloud_id: &'static str,
    resources: Mutex<Vec<RestoreMockResource>>,
    deleted: Mutex<Vec<String>>,
}

impl RestoreMockCloud {
    fn new(cloud_id: &'static str) -> Arc<Self> {
        Arc::new(Self {
            cloud_id,
            resources: Mutex::new(Vec::new()),
            deleted: Mutex::new(Vec::new()),
        })
    }

    /// Seed an unknown owner-tagged resource (no lease) with an explicit
    /// creation time and optional lease-id tag.
    fn seed(&self, vm_id: &str, lease_id: Option<&str>, created_at: Option<&str>) {
        let mut tags = BTreeMap::new();
        tags.insert("ah-owner".to_string(), DEPLOYMENT.to_string());
        if let Some(lid) = lease_id {
            tags.insert("ah-lease-id".to_string(), lid.to_string());
        }
        self.resources.lock().unwrap().push(RestoreMockResource {
            vm_id: vm_id.to_string(),
            state: VmState::Running,
            tags,
            created_at: created_at.map(str::to_string),
        });
    }

    fn present(&self, vm_id: &str) -> bool {
        self.resources.lock().unwrap().iter().any(|r| r.vm_id == vm_id)
    }
    fn deleted(&self) -> Vec<String> {
        self.deleted.lock().unwrap().clone()
    }
}

fn restore_vm_info(id: &str) -> VmInfo {
    VmInfo {
        id: id.to_string(),
        name: id.to_string(),
        state: VmState::Running,
        arch: Some("x86_64".to_string()),
        os: Some("linux".to_string()),
        ssh_endpoint: None,
    }
}

impl VmOrchestrator for RestoreMockCloud {
    fn id(&self) -> &'static str {
        self.cloud_id
    }
    fn name(&self) -> &'static str {
        "Restore Mock Cloud (M8d)"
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
        self.deleted.lock().unwrap().push(vm.clone());
        let mut rs = self.resources.lock().unwrap();
        if let Some(pos) = rs.iter().position(|r| &r.vm_id == vm) {
            rs.remove(pos);
            Ok(())
        } else {
            Err(VmError::NotFound(vm.clone()))
        }
    }
    fn get_vm(&self, vm: &VmId) -> Result<VmInfo, VmError> {
        if self.present(vm) {
            Ok(restore_vm_info(vm))
        } else {
            Err(VmError::NotFound(vm.clone()))
        }
    }
    fn list_vms(&self) -> Result<Vec<VmInfo>, VmError> {
        Ok(self
            .resources
            .lock()
            .unwrap()
            .iter()
            .map(|r| restore_vm_info(&r.vm_id))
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

impl CloudOrchestrator for RestoreMockCloud {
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
                created_at: r.created_at.clone(),
            })
            .collect())
    }
}

struct NeverLive;
#[async_trait]
impl SessionLiveness for NeverLive {
    async fn is_live(&self, _lease: &InstanceLease, _w: Duration) -> bool {
        false
    }
}

fn restore_reconciler(
    pool: AnyPool,
    cloud: Arc<RestoreMockCloud>,
    config: ReconcileConfig,
) -> Reconciler {
    let mut orchestrators: HashMap<String, Arc<dyn CloudOrchestrator>> = HashMap::new();
    orchestrators.insert(cloud.cloud_id().to_string(), cloud);
    Reconciler::new(pool, orchestrators, Arc::new(NeverLive), config)
}

/// M8d (§3): in the DB-restore runbook mode an unknown tagged resource is NOT
/// deleted even past the normal quarantine threshold; the runbook classifies
/// resources (newer-than-horizon = expected unknown; provable ownership =
/// reconstruct; the rest = operator-approval set) and reaping resumes only
/// after reconciliation completes AND the operator approves.
#[tokio::test]
async fn restore_runbook_quarantine_only_does_not_reap() {
    // Distinct temp-file DBs (the restore DB and the plain-sanity DB below)
    // must be physically isolated; shared-cache `:memory:` would alias them.
    let tmp = tempfile::tempdir().expect("tempdir");
    let db = Database::open(
        &format!("sqlite:{}", tmp.path().join("restore.db").display()),
        &Default::default(),
    )
    .await
    .expect("db");
    let pool = db.pool().clone();
    let cloud = RestoreMockCloud::new("aws-ec2");

    // The DB was restored to this horizon. Resources created AFTER it are the
    // expected "unknown" (work the restore rewound).
    let horizon = "2026-06-16T00:00:00Z";

    // (a) created AFTER the horizon, no lease tag → expected unknown.
    cloud.seed("vm-new", None, Some("2026-06-16T12:00:00Z"));
    // (b) created BEFORE the horizon, with a provable lease-id tag → can be
    //     reconstructed.
    cloud.seed(
        "vm-owned",
        Some("lease-owned"),
        Some("2026-06-15T00:00:00Z"),
    );
    // (c) created BEFORE the horizon, no lease tag → operator-approval set.
    cloud.seed("vm-orphan", None, Some("2026-06-15T00:00:00Z"));

    // Restore mode with the normal thresholds set so SMALL that, absent the
    // runbook, the quarantine reaper WOULD delete an unknown resource.
    let mut config = ReconcileConfig::new(DEPLOYMENT, Duration::from_secs(120))
        .with_restore_mode(RestoreMode::new(horizon));
    config.quarantine_min_age = Duration::from_millis(1);
    config.quarantine_min_scans = 1;

    let r = restore_reconciler(pool.clone(), cloud.clone(), config.clone());

    // First runbook pass: classifies + records every unknown (and reconstructs
    // the provable-ownership lease). We assert classification on THIS report;
    // a second pass below proves the runbook stays non-destructive even after
    // the quarantine scan count would normally make unknowns delete-eligible.
    let report = r.run_restore_runbook().await;
    tokio::time::sleep(Duration::from_millis(5)).await;
    let second = r.run_restore_runbook().await;

    // NOTHING was deleted on either pass — the restore runbook never reaps live
    // cloud work, even past the (tiny) quarantine threshold.
    assert!(
        cloud.deleted().is_empty(),
        "the restore runbook must NOT delete any resource; deleted={:?}",
        cloud.deleted()
    );
    assert!(cloud.present("vm-new"));
    assert!(cloud.present("vm-orphan"));
    assert!(
        second.reconciliation_complete,
        "second pass also completes with no deletion"
    );

    // The runbook classified each unknown resource correctly on the first pass.
    let find = |vm: &str| report.findings.iter().find(|f| f.vm_id == vm).cloned();
    assert_eq!(
        find("vm-new").map(|f| f.disposition),
        Some(RestoreDisposition::NewerThanHorizon),
        "a resource created after the restored horizon is the expected unknown"
    );
    assert_eq!(
        find("vm-owned").map(|f| f.disposition),
        Some(RestoreDisposition::LeaseReconstructable),
        "a resource with a provable lease-id tag is reconstructable"
    );
    assert_eq!(
        find("vm-orphan").map(|f| f.disposition),
        Some(RestoreDisposition::RequiresOperatorApproval),
        "an older-than-horizon resource with no provable ownership needs operator approval"
    );
    assert!(
        report.requires_operator_approval.contains(&"vm-orphan".to_string()),
        "the orphan is in the operator-approval set"
    );
    assert!(report.reconciliation_complete, "all accounts inventoried");

    // The reconstructed lease was adopted (so a later normal pass renews, not
    // reaps, it).
    let store = LeaseStore::new(&pool);
    let adopted = store.get("lease-owned").await.unwrap();
    assert!(
        adopted.is_some(),
        "the provable-ownership lease was reconstructed"
    );
    assert_eq!(adopted.unwrap().vm_id.as_deref(), Some("vm-owned"));

    // Reaping must NOT resume until BOTH reconciliation is complete AND the
    // operator approves.
    assert!(
        !config.destructive_reaping_allowed(),
        "destructive reaping stays disabled during the restore runbook before approval"
    );

    // A normal reconcile pass while still in restore mode (no approval) still
    // does not delete the operator-approval orphan, even though its thresholds
    // are tiny.
    let _ = r.reconcile_once().await;
    assert!(
        cloud.deleted().is_empty(),
        "a normal reconcile in restore mode (pre-approval) must still not reap; deleted={:?}",
        cloud.deleted()
    );

    // Once reconciliation is complete AND the operator approves, normal reaping
    // is permitted again.
    let approved =
        ReconcileConfig::new(DEPLOYMENT, Duration::from_secs(120)).with_restore_mode(RestoreMode {
            db_horizon: horizon.to_string(),
            operator_approved_unknown_set: true,
            reconciliation_complete: true,
        });
    // The runbook flips quarantine_only on, but with approval + completion the
    // resume gate opens, so destructive reaping is allowed again only here.
    assert!(
        approved.restore.as_ref().unwrap().may_resume_reaping(),
        "approval + completion clears the resume gate"
    );

    // Sanity: WITHOUT restore mode, the same orphan WOULD be reaped past the
    // threshold — proving the runbook is what suppressed the delete.
    let plain_cloud = RestoreMockCloud::new("aws-ec2");
    plain_cloud.seed("vm-orphan2", None, Some("2026-06-15T00:00:00Z"));
    let plain_db = Database::open(
        &format!("sqlite:{}", tmp.path().join("plain.db").display()),
        &Default::default(),
    )
    .await
    .expect("db2");
    let mut plain_cfg = ReconcileConfig::new(DEPLOYMENT, Duration::from_secs(120));
    plain_cfg.quarantine_min_age = Duration::from_millis(1);
    plain_cfg.quarantine_min_scans = 1;
    let plain = restore_reconciler(plain_db.pool().clone(), plain_cloud.clone(), plain_cfg);
    let _ = plain.reconcile_once().await;
    tokio::time::sleep(Duration::from_millis(5)).await;
    let _ = plain.reconcile_once().await;
    assert!(
        plain_cloud.deleted().contains(&"vm-orphan2".to_string()),
        "a plain (non-restore) reconcile DOES reap an unknown past the threshold — \
         confirming the restore runbook is what prevented the delete above; deleted={:?}",
        plain_cloud.deleted()
    );
}
