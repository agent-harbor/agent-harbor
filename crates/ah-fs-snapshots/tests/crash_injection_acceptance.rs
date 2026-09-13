// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Crash-injection acceptance harness — Task-Resource-Management **M7** (§3/§4).
//!
//! This is the campaign's **acceptance gate**: it turns the failure-mode
//! catalog (`specs/Public/Task-Resource-Management.md` §3) into an automated
//! fault-injection suite that composes the *real* building blocks from the
//! earlier milestones and proves — under each failure — the three invariants:
//!
//! 1. **No orphaned resource remains undiscoverable** — the M2 inventory (R3
//!    self-describing identity) always finds it.
//! 2. **The reaper reclaims it when appropriate** — the M3 reconciler destroys a
//!    genuinely leaked resource (after the salvage window / quarantine
//!    thresholds) and advances its M1 intent to `terminated` only after a
//!    confirming re-inventory (confirm-before-terminal).
//! 3. **No live / intent-backed branch is wrongly deleted** — a branch whose
//!    owner still heartbeats, or whose intent survived, is adopted, never reaped.
//!
//! Nothing here is stubbed: every scenario drives the real
//! [`Reconciler`](ah_fs_snapshots::reconciler::Reconciler) engine against the
//! real M1 ledger ([`ResourceIntentStore`]) and the real durable
//! [`QuarantineStore`], with the substrate itself modelled by a controllable
//! in-memory fake provider (the same fake-provider pattern M3/M4 use). The
//! faults are injected the way the catalog describes them — a stale heartbeat,
//! a crash between substrate-create and R2 write-back (an on-disk DB
//! close/reopen), a reboot that wipes ephemeral handles, an out-of-order forced
//! teardown, and a PITR restore whose ledger lost the intent for a live
//! resource.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use async_trait::async_trait;

use ah_fs_snapshots::Result as ProviderResult;
use ah_fs_snapshots::reconciler::{QuarantineConfig, ReconcileConfig, Reconciler};
use ah_fs_snapshots::resource_provider::{
    DestroyOutcome, DiscoveredResource, OwnerTags, ProviderHealth, RecoverOutcome,
    ReestablishOutcome, ReestablishTarget, ResourceHandle, ResourcePlan, ResourceProvider,
    ResourceProviderKind,
};

use ah_local_db::connection::PoolConfig;
use ah_local_db::quarantine::QuarantineStore;
use ah_local_db::resource_intents::{
    ResourceIntentPlan, ResourceIntentState, ResourceIntentStore,
    ResourceProvider as LedgerProvider,
};
use ah_local_db::{AnyPool, Database, db_now_plus};

const DEPLOYMENT: &str = "dep-m7";

// ===========================================================================
// Controllable fake substrate + provider (the same pattern as the M3/M4 fakes)
// ===========================================================================

/// A cloneable in-memory model of one substrate. Every clone shares the same
/// state, so a test both drives the provider and observes the recorded calls
/// (created / destroyed / re-established) without downcasting.
#[derive(Clone)]
struct Substrate {
    kind: ResourceProviderKind,
    /// Resources currently visible to `inventory()` — the *live* substrate
    /// state (an established handle or an allocated resource), keyed by identity.
    inventory: Arc<Mutex<Vec<DiscoveredResource>>>,
    /// Branch ids whose **durable** on-disk data exists (survives a reboot,
    /// independent of whether the ephemeral handle is up). Drives
    /// `durable_data_present` / `reestablish`.
    durable: Arc<Mutex<HashSet<String>>>,
    /// Planned names passed to `create()` (to prove no blind second create).
    create_calls: Arc<Mutex<Vec<String>>>,
    /// Identities passed to `destroy()`, in call order (to prove teardown order).
    destroy_calls: Arc<Mutex<Vec<String>>>,
    /// Branch ids passed to `reestablish()`.
    reestablish_calls: Arc<Mutex<Vec<String>>>,
    health: Arc<Mutex<ProviderHealth>>,
}

impl Substrate {
    fn new(kind: ResourceProviderKind) -> Self {
        Self {
            kind,
            inventory: Arc::new(Mutex::new(Vec::new())),
            durable: Arc::new(Mutex::new(HashSet::new())),
            create_calls: Arc::new(Mutex::new(Vec::new())),
            destroy_calls: Arc::new(Mutex::new(Vec::new())),
            reestablish_calls: Arc::new(Mutex::new(Vec::new())),
            health: Arc::new(Mutex::new(ProviderHealth::Ok)),
        }
    }

    /// Inject a resource that already exists on the substrate (e.g. a resource
    /// the substrate created just before a crash, or a leak with no intent).
    fn insert(&self, res: DiscoveredResource) {
        if let Some(b) = &res.owning_branch_id {
            self.durable.lock().unwrap().insert(b.clone());
        }
        self.inventory.lock().unwrap().push(res);
    }

    /// Replace the durable-data set with exactly `branches` — used to model a
    /// reboot after which only some branches' backing data survived.
    fn set_durable_only(&self, branches: &[&str]) {
        let mut d = self.durable.lock().unwrap();
        d.clear();
        d.extend(branches.iter().map(|s| s.to_string()));
    }

    /// Model a reboot: every ephemeral handle is wiped; durable data persists.
    fn reboot(&self) {
        self.inventory.lock().unwrap().clear();
    }

    fn destroyed(&self) -> Vec<String> {
        self.destroy_calls.lock().unwrap().clone()
    }

    fn created(&self) -> Vec<String> {
        self.create_calls.lock().unwrap().clone()
    }

    fn reestablished(&self) -> Vec<String> {
        self.reestablish_calls.lock().unwrap().clone()
    }

    fn has_identity(&self, identity: &str) -> bool {
        self.inventory.lock().unwrap().iter().any(|r| r.identity == identity)
    }
}

/// A fake [`ResourceProvider`] over a [`Substrate`]. `inventory` returns the
/// live substrate list, `destroy` removes the resource (so a confirming
/// re-inventory sees it gone), `create` allocates a resource stamped with its
/// owning branch, and `reestablish` re-mounts a durable branch's wiped handle.
struct FakeProvider {
    substrate: Substrate,
}

impl FakeProvider {
    fn new(substrate: Substrate) -> Self {
        Self { substrate }
    }
}

#[async_trait]
impl ResourceProvider for FakeProvider {
    fn kind(&self) -> ResourceProviderKind {
        self.substrate.kind
    }

    fn plan(&self, branch_id: &str) -> ResourcePlan {
        ResourcePlan {
            branch_id: branch_id.to_string(),
            kind: self.substrate.kind,
            resource_kind: "attachment".to_string(),
            planned_name: format!("plan-{branch_id}"),
            idempotency_token: format!("fake:{branch_id}"),
        }
    }

    async fn create(
        &self,
        plan: &ResourcePlan,
        owner: &OwnerTags,
    ) -> ProviderResult<ResourceHandle> {
        self.substrate.create_calls.lock().unwrap().push(plan.planned_name.clone());
        let identity = format!("disk-{}", plan.branch_id);
        self.substrate.insert(DiscoveredResource {
            kind: self.substrate.kind,
            resource_kind: "attachment".to_string(),
            identity: identity.clone(),
            owning_branch_id: Some(owner.branch_id.clone()),
            deployment_id: Some(owner.deployment_id.clone()),
            lease_id: None,
            lease_expires_at: None,
            creation_time: Some(SystemTime::now()),
            teardown_rank: 1,
        });
        Ok(ResourceHandle {
            kind: self.substrate.kind,
            resource_kind: "attachment".to_string(),
            identity,
            token: plan.idempotency_token.clone(),
            owning_branch_id: owner.branch_id.clone(),
            deployment_id: owner.deployment_id.clone(),
        })
    }

    async fn inventory(&self, _deployment_id: &str) -> ProviderResult<Vec<DiscoveredResource>> {
        Ok(self.substrate.inventory.lock().unwrap().clone())
    }

    async fn destroy(&self, target: &DiscoveredResource) -> ProviderResult<DestroyOutcome> {
        self.substrate.destroy_calls.lock().unwrap().push(target.identity.clone());
        let mut inv = self.substrate.inventory.lock().unwrap();
        let before = inv.len();
        inv.retain(|r| r.identity != target.identity);
        if let Some(b) = &target.owning_branch_id {
            self.substrate.durable.lock().unwrap().remove(b);
        }
        Ok(if inv.len() < before {
            DestroyOutcome::Destroyed
        } else {
            DestroyOutcome::AlreadyGone
        })
    }

    async fn health(&self) -> ProviderHealth {
        self.substrate.health.lock().unwrap().clone()
    }

    async fn recover(&self) -> ProviderResult<RecoverOutcome> {
        Ok(RecoverOutcome::Recovered("fake reset".to_string()))
    }

    async fn durable_data_present(&self, target: &ReestablishTarget) -> ProviderResult<bool> {
        Ok(
            self.substrate.durable.lock().unwrap().contains(&target.branch_id)
                || self.substrate.has_identity(&format!("disk-{}", target.branch_id)),
        )
    }

    async fn reestablish(&self, target: &ReestablishTarget) -> ProviderResult<ReestablishOutcome> {
        self.substrate.reestablish_calls.lock().unwrap().push(target.branch_id.clone());
        if self.substrate.durable.lock().unwrap().contains(&target.branch_id) {
            let identity = format!("disk-{}", target.branch_id);
            if !self.substrate.has_identity(&identity) {
                self.substrate.inventory.lock().unwrap().push(DiscoveredResource {
                    kind: self.substrate.kind,
                    resource_kind: "attachment".to_string(),
                    identity: identity.clone(),
                    owning_branch_id: Some(target.branch_id.clone()),
                    deployment_id: Some(target.deployment_id.clone()),
                    lease_id: None,
                    lease_expires_at: None,
                    creation_time: Some(SystemTime::now()),
                    teardown_rank: 1,
                });
            }
            Ok(ReestablishOutcome::Reestablished(identity))
        } else {
            Ok(ReestablishOutcome::NoHandleNeeded)
        }
    }
}

// ===========================================================================
// Helpers
// ===========================================================================

fn providers(substrate: &Substrate) -> [Box<dyn ResourceProvider>; 1] {
    [Box::new(FakeProvider::new(substrate.clone()))]
}

fn cfg() -> ReconcileConfig {
    ReconcileConfig::new(DEPLOYMENT)
}

/// A discovered FSKit-attachment resource with the R3 owning-branch id and a
/// creation time.
fn res(identity: &str, branch: Option<&str>, ct: Option<SystemTime>) -> DiscoveredResource {
    DiscoveredResource {
        kind: ResourceProviderKind::AgentHarborFsFskit,
        resource_kind: "attachment".to_string(),
        identity: identity.to_string(),
        owning_branch_id: branch.map(str::to_string),
        deployment_id: Some(DEPLOYMENT.to_string()),
        lease_id: None,
        lease_expires_at: None,
        creation_time: ct,
        teardown_rank: 1,
    }
}

/// Seed a branch + a `running` intent whose recorded identity is `identity`
/// (composes the real M1 write-ahead `provision`: R1 commit → create → R2
/// write-back).
async fn seed_running_intent(store: &ResourceIntentStore, branch: &str, identity: &str) -> String {
    store.ensure_branch(branch).await.expect("ensure branch");
    let plan = ResourceIntentPlan {
        branch_id: branch.to_string(),
        provider: LedgerProvider::AgentHarborFsFskit,
        resource_kind: "attachment".to_string(),
        planned_name: format!("plan-{branch}"),
        idempotency_token: format!("fake:{branch}"),
    };
    let identity = identity.to_string();
    let intent = store
        .provision(&plan, move |_i| {
            let identity = identity.clone();
            async move { Ok(identity) }
        })
        .await
        .expect("provision");
    intent.id
}

/// Inject a stale owning-branch heartbeat: rewrite the branch row's `last_seen`
/// to `secs_ago` in the past (DB time), modelling a holder whose last heartbeat
/// stopped that long ago (an OOM kill / crash). This is the salvage-window
/// fault the §3 catalog's first row describes ("session heartbeat stops").
async fn backdate_branch_heartbeat(pool: &AnyPool, branch: &str, secs_ago: i64) {
    let stale = db_now_plus(pool, -secs_ago).await.expect("db_now_plus");
    let updated = sqlx::query("UPDATE resource_branches SET last_seen = ? WHERE id = ?")
        .bind(&stale)
        .bind(branch)
        .execute(pool)
        .await
        .expect("backdate branch heartbeat");
    assert_eq!(
        updated.rows_affected(),
        1,
        "branch row must exist to backdate"
    );
}

// ===========================================================================
// Scenario 1 — Agent / holder OOM-killed mid-branch
// ===========================================================================

/// **§3 row 1 — agent process OOM-killed / panics.** The holder's resources are
/// left with no live owner. Its session heartbeat stops (we backdate the
/// owning-branch heartbeat past the salvage window); a co-resident branch whose
/// holder still heartbeats stays fresh. The reaper reclaims *only* the
/// abandoned branch's resource (destroy + confirm-before-terminal), while the
/// live branch is adopted and — crucially — the reaped branch's ownership-root
/// **record persists** (only its ephemeral resource is reclaimed).
#[tokio::test]
async fn e2e_no_leak_on_agent_oom_kill_midbranch() {
    let db = Database::open_in_memory().await.expect("open db");
    let store = ResourceIntentStore::new(db.pool());

    // Two branches, each with a running intent + its live substrate resource.
    let oom = seed_running_intent(&store, "b-oom", "disk-b-oom").await;
    let live = seed_running_intent(&store, "b-live", "disk-b-live").await;

    let substrate = Substrate::new(ResourceProviderKind::AgentHarborFsFskit);
    let now = SystemTime::now();
    let ct = Some(now - Duration::from_secs(600));
    substrate.insert(res("disk-b-oom", Some("b-oom"), ct));
    substrate.insert(res("disk-b-live", Some("b-live"), ct));

    // Inject the fault: the OOM-killed holder's last heartbeat was 48h ago; the
    // live holder keeps heartbeating (refresh its branch to "now").
    backdate_branch_heartbeat(db.pool(), "b-oom", 48 * 3600).await;
    store.ensure_branch("b-live").await.expect("live heartbeat");

    // Salvage window 24h (default): b-oom is past it, b-live is not.
    let reconciler = Reconciler::new(cfg());
    let report = reconciler
        .reconcile_once(db.pool(), &providers(&substrate), now)
        .await
        .expect("reconcile");

    // Invariant 2 — the reaper reclaimed exactly the abandoned branch's resource.
    assert_eq!(
        substrate.destroyed(),
        vec!["disk-b-oom".to_string()],
        "only the OOM-killed branch's resource is reaped"
    );
    // Confirm-before-terminal: the reaped intent is `terminated` only after the
    // confirming re-inventory saw it gone.
    let oom_intent = store.get(&oom).await.expect("get").expect("intent");
    assert_eq!(oom_intent.state, ResourceIntentState::Terminated);
    let pr = &report.providers[0];
    assert!(pr.reaped.iter().any(|r| r.intent_id == oom && r.confirmed_gone));

    // "Branch persists": reaping the resource does NOT delete the ownership root.
    assert!(
        store.branch_exists("b-oom").await.expect("branch_exists"),
        "the OOM-killed branch record must survive; only its resource is reclaimed"
    );

    // Invariant 3 — the live, still-heartbeating branch was adopted, never reaped.
    let live_intent = store.get(&live).await.expect("get").expect("intent");
    assert_eq!(live_intent.state, ResourceIntentState::Running);
    assert!(
        substrate.has_identity("disk-b-live"),
        "the live branch's resource must be untouched"
    );
    assert!(pr.adopted_intents.contains(&live));
}

// ===========================================================================
// Scenario 2 — Crash after substrate create but before R2 identity write-back
// ===========================================================================

/// **§3 row 6 — create crashes after the substrate created the resource but
/// before R2 write-back.** Crash proxy (mirrors the M1 ledger's own crash
/// test): on an **on-disk** DB, commit the intent (`creating`), have the
/// substrate create the resource (stamped with its R3 owning-branch tag), then
/// crash *before* `record_identity` by closing the DB. On reopen, the first
/// reconcile must **adopt** the resource by its R3 identity/tag into the pending
/// intent — never a blind second create, never a leak.
#[tokio::test]
async fn e2e_no_leak_on_crash_after_substrate_create() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("m7_crash.sqlite");
    let url = format!("sqlite:{}", path.display());

    let substrate = Substrate::new(ResourceProviderKind::AgentHarborFsFskit);
    // The substrate-assigned identity differs from the planned name, so the
    // ONLY way to re-associate it is the R3 owning-branch tag (adopt-by-tag).
    let real_identity = "disk-substrate-42";
    let now = SystemTime::now();

    let intent_id = {
        let db = Database::open(&url, &PoolConfig::default()).await.expect("open db (pre-crash)");
        let store = ResourceIntentStore::new(db.pool());
        store.ensure_branch("b-crash").await.expect("ensure branch");

        // R1: persist the intent BEFORE allocation.
        let intent = store
            .commit_intent(&ResourceIntentPlan {
                branch_id: "b-crash".to_string(),
                provider: LedgerProvider::AgentHarborFsFskit,
                resource_kind: "attachment".to_string(),
                planned_name: "plan-b-crash".to_string(),
                idempotency_token: "fake:b-crash".to_string(),
            })
            .await
            .expect("commit intent");
        assert_eq!(intent.state, ResourceIntentState::Creating);

        // The substrate create SUCCEEDS (the resource now exists, tagged with
        // its owning branch), but the process crashes before R2 write-back.
        substrate.insert(res(
            real_identity,
            Some("b-crash"),
            Some(now - Duration::from_secs(30)),
        ));

        // ---- crash injected here: close the DB before record_identity ----
        db.close().await;
        intent.id
    };

    // Reopen the DB (process restart). The substrate resource is still present.
    let db = Database::open(&url, &PoolConfig::default())
        .await
        .expect("reopen db (post-crash)");
    let store = ResourceIntentStore::new(db.pool());

    // The durable `creating` intent survived with NO identity (nothing to reap).
    let recovered = store.get(&intent_id).await.expect("get").expect("intent");
    assert_eq!(recovered.state, ResourceIntentState::Creating);
    assert!(recovered.resource_identity.is_none());

    let reconciler = Reconciler::new(cfg());
    let report = reconciler
        .reconcile_once(db.pool(), &providers(&substrate), now)
        .await
        .expect("reconcile adopts by R3 tag");

    // Invariant 2 — adopted by R3 tag: the intent now carries the substrate's
    // own identity and is `running`; no second create was issued; not leaked.
    let adopted = store.get(&intent_id).await.expect("get").expect("intent");
    assert_eq!(adopted.state, ResourceIntentState::Running);
    assert_eq!(adopted.resource_identity.as_deref(), Some(real_identity));
    assert!(
        substrate.created().is_empty(),
        "adoption must never issue a blind second provider create"
    );
    assert!(
        substrate.destroyed().is_empty(),
        "an adoptable resource must not be reaped as a leak"
    );
    assert!(
        substrate.has_identity(real_identity),
        "invariant 1 — inventory (R3) still discovers the resource"
    );
    assert!(report.providers[0].adopted_intents.contains(&intent_id));
}

// ===========================================================================
// Scenario 3 — Simulated reboot (compose the M4 re-establishment path)
// ===========================================================================

/// **§3 row 4 — host reboot.** In-memory handles are gone; durable branch data
/// on disk persists. Composing the M4 startup path: a branch whose durable data
/// is present is **re-established** (usable with no re-provisioning, intent
/// stays `running`), while a branch whose durable data is *gone* is **reaped**
/// (confirm-before-terminal) rather than half-re-established.
#[tokio::test]
async fn e2e_reboot_reestablishes_durable_branch_and_reaps_missing_data() {
    let db = Database::open_in_memory().await.expect("open db");
    let store = ResourceIntentStore::new(db.pool());
    let durable = seed_running_intent(&store, "b-durable", "disk-b-durable").await;
    let lost = seed_running_intent(&store, "b-lost", "disk-b-lost").await;

    let substrate = Substrate::new(ResourceProviderKind::AgentHarborFsFskit);
    // Before the reboot both handles are up and both have durable data.
    substrate.insert(res("disk-b-durable", Some("b-durable"), None));
    substrate.insert(res("disk-b-lost", Some("b-lost"), None));

    // Reboot: every ephemeral handle is wiped. b-durable keeps its durable data;
    // b-lost's durable data is gone (its backing store was on tmpfs, say).
    substrate.reboot();
    substrate.set_durable_only(&["b-durable"]);
    assert!(
        !substrate.has_identity("disk-b-durable"),
        "reboot wiped the handle"
    );

    let reconciler = Reconciler::new(cfg());
    let now = SystemTime::now();
    let report = reconciler
        .reestablish_once(db.pool(), &providers(&substrate), now)
        .await
        .expect("reestablish");
    let pr = &report.providers[0];

    // b-durable: re-established, still running, handle usable again.
    assert_eq!(substrate.reestablished(), vec!["b-durable".to_string()]);
    assert!(
        substrate.has_identity("disk-b-durable"),
        "handle re-mounted"
    );
    assert!(pr.reestablished.iter().any(|b| b.intent_id == durable));
    let d = store.get(&durable).await.expect("get").expect("intent");
    assert_eq!(d.state, ResourceIntentState::Running);

    // b-lost: reaped (data gone), never half-re-established; intent terminated.
    assert!(pr.reaped_missing_data.contains(&lost));
    let l = store.get(&lost).await.expect("get").expect("intent");
    assert_eq!(l.state, ResourceIntentState::Terminated);

    // A subsequent reconcile pass adopts (renews) the re-established branch
    // rather than reaping it — proof it is fully usable after the reboot, and no
    // leaked/undiscoverable resource remains.
    let r2 = reconciler
        .reconcile_once(db.pool(), &providers(&substrate), now)
        .await
        .expect("reconcile");
    assert!(r2.providers[0].adopted_intents.contains(&durable));
    assert!(substrate.destroyed().is_empty(), "nothing leaked to reap");
    let d = store.get(&durable).await.expect("get").expect("intent");
    assert_eq!(d.state, ResourceIntentState::Running);
}

// ===========================================================================
// Scenario 4 — Force teardown out of order (children before parents)
// ===========================================================================

/// **Force teardown out of order.** An operator forces teardown of an abandoned
/// branch's whole resource closure, handing the resources in the *wrong*
/// (parent-first) order. The provider must still destroy **children before
/// parents** (`teardown_rank` ascending) and be idempotent — and a co-resident
/// *live* branch's resource, not in the teardown set, must survive untouched.
#[tokio::test]
async fn e2e_force_teardown_destroys_children_before_parents_no_leak() {
    let substrate = Substrate::new(ResourceProviderKind::AgentHarborFsFskit);
    // The abandoned branch's closure: mount (child, rank 0) → attachment
    // (rank 1) → backing image (parent, rank 2). Plus a live branch's resource.
    let mount = DiscoveredResource {
        teardown_rank: 0,
        ..res("mount-b-old", Some("b-old"), None)
    };
    let attach = DiscoveredResource {
        teardown_rank: 1,
        ..res("attach-b-old", Some("b-old"), None)
    };
    let backing = DiscoveredResource {
        teardown_rank: 2,
        ..res("image-b-old", Some("b-old"), None)
    };
    let live = res("disk-b-live", Some("b-live"), None);
    substrate.insert(mount.clone());
    substrate.insert(attach.clone());
    substrate.insert(backing.clone());
    substrate.insert(live.clone());

    let provider = FakeProvider::new(substrate.clone());

    // Force teardown, handing the closure PARENT-FIRST (the wrong order).
    let outcomes = provider
        .destroy_all(&[backing.clone(), mount.clone(), attach.clone()])
        .await
        .expect("destroy_all");

    // Children before parents regardless of the caller's order.
    assert_eq!(
        substrate.destroyed(),
        vec![
            "mount-b-old".to_string(),
            "attach-b-old".to_string(),
            "image-b-old".to_string(),
        ],
        "teardown must be children-before-parents even when forced out of order"
    );
    assert_eq!(outcomes.len(), 3);
    assert!(outcomes.iter().all(|(_, o)| *o == DestroyOutcome::Destroyed));

    // Idempotent: re-forcing the (now-gone) closure is a safe no-op.
    let again = provider.destroy_all(&[mount, attach, backing]).await.expect("idempotent");
    assert!(again.iter().all(|(_, o)| *o == DestroyOutcome::AlreadyGone));

    // Invariant 3 — the co-resident LIVE branch's resource is untouched.
    assert!(
        substrate.has_identity("disk-b-live"),
        "a live branch's resource must survive a forced teardown of another branch"
    );
}

// ===========================================================================
// Scenario 5 — DB dropped / restored to an earlier point (PITR)
// ===========================================================================

/// **§3 row 7 — DB lost / restored to an earlier point (PITR).** After a
/// restore, live substrate resources have no matching intent in the (rewound)
/// ledger. The reconciler must be **quarantine-only**: a resource newer than
/// the restored horizon is NEVER auto-deleted on first sight, and while the
/// deployment runs under the restore marker it stays quarantined pending
/// operator approval — even across many scans. A resource newer than the
/// horizon is additionally protected by the age guard once the marker clears.
/// Meanwhile an intent that *survived* the restore is adopted, not deleted.
#[tokio::test]
async fn e2e_db_restore_quarantine_no_autodelete() {
    let db = Database::open_in_memory().await.expect("open db");
    let store = ResourceIntentStore::new(db.pool());

    // One intent SURVIVED the restore (its resource must be adopted, not touched).
    let survived = seed_running_intent(&store, "b-survived", "disk-b-survived").await;

    let substrate = Substrate::new(ResourceProviderKind::AgentHarborFsFskit);
    let now = SystemTime::now();
    substrate.insert(res(
        "disk-b-survived",
        Some("b-survived"),
        Some(now - Duration::from_secs(600)),
    ));
    // A live resource whose intent was LOST by the restore — and it is NEWER
    // than the restored horizon (created 5 min ago, horizon ~1h ago).
    substrate.insert(res(
        "disk-restored-new",
        Some("b-gone"),
        Some(now - Duration::from_secs(300)),
    ));

    // PITR runbook: bring the deployment up quarantine-only (restore marker set).
    let mut config = cfg();
    config.restore_in_progress = true;
    config.quarantine = QuarantineConfig {
        min_scans: 2,
        min_age: Duration::from_secs(3600),
    };
    let reconciler = Reconciler::new(config);

    // Run MANY scans under the restore marker: the restore-orphan is NEVER
    // auto-deleted, only held for operator approval; the survived intent is
    // adopted every pass.
    for pass in 0..4 {
        let report = reconciler
            .reconcile_once(db.pool(), &providers(&substrate), now)
            .await
            .unwrap_or_else(|e| panic!("reconcile pass {pass}: {e}"));
        let pr = &report.providers[0];
        assert!(
            substrate.destroyed().is_empty(),
            "PITR restore-orphan must NEVER be auto-deleted (pass {pass})"
        );
        assert!(
            pr.held.iter().any(|h| h.identity == "disk-restored-new"),
            "the restore-orphan is quarantined every pass (pass {pass})"
        );
        assert!(
            pr.alerted.is_empty(),
            "no destruction path is entered while quarantine-only (pass {pass})"
        );
        // Invariant 3 — the survived intent is adopted, never quarantined/reaped.
        assert!(
            pr.adopted_intents.contains(&survived),
            "survived intent adopted (pass {pass})"
        );
    }

    // Invariant 1 — the orphan is discoverable and durably tracked (>= 2 scans)
    // yet NOT deleted: it awaits operator approval.
    let qstore = QuarantineStore::new(db.pool());
    let rec = qstore
        .get("agentharborfs-fskit", "disk-restored-new")
        .await
        .expect("quarantine get")
        .expect("orphan is durably quarantined");
    assert!(
        rec.scan_count >= 2,
        "tracked across scans, scan_count={}",
        rec.scan_count
    );
    assert!(
        rec.deleted_at.is_none(),
        "never marked deleted under the restore marker"
    );
    assert!(
        rec.alerted_at.is_none(),
        "no operator alert emitted while quarantine-only"
    );

    // The survived intent's resource is still present and running.
    assert!(substrate.has_identity("disk-b-survived"));
    let s = store.get(&survived).await.expect("get").expect("intent");
    assert_eq!(s.state, ResourceIntentState::Running);

    // "Operator approval" = clearing the restore marker. Even then, a resource
    // NEWER than the restored horizon is STILL protected by the age guard — it
    // is never auto-deleted just because the marker cleared.
    let mut approved = cfg();
    approved.restore_in_progress = false;
    approved.quarantine = QuarantineConfig {
        min_scans: 2,
        min_age: Duration::from_secs(3600),
    };
    let reconciler = Reconciler::new(approved);
    for pass in 0..2 {
        let report = reconciler
            .reconcile_once(db.pool(), &providers(&substrate), now)
            .await
            .unwrap_or_else(|e| panic!("post-approval pass {pass}: {e}"));
        assert!(
            substrate.destroyed().is_empty(),
            "a restore-orphan newer than the horizon stays protected by the age guard (pass {pass})"
        );
        assert!(
            report.providers[0].held.iter().any(|h| h.identity == "disk-restored-new"),
            "still held under age (pass {pass})"
        );
    }
    // And the survived branch remains untouched throughout.
    assert!(substrate.has_identity("disk-b-survived"));
}
