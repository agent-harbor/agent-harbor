// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M5 verification tests for the cleanup engine.
//!
//! Pure-function unit tests plus the four milestone verifications. The e2e
//! notification tests drive the **real** `ah-notification-routing` backend
//! (a real `NotificationStore` + `BasicNotificationRouter` + `WebUiInboxSink`),
//! composed with a fake `ResourceProvider` for the substrate side — mirroring
//! the M3/M4 "fake substrate, real ledger" pattern.

use super::*;

use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ah_fs_snapshots_traits::Result as ProviderResult;
use ah_notification_routing::model::{
    DeliveryState, NotificationRecipient, NotificationState, ResponsePayload,
};
use ah_notification_routing::store::{ListNotificationsFilters, NotificationStore};
use ah_notification_routing::{
    BasicNotificationRouter, SinkRegistry, WebUiInboxSink, record_level_triggered_response,
};

use crate::reconciler::{IntentView, ReconcileConfig};
use crate::resource_provider::{
    DestroyOutcome, DiscoveredResource, OwnerTags, ProviderHealth, ResourceHandle, ResourcePlan,
    ResourceProvider, ResourceProviderKind,
};

// ---------------------------------------------------------------------------
// Fakes
// ---------------------------------------------------------------------------

/// A fake provider whose inventory is an in-memory list; `destroy` records the
/// call order and removes the resource (so a confirming re-inventory sees it
/// gone). One provider per [`ResourceProviderKind`].
#[derive(Clone)]
struct FakeProvider {
    kind: ResourceProviderKind,
    inventory: Arc<Mutex<Vec<DiscoveredResource>>>,
    destroyed: Arc<Mutex<Vec<String>>>,
    destroy_all_calls: Arc<Mutex<Vec<Vec<String>>>>,
}

impl FakeProvider {
    fn new(kind: ResourceProviderKind, inv: Vec<DiscoveredResource>) -> Self {
        Self {
            kind,
            inventory: Arc::new(Mutex::new(inv)),
            destroyed: Arc::new(Mutex::new(Vec::new())),
            destroy_all_calls: Arc::new(Mutex::new(Vec::new())),
        }
    }
    fn destroyed(&self) -> Vec<String> {
        self.destroyed.lock().unwrap().clone()
    }
    fn destroy_all_calls(&self) -> Vec<Vec<String>> {
        self.destroy_all_calls.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl ResourceProvider for FakeProvider {
    fn kind(&self) -> ResourceProviderKind {
        self.kind
    }
    fn plan(&self, branch_id: &str) -> ResourcePlan {
        ResourcePlan {
            branch_id: branch_id.to_string(),
            kind: self.kind,
            resource_kind: "attachment".to_string(),
            planned_name: format!("fake-{branch_id}"),
            idempotency_token: format!("fake:{branch_id}"),
        }
    }
    async fn create(
        &self,
        plan: &ResourcePlan,
        owner: &OwnerTags,
    ) -> ProviderResult<ResourceHandle> {
        Ok(ResourceHandle {
            kind: self.kind,
            resource_kind: plan.resource_kind.clone(),
            identity: plan.planned_name.clone(),
            token: plan.idempotency_token.clone(),
            owning_branch_id: owner.branch_id.clone(),
            deployment_id: owner.deployment_id.clone(),
        })
    }
    async fn inventory(&self, _deployment_id: &str) -> ProviderResult<Vec<DiscoveredResource>> {
        Ok(self.inventory.lock().unwrap().clone())
    }
    async fn destroy(&self, target: &DiscoveredResource) -> ProviderResult<DestroyOutcome> {
        self.destroyed.lock().unwrap().push(target.identity.clone());
        let mut inv = self.inventory.lock().unwrap();
        let before = inv.len();
        inv.retain(|r| r.identity != target.identity);
        Ok(if inv.len() < before {
            DestroyOutcome::Destroyed
        } else {
            DestroyOutcome::AlreadyGone
        })
    }
    async fn destroy_all(
        &self,
        resources: &[DiscoveredResource],
    ) -> ProviderResult<Vec<(String, DestroyOutcome)>> {
        self.destroy_all_calls
            .lock()
            .unwrap()
            .push(resources.iter().map(|resource| resource.identity.clone()).collect());
        let mut ordered = resources.to_vec();
        ordered.sort_by_key(|resource| resource.teardown_rank);
        let mut outcomes = Vec::with_capacity(ordered.len());
        for resource in ordered {
            let outcome = self.destroy(&resource).await?;
            outcomes.push((resource.identity, outcome));
        }
        Ok(outcomes)
    }
    async fn health(&self) -> ProviderHealth {
        ProviderHealth::Ok
    }
}

fn write_cleanup_test_log(name: &str, details: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join("ah-fs-snapshots-cleanup-tests");
    std::fs::create_dir_all(&dir).expect("create cleanup test log directory");
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock after UNIX_EPOCH")
        .as_nanos();
    let path = dir.join(format!("{name}-{}-{unique}.log", std::process::id()));
    std::fs::write(&path, details).expect("write cleanup test log");
    path
}

fn mk_res(
    kind: ResourceProviderKind,
    resource_kind: &str,
    identity: &str,
    branch: Option<&str>,
    rank: u8,
    creation_time: Option<SystemTime>,
) -> DiscoveredResource {
    DiscoveredResource {
        kind,
        resource_kind: resource_kind.to_string(),
        identity: identity.to_string(),
        owning_branch_id: branch.map(str::to_string),
        deployment_id: Some("dep".to_string()),
        lease_id: None,
        lease_expires_at: None,
        creation_time,
        teardown_rank: rank,
    }
}

fn with_zfs_lease(
    mut resource: DiscoveredResource,
    lease_id: &str,
    lease_expires_epoch: u64,
) -> DiscoveredResource {
    resource.lease_id = Some(lease_id.to_string());
    resource.lease_expires_at = Some(UNIX_EPOCH + Duration::from_secs(lease_expires_epoch));
    resource
}

fn candidate(
    kind: ResourceProviderKind,
    identity: &str,
    rank: u8,
    reason: CleanupReason,
) -> CleanupCandidate {
    let res = mk_res(kind, "attachment", identity, Some("branch-x"), rank, None);
    CleanupCandidate {
        provider: kind,
        resource_kind: "attachment".to_string(),
        owning_branch: Some("branch-x".to_string()),
        identity: identity.to_string(),
        age: Duration::from_secs(100),
        size_bytes: None,
        reason,
        resource: res,
    }
}

async fn fresh_router() -> (
    BasicNotificationRouter,
    Arc<NotificationStore>,
    tempfile::TempDir,
) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let url = format!("sqlite:{}", tmp.path().join("nr.sqlite").display());
    let store = Arc::new(NotificationStore::open_at_url(&url).await.expect("open store"));
    store.run_migrations().await.expect("migrate");
    let registry = SinkRegistry::new();
    registry.register(Arc::new(WebUiInboxSink::new(store.clone())));
    let router =
        BasicNotificationRouter::new(store.clone(), registry, DEFAULT_LOCAL_TENANT.to_string());
    (router, store, tmp)
}

fn recipient() -> NotificationRecipient {
    NotificationRecipient::User("user-1".to_string())
}

/// Count how many notification rows carry the cleanup correlation id (any state).
async fn count_cleanup_rows(store: &NotificationStore, scope: &str) -> usize {
    let cid = cleanup_correlation_id(scope);
    let rows = store
        .list_notifications(
            DEFAULT_LOCAL_TENANT,
            &recipient(),
            &ListNotificationsFilters::default(),
        )
        .await
        .expect("list");
    rows.iter()
        .filter(|n| n.correlation_id.as_deref() == Some(cid.as_str()))
        .count()
}

// ---------------------------------------------------------------------------
// Pure unit tests
// ---------------------------------------------------------------------------

#[test]
fn decide_level_triggered_covers_the_four_transitions() {
    use LevelTriggeredAction::*;
    assert_eq!(decide_level_triggered(false, false), NoChange);
    assert_eq!(decide_level_triggered(true, false), Create);
    assert_eq!(decide_level_triggered(true, true), UpdateInPlace);
    assert_eq!(decide_level_triggered(false, true), Retract);
}

#[test]
fn compute_candidates_classifies_abandoned_reclaimable_and_quarantined() {
    let now = SystemTime::now();
    let hour = Duration::from_secs(3600);
    let cfg = CleanupConfig {
        reconcile: ReconcileConfig {
            salvage_window: Duration::from_secs(24 * 3600),
            ..ReconcileConfig::new("dep")
        },
        abandonment_threshold: Duration::from_secs(7 * 3600),
    };

    // A reclaimable-leak resource: matched to an intent whose owner is gone
    // WAY past the salvage window.
    let leak = mk_res(
        ResourceProviderKind::AgentHarborFsFuse,
        "clone",
        "pool/leak",
        Some("b-leak"),
        0,
        Some(now),
    );
    let leak_intent = IntentView {
        intent_id: "i-leak".into(),
        branch_id: "b-leak".into(),
        identity: Some("pool/leak".into()),
        planned_name: "pool/leak".into(),
        token: "t-leak".into(),
        has_identity: true,
        owner_last_seen: now - 48 * hour, // past 24h salvage
        desired_terminated: false,
    };

    // An abandoned-branch resource: owner idle 10h (> 7h abandonment) but < 24h salvage.
    let aband = mk_res(
        ResourceProviderKind::AgentHarborFsFuse,
        "clone",
        "pool/aband",
        Some("b-aband"),
        0,
        Some(now),
    );
    let aband_intent = IntentView {
        intent_id: "i-aband".into(),
        branch_id: "b-aband".into(),
        identity: Some("pool/aband".into()),
        planned_name: "pool/aband".into(),
        token: "t-aband".into(),
        has_identity: true,
        owner_last_seen: now - 10 * hour,
        desired_terminated: false,
    };

    // A live, recent branch: owner idle only 1h — NOT a candidate.
    let live = mk_res(
        ResourceProviderKind::AgentHarborFsFuse,
        "clone",
        "pool/live",
        Some("b-live"),
        0,
        Some(now),
    );
    let live_intent = IntentView {
        intent_id: "i-live".into(),
        branch_id: "b-live".into(),
        identity: Some("pool/live".into()),
        planned_name: "pool/live".into(),
        token: "t-live".into(),
        has_identity: true,
        owner_last_seen: now - hour,
        desired_terminated: false,
    };

    // A quarantined orphan: no intent, created 2h ago (> 1h age guard), seen in 2 scans.
    let orphan = mk_res(
        ResourceProviderKind::AgentHarborFsFuse,
        "snapshot",
        "pool/orphan",
        None,
        1,
        Some(now - 2 * hour),
    );

    let inputs = vec![CandidateProviderInput {
        kind: ResourceProviderKind::AgentHarborFsFuse,
        discovered: vec![leak.clone(), aband.clone(), live.clone(), orphan.clone()],
        intents: vec![leak_intent, aband_intent, live_intent],
        scan_counts: [("pool/orphan".to_string(), 2u32)].into_iter().collect(),
        markers: Default::default(),
    }];

    let cands = compute_cleanup_candidates(&inputs, &cfg, now);
    let by_id: std::collections::HashMap<String, CleanupReason> =
        cands.iter().map(|c| (c.identity.clone(), c.reason)).collect();

    assert_eq!(
        by_id.get("pool/leak"),
        Some(&CleanupReason::ReclaimableLeak)
    );
    assert_eq!(
        by_id.get("pool/aband"),
        Some(&CleanupReason::AbandonedBranch)
    );
    assert_eq!(
        by_id.get("pool/orphan"),
        Some(&CleanupReason::QuarantinedOrphan)
    );
    assert!(
        !by_id.contains_key("pool/live"),
        "recent live branch must not be a candidate"
    );
    assert_eq!(cands.len(), 3);
}

#[test]
fn compute_candidates_never_surfaces_zfs_for_individual_cleanup() {
    let now = SystemTime::now();
    let log = write_cleanup_test_log(
        "compute-candidates-never-surfaces-zfs",
        "ZFS candidates must remain on closure-authorized cleanup paths.\n",
    );
    let matched = mk_res(
        ResourceProviderKind::Zfs,
        "clone",
        "pool/work",
        Some("stale-branch"),
        0,
        Some(now - Duration::from_secs(48 * 3600)),
    );
    let orphan = mk_res(
        ResourceProviderKind::Zfs,
        "snapshot",
        "pool/work@owned-but-intentless",
        Some("orphan-branch"),
        1,
        Some(now - Duration::from_secs(48 * 3600)),
    );
    let inputs = vec![CandidateProviderInput {
        kind: ResourceProviderKind::Zfs,
        discovered: vec![matched, orphan],
        intents: vec![IntentView {
            intent_id: "stale-intent".to_string(),
            branch_id: "stale-branch".to_string(),
            identity: Some("pool/work".to_string()),
            planned_name: "pool/work".to_string(),
            token: "stale-token".to_string(),
            has_identity: true,
            owner_last_seen: now - Duration::from_secs(48 * 3600),
            desired_terminated: false,
        }],
        scan_counts: [("pool/work@owned-but-intentless".to_string(), 10)].into_iter().collect(),
        markers: Default::default(),
    }];

    let candidates = compute_cleanup_candidates(&inputs, &CleanupConfig::new("dep"), now);

    assert!(
        candidates.is_empty(),
        "matched and unknown ZFS resources require an exact closure-validating path; log={}",
        log.display()
    );
}

#[test]
fn compute_candidates_respects_quarantine_age_guard_and_markers() {
    let now = SystemTime::now();
    let cfg = CleanupConfig::new("dep");
    // Under-age orphan (created 5 min ago; age guard 1h) → not a candidate.
    let young = mk_res(
        ResourceProviderKind::AgentHarborFsFuse,
        "snapshot",
        "pool/young",
        None,
        1,
        Some(now - Duration::from_secs(300)),
    );
    // Old orphan but a restore marker is set → held, not surfaced.
    let marked = mk_res(
        ResourceProviderKind::AgentHarborFsFuse,
        "snapshot",
        "pool/marked",
        None,
        1,
        Some(now - Duration::from_secs(7200)),
    );
    let inputs = vec![CandidateProviderInput {
        kind: ResourceProviderKind::AgentHarborFsFuse,
        discovered: vec![young, marked],
        intents: vec![],
        scan_counts: [
            ("pool/young".to_string(), 3u32),
            ("pool/marked".to_string(), 3u32),
        ]
        .into_iter()
        .collect(),
        markers: ["pool/marked".to_string()].into_iter().collect(),
    }];
    let cands = compute_cleanup_candidates(&inputs, &cfg, now);
    assert!(
        cands.is_empty(),
        "under-age and marked orphans must not surface: {cands:?}"
    );
}

#[test]
fn select_candidates_orders_children_before_parents_and_filters() {
    let parent = candidate(
        ResourceProviderKind::Zfs,
        "pool/snap",
        1,
        CleanupReason::ReclaimableLeak,
    );
    let child = candidate(
        ResourceProviderKind::Zfs,
        "pool/clone",
        0,
        CleanupReason::ReclaimableLeak,
    );
    let other = candidate(
        ResourceProviderKind::Zfs,
        "pool/other",
        0,
        CleanupReason::AbandonedBranch,
    );
    let all = vec![parent.clone(), child.clone(), other.clone()];

    // Select only the parent+child (by item id), unordered input.
    let sel = CleanupSelection {
        select_all: false,
        selected_item_ids: vec![parent.item_id(), child.item_id()],
    };
    let subset = select_candidates(&all, &sel);
    assert_eq!(subset.len(), 2);
    // Child (rank 0) must come before parent (rank 1).
    assert_eq!(subset[0].identity, "pool/clone");
    assert_eq!(subset[1].identity, "pool/snap");
    // `other` was not selected.
    assert!(subset.iter().all(|c| c.identity != "pool/other"));
}

#[test]
fn select_all_selects_every_candidate() {
    let a = candidate(
        ResourceProviderKind::Zfs,
        "a",
        0,
        CleanupReason::ReclaimableLeak,
    );
    let b = candidate(
        ResourceProviderKind::Zfs,
        "b",
        1,
        CleanupReason::ReclaimableLeak,
    );
    let sel = CleanupSelection {
        select_all: true,
        selected_item_ids: vec![],
    };
    let subset = select_candidates(&[a, b], &sel);
    assert_eq!(subset.len(), 2);
}

#[test]
fn parse_cleanup_selection_is_tolerant() {
    let v = serde_json::json!({"action": "cleanup_selected", "selected_item_ids": ["zfs:a"]});
    let sel = parse_cleanup_selection(&v);
    assert!(!sel.select_all);
    assert_eq!(sel.selected_item_ids, vec!["zfs:a".to_string()]);

    let v2 = serde_json::json!({"action": "cleanup_selected", "select_all": true});
    let sel2 = parse_cleanup_selection(&v2);
    assert!(sel2.select_all);
    assert!(sel2.selected_item_ids.is_empty());
}

#[test]
fn remaining_after_cleanup_drops_acted() {
    let a = candidate(
        ResourceProviderKind::Zfs,
        "a",
        0,
        CleanupReason::ReclaimableLeak,
    );
    let b = candidate(
        ResourceProviderKind::Zfs,
        "b",
        0,
        CleanupReason::ReclaimableLeak,
    );
    let remaining = remaining_after_cleanup(&[a.clone(), b.clone()], std::slice::from_ref(&a));
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].identity, "b");
}

#[test]
fn decide_gc_disposition_enforces_age_guard() {
    let now = SystemTime::now();
    let min_age = Duration::from_secs(3600);
    // Old enough → Delete.
    assert_eq!(
        decide_gc_disposition(Some(now - Duration::from_secs(7200)), now, min_age),
        GcDisposition::Delete
    );
    // Too new → protected.
    assert!(matches!(
        decide_gc_disposition(Some(now - Duration::from_secs(60)), now, min_age),
        GcDisposition::ProtectedTooNew { .. }
    ));
    // Unknown creation time → protected.
    assert_eq!(
        decide_gc_disposition(None, now, min_age),
        GcDisposition::ProtectedUnknownAge
    );
}

#[test]
fn classify_branch_activity_flags_abandoned_past_threshold() {
    let now = SystemTime::now();
    let threshold = Duration::from_secs(7 * 24 * 3600);
    // Active: seen 1h ago.
    assert_eq!(
        classify_branch_activity(now - Duration::from_secs(3600), now, threshold),
        BranchActivity::Active
    );
    // Abandoned: seen 10 days ago.
    assert_eq!(
        classify_branch_activity(now - Duration::from_secs(10 * 24 * 3600), now, threshold),
        BranchActivity::Abandoned
    );
    // The listing carries age + idle.
    let listing = branch_listing(
        "b",
        now - Duration::from_secs(30 * 24 * 3600),
        now - Duration::from_secs(10 * 24 * 3600),
        now,
        threshold,
    );
    assert_eq!(listing.activity, BranchActivity::Abandoned);
    assert!(listing.age > listing.idle);
}

/// The reaper produces the cleanup-candidate set from the LIVE ledger +
/// providers: an AH-owned orphan (no intent) that has been observed across the
/// quarantine scan threshold and is past the age guard surfaces as a
/// `QuarantinedOrphan` candidate. Exercises the ledger-backed gathering
/// (inventory + read-only scan-count read + pure classification).
#[tokio::test]
async fn collect_cleanup_candidates_surfaces_quarantined_orphan_from_ledger() {
    use ah_local_db::Database;
    use ah_local_db::quarantine::{ObservedUnknown, QuarantineStore};

    let db = Database::open_in_memory().await.expect("open db");
    let now = SystemTime::now();

    // An AH-owned orphan created 2h ago (past the 1h age guard), no intent.
    let orphan = mk_res(
        ResourceProviderKind::AgentHarborFsFuse,
        "snapshot",
        "pool@orphan",
        None,
        1,
        Some(now - Duration::from_secs(7200)),
    );
    let provider = FakeProvider::new(
        ResourceProviderKind::AgentHarborFsFuse,
        vec![orphan.clone()],
    );
    let providers: Vec<Box<dyn ResourceProvider>> = vec![Box::new(provider)];

    // Record it as seen across two DISTINCT scans so scan_count reaches 2.
    let qstore = QuarantineStore::new(db.pool());
    let obs = ObservedUnknown {
        orchestrator: ResourceProviderKind::AgentHarborFsFuse.as_tag().to_string(),
        vm_id: "pool@orphan".to_string(),
        owner: "dep".to_string(),
        lease_id: None,
        cloud_resource_uri: None,
        session_group_id: None,
    };
    qstore.record_seen(&obs, "scan-1").await.expect("seen 1");
    qstore.record_seen(&obs, "scan-2").await.expect("seen 2");

    let cfg = CleanupConfig::new("dep");
    let cands = collect_cleanup_candidates(db.pool(), &providers, &cfg, now)
        .await
        .expect("collect");
    assert_eq!(cands.len(), 1, "one candidate surfaced: {cands:?}");
    assert_eq!(cands[0].identity, "pool@orphan");
    assert_eq!(cands[0].reason, CleanupReason::QuarantinedOrphan);

    // Before the scan threshold (only one scan) the same orphan must NOT surface.
    let db2 = Database::open_in_memory().await.expect("open db2");
    let q2 = QuarantineStore::new(db2.pool());
    q2.record_seen(&obs, "scan-1").await.expect("seen once");
    let provider2 = FakeProvider::new(ResourceProviderKind::AgentHarborFsFuse, vec![orphan]);
    let providers2: Vec<Box<dyn ResourceProvider>> = vec![Box::new(provider2)];
    let cands2 = collect_cleanup_candidates(db2.pool(), &providers2, &cfg, now)
        .await
        .expect("collect2");
    assert!(
        cands2.is_empty(),
        "not surfaced before the scan threshold: {cands2:?}"
    );
}

// ---------------------------------------------------------------------------
// M5 verification: level-triggered inbox item
// ---------------------------------------------------------------------------

/// A cleanup candidate appears as ONE inbox item keyed by `correlation_id`,
/// updates IN PLACE across passes (not duplicated), and auto-retracts when the
/// resource is gone.
#[tokio::test]
async fn e2e_cleanup_candidate_surfaces_as_level_triggered_inbox_item() {
    let (router, store, _tmp) = fresh_router().await;
    let scope = "local";

    // Pass 1: one candidate → CREATE a fresh level-triggered item.
    let c1 = candidate(
        ResourceProviderKind::AgentHarborFsFskit,
        "img-1",
        0,
        CleanupReason::ReclaimableLeak,
    );
    let action =
        publish_cleanup_level_triggered(&router, recipient(), scope, std::slice::from_ref(&c1))
            .await
            .expect("pass1");
    assert_eq!(action, LevelTriggeredAction::Create);

    let live = store
        .find_live_by_correlation(DEFAULT_LOCAL_TENANT, &cleanup_correlation_id(scope))
        .await
        .expect("find")
        .expect("live item exists");
    let item_id = live.id;
    assert_eq!(
        count_cleanup_rows(&store, scope).await,
        1,
        "exactly one row after create"
    );
    let deliveries_after_create = store.list_deliveries(item_id).await.expect("deliveries");
    assert_eq!(deliveries_after_create.len(), 1, "one delivery created");
    // extras mirror one candidate.
    assert_eq!(live.payload.extras["count"], serde_json::json!(1));

    // Pass 2: the condition changed — now TWO candidates. UPDATE IN PLACE.
    let c2 = candidate(
        ResourceProviderKind::AgentHarborFsFskit,
        "img-2",
        0,
        CleanupReason::QuarantinedOrphan,
    );
    let action =
        publish_cleanup_level_triggered(&router, recipient(), scope, &[c1.clone(), c2.clone()])
            .await
            .expect("pass2");
    assert_eq!(action, LevelTriggeredAction::UpdateInPlace);

    // STILL exactly one row (updated in place, not duplicated) with the SAME id.
    assert_eq!(
        count_cleanup_rows(&store, scope).await,
        1,
        "no per-pass spam"
    );
    let live2 = store
        .find_live_by_correlation(DEFAULT_LOCAL_TENANT, &cleanup_correlation_id(scope))
        .await
        .expect("find")
        .expect("still live");
    assert_eq!(live2.id, item_id, "same item id — updated in place");
    assert_eq!(
        live2.payload.extras["count"],
        serde_json::json!(2),
        "extras mirror current condition"
    );
    // No new delivery was created (no re-alert).
    let deliveries_after_update = store.list_deliveries(item_id).await.expect("deliveries");
    assert_eq!(
        deliveries_after_update.len(),
        1,
        "update-in-place adds no delivery"
    );

    // Pass 3: the condition CLEARS — auto-retract.
    let action = publish_cleanup_level_triggered(&router, recipient(), scope, &[])
        .await
        .expect("pass3");
    assert_eq!(action, LevelTriggeredAction::Retract);
    let cleared = store
        .find_live_by_correlation(DEFAULT_LOCAL_TENANT, &cleanup_correlation_id(scope))
        .await
        .expect("find");
    assert!(
        cleared.is_none(),
        "auto-retracted: no live item after the set empties"
    );
    let retracted = store
        .get_notification(DEFAULT_LOCAL_TENANT, item_id)
        .await
        .expect("get")
        .unwrap();
    assert_eq!(retracted.state, NotificationState::Retracted);

    // Pass 4: empty set with no live item → NoChange (idempotent, no re-retract).
    let action = publish_cleanup_level_triggered(&router, recipient(), scope, &[])
        .await
        .expect("pass4");
    assert_eq!(action, LevelTriggeredAction::NoChange);
}

// ---------------------------------------------------------------------------
// M5 verification: multi-select cleanup on the selected subset
// ---------------------------------------------------------------------------

/// Selecting a subset + "Clean up selected" reaps EXACTLY those resources; the
/// item persists mirroring the remainder (does not terminally complete).
#[tokio::test]
async fn e2e_inbox_multiselect_cleanup_executes_on_selected_subset() {
    let (router, store, _tmp) = fresh_router().await;
    let scope = "local";

    // Three candidates across a generic provider: a child (rank 0) + its
    // parent (rank 1) for branch A, and an unrelated resource for branch B.
    let clone_a = mk_res(
        ResourceProviderKind::AgentHarborFsFuse,
        "clone",
        "pool/a-clone",
        Some("A"),
        0,
        None,
    );
    let snap_a = mk_res(
        ResourceProviderKind::AgentHarborFsFuse,
        "snapshot",
        "pool/a@snap",
        Some("A"),
        1,
        None,
    );
    let orphan_b = mk_res(
        ResourceProviderKind::AgentHarborFsFuse,
        "snapshot",
        "pool/b@snap",
        Some("B"),
        1,
        None,
    );
    let provider = FakeProvider::new(
        ResourceProviderKind::AgentHarborFsFuse,
        vec![clone_a.clone(), snap_a.clone(), orphan_b.clone()],
    );
    let providers: Vec<Box<dyn ResourceProvider>> = vec![Box::new(provider.clone())];

    let cand = |res: &DiscoveredResource, reason| CleanupCandidate {
        provider: res.kind,
        resource_kind: res.resource_kind.clone(),
        owning_branch: res.owning_branch_id.clone(),
        identity: res.identity.clone(),
        age: Duration::from_secs(100),
        size_bytes: None,
        reason,
        resource: res.clone(),
    };
    let candidates = vec![
        cand(&clone_a, CleanupReason::ReclaimableLeak),
        cand(&snap_a, CleanupReason::ReclaimableLeak),
        cand(&orphan_b, CleanupReason::QuarantinedOrphan),
    ];

    // Publish the level-triggered item (all three).
    let action = publish_cleanup_level_triggered(&router, recipient(), scope, &candidates)
        .await
        .expect("publish");
    assert_eq!(action, LevelTriggeredAction::Create);
    let item = store
        .find_live_by_correlation(DEFAULT_LOCAL_TENANT, &cleanup_correlation_id(scope))
        .await
        .unwrap()
        .unwrap();

    // The user selects branch A's two resources and clicks "Clean up selected".
    let response = ResponsePayload::Structured {
        value: serde_json::json!({
            "action": "cleanup_selected",
            "selected_item_ids": [candidates[0].item_id(), candidates[1].item_id()],
        }),
    };
    let sel_value = match &response {
        ResponsePayload::Structured { value } => value.clone(),
        _ => unreachable!(),
    };
    let selection = parse_cleanup_selection(&sel_value);
    let subset = select_candidates(&candidates, &selection);

    // Runs cleanup on the chosen subset only, children before parents.
    let executed = run_cleanup_on_candidates(&subset, &providers).await.expect("cleanup");
    let destroyed_order = provider.destroyed();
    assert_eq!(
        destroyed_order,
        vec!["pool/a-clone".to_string(), "pool/a@snap".to_string()],
        "exactly the selected subset, child (clone) before parent (snapshot)"
    );
    assert_eq!(executed.len(), 2);
    assert!(executed.iter().all(|e| e.outcome == DestroyOutcome::Destroyed));
    // The orphan (branch B) was NOT touched — still in inventory.
    let remaining_inv = provider.inventory("dep").await.expect("inv");
    assert_eq!(remaining_inv.len(), 1);
    assert_eq!(remaining_inv[0].identity, "pool/b@snap");

    // The item PERSISTS mirroring the remaining candidate (not terminally
    // completed): republish the level-triggered item with the remainder.
    let remaining = remaining_after_cleanup(&candidates, &subset);
    assert_eq!(remaining.len(), 1);
    let action = publish_cleanup_level_triggered(&router, recipient(), scope, &remaining)
        .await
        .expect("republish");
    assert_eq!(action, LevelTriggeredAction::UpdateInPlace);

    let live = store
        .find_live_by_correlation(DEFAULT_LOCAL_TENANT, &cleanup_correlation_id(scope))
        .await
        .unwrap()
        .expect("item still live — mirrors the remainder, not completed");
    assert_eq!(live.id, item.id, "same persisting item");
    assert_ne!(
        live.state,
        NotificationState::Completed,
        "does not terminally complete"
    );
    assert_eq!(
        live.payload.extras["count"],
        serde_json::json!(1),
        "mirrors the one remaining candidate"
    );
    assert_eq!(
        live.payload.extras["items"][0]["identity"],
        serde_json::json!("pool/b@snap")
    );
}

#[tokio::test]
async fn inbox_cleanup_rejects_zfs_before_any_mutation() {
    let log = write_cleanup_test_log(
        "inbox-cleanup-rejects-zfs",
        "A mixed candidate list must fail before the first generic resource is destroyed.\n",
    );
    let generic = candidate(
        ResourceProviderKind::AgentHarborFsFuse,
        "generic-first",
        0,
        CleanupReason::ReclaimableLeak,
    );
    let zfs = candidate(
        ResourceProviderKind::Zfs,
        "pool/work",
        1,
        CleanupReason::ReclaimableLeak,
    );
    let generic_provider = FakeProvider::new(
        ResourceProviderKind::AgentHarborFsFuse,
        vec![generic.resource.clone()],
    );
    let zfs_provider = FakeProvider::new(ResourceProviderKind::Zfs, vec![zfs.resource.clone()]);
    let providers: Vec<Box<dyn ResourceProvider>> = vec![
        Box::new(generic_provider.clone()),
        Box::new(zfs_provider.clone()),
    ];

    let error = run_cleanup_on_candidates(&[generic, zfs], &providers)
        .await
        .expect_err("individually selectable ZFS cleanup must be rejected");

    assert!(
        error.to_string().contains("exact closure cleanup"),
        "unexpected rejection: {error}; log={}",
        log.display()
    );
    assert!(
        generic_provider.destroyed().is_empty() && zfs_provider.destroyed().is_empty(),
        "preflight failure must occur before any mutation; log={}",
        log.display()
    );
}

// ---------------------------------------------------------------------------
// M5 verification: ah branch rm reaps the full resource closure
// ---------------------------------------------------------------------------

/// `ah branch rm` removes every resource associated with the branch across
/// providers, children before parents (observed destruction order).
#[tokio::test]
async fn e2e_branch_rm_reaps_full_resource_closure() {
    // Branch "feat-1" owns resources across TWO providers:
    //   * FSKit: a mount (rank 0), its attachment (rank 1), its backing image (rank 2)
    //   * ZFS:   a clone (rank 0), its snapshot (rank 1)
    // Plus resources of an UNRELATED branch that must be untouched.
    let fskit = FakeProvider::new(
        ResourceProviderKind::AgentHarborFsFskit,
        vec![
            mk_res(
                ResourceProviderKind::AgentHarborFsFskit,
                "backing",
                "img-feat1",
                Some("feat-1"),
                2,
                None,
            ),
            mk_res(
                ResourceProviderKind::AgentHarborFsFskit,
                "mount",
                "mnt-feat1",
                Some("feat-1"),
                0,
                None,
            ),
            mk_res(
                ResourceProviderKind::AgentHarborFsFskit,
                "attachment",
                "att-feat1",
                Some("feat-1"),
                1,
                None,
            ),
            mk_res(
                ResourceProviderKind::AgentHarborFsFskit,
                "mount",
                "mnt-other",
                Some("other"),
                0,
                None,
            ),
        ],
    );
    let zfs = FakeProvider::new(
        ResourceProviderKind::Zfs,
        vec![
            with_zfs_lease(
                mk_res(
                    ResourceProviderKind::Zfs,
                    "snapshot",
                    "pool@feat1",
                    Some("feat-1"),
                    1,
                    None,
                ),
                "lease-feat1",
                2_000_000_000,
            ),
            with_zfs_lease(
                mk_res(
                    ResourceProviderKind::Zfs,
                    "clone",
                    "pool/feat1",
                    Some("feat-1"),
                    0,
                    None,
                ),
                "lease-feat1",
                2_000_000_000,
            ),
        ],
    );
    let providers: Vec<Box<dyn ResourceProvider>> =
        vec![Box::new(fskit.clone()), Box::new(zfs.clone())];

    let executed = reap_branch_closure("feat-1", "dep", &providers).await.expect("branch rm");

    // Every resource of feat-1 (5 total) was destroyed; the other branch untouched.
    let fskit_order = fskit.destroyed();
    let zfs_order = zfs.destroyed();
    assert_eq!(
        executed.len(),
        5,
        "reaped the full closure across both providers"
    );
    assert!(
        !fskit_order.contains(&"mnt-other".to_string()),
        "other branch untouched"
    );

    // Children before parents WITHIN each provider (ranks ascending).
    assert_eq!(fskit_order, vec!["mnt-feat1", "att-feat1", "img-feat1"]);
    assert_eq!(zfs_order, vec!["pool/feat1", "pool@feat1"]);
    assert_eq!(
        zfs.destroy_all_calls(),
        vec![vec!["pool/feat1".to_string(), "pool@feat1".to_string()]],
        "ZFS closure must be submitted through one closure-validating call"
    );

    // Globally, the observed order is rank-ascending (children before parents).
    let ranks: Vec<u8> = executed
        .iter()
        .map(|e| match (e.provider, e.identity.as_str()) {
            (ResourceProviderKind::AgentHarborFsFskit, "mnt-feat1") => 0,
            (ResourceProviderKind::AgentHarborFsFskit, "att-feat1") => 1,
            (ResourceProviderKind::AgentHarborFsFskit, "img-feat1") => 2,
            (ResourceProviderKind::Zfs, "pool/feat1") => 0,
            (ResourceProviderKind::Zfs, "pool@feat1") => 1,
            _ => unreachable!(),
        })
        .collect();
    assert!(
        ranks.windows(2).all(|w| w[0] <= w[1]),
        "observed order is rank-ascending: {ranks:?}"
    );
    assert!(executed.iter().all(|e| e.outcome == DestroyOutcome::Destroyed));
}

#[tokio::test]
async fn branch_rm_rejects_incomplete_zfs_closure_before_any_mutation() {
    let log = write_cleanup_test_log(
        "branch-rm-rejects-incomplete-zfs",
        "An incomplete ZFS closure must prevent all branch cleanup mutation.\n",
    );
    let generic_resource = mk_res(
        ResourceProviderKind::AgentHarborFsFuse,
        "attachment",
        "generic-resource",
        Some("feat-1"),
        0,
        None,
    );
    let incomplete_clone = with_zfs_lease(
        mk_res(
            ResourceProviderKind::Zfs,
            "clone",
            "pool/feat1",
            Some("feat-1"),
            0,
            None,
        ),
        "lease-feat1",
        2_000_000_000,
    );
    let generic = FakeProvider::new(
        ResourceProviderKind::AgentHarborFsFuse,
        vec![generic_resource],
    );
    let zfs = FakeProvider::new(ResourceProviderKind::Zfs, vec![incomplete_clone]);
    let providers: Vec<Box<dyn ResourceProvider>> =
        vec![Box::new(generic.clone()), Box::new(zfs.clone())];

    let error = reap_branch_closure("feat-1", "dep", &providers)
        .await
        .expect_err("incomplete ZFS closure must fail closed");

    assert!(
        error.to_string().contains("incomplete or ambiguous ZFS closure"),
        "unexpected rejection: {error}; log={}",
        log.display()
    );
    assert!(
        generic.destroyed().is_empty()
            && zfs.destroyed().is_empty()
            && zfs.destroy_all_calls().is_empty(),
        "closure preflight must happen before every provider mutation; log={}",
        log.display()
    );
}

#[tokio::test]
async fn branch_rm_rejects_cross_deployment_resource_before_any_mutation() {
    let log = write_cleanup_test_log(
        "branch-rm-rejects-cross-deployment",
        "A same-named branch from another deployment must stop cleanup before mutation.\n",
    );
    let local = mk_res(
        ResourceProviderKind::AgentHarborFsFuse,
        "attachment",
        "local-resource",
        Some("feat-1"),
        0,
        None,
    );
    let mut foreign = mk_res(
        ResourceProviderKind::AgentHarborFsFuse,
        "attachment",
        "foreign-resource",
        Some("feat-1"),
        0,
        None,
    );
    foreign.deployment_id = Some("other-deployment".to_string());
    let provider = FakeProvider::new(
        ResourceProviderKind::AgentHarborFsFuse,
        vec![local, foreign],
    );
    let providers: Vec<Box<dyn ResourceProvider>> = vec![Box::new(provider.clone())];

    let error = reap_branch_closure("feat-1", "dep", &providers)
        .await
        .expect_err("cross-deployment resource must fail closed");

    assert!(
        error.to_string().contains("deployment boundary"),
        "unexpected rejection: {error}; log={}",
        log.display()
    );
    assert!(
        provider.destroyed().is_empty(),
        "ownership preflight must happen before every mutation; log={}",
        log.display()
    );
}

// ---------------------------------------------------------------------------
// M5 verification: ah gc previews by default and respects the age guard
// ---------------------------------------------------------------------------

/// `ah gc` previews without deleting and protects resources newer than the age
/// guard.
#[tokio::test]
async fn test_gc_preview_by_default_respects_age_guard() {
    let now = SystemTime::now();
    let hour = Duration::from_secs(3600);
    let min_age = hour; // resources younger than 1h are protected

    // old: 3h old (deletable); young: 5m old (protected); unknown: no creation time (protected).
    let old = mk_res(
        ResourceProviderKind::AgentHarborFsFuse,
        "snapshot",
        "pool@old",
        None,
        1,
        Some(now - 3 * hour),
    );
    let young = mk_res(
        ResourceProviderKind::AgentHarborFsFuse,
        "snapshot",
        "pool@young",
        None,
        1,
        Some(now - Duration::from_secs(300)),
    );
    let unknown = mk_res(
        ResourceProviderKind::AgentHarborFsFuse,
        "snapshot",
        "pool@unknown",
        None,
        1,
        None,
    );
    let provider = FakeProvider::new(
        ResourceProviderKind::AgentHarborFsFuse,
        vec![old.clone(), young.clone(), unknown.clone()],
    );
    let providers: Vec<Box<dyn ResourceProvider>> = vec![Box::new(provider.clone())];

    // PREVIEW by default (apply = false): nothing is destroyed.
    let report = gc_providers(&providers, "dep", min_age, now, false).await.expect("gc preview");
    assert!(!report.applied);
    assert!(provider.destroyed().is_empty(), "preview never destroys");
    // Still all three resources present in inventory.
    assert_eq!(provider.inventory("dep").await.unwrap().len(), 3);

    // The old resource is the only deletion candidate; the young + unknown are protected.
    let to_delete = report.to_delete();
    assert_eq!(to_delete, vec!["pool@old"]);
    let protected = report.protected();
    assert!(protected.contains(&"pool@young"));
    assert!(protected.contains(&"pool@unknown"));

    // APPLY mode: only the old (past-age-guard) resource is destroyed; the young
    // resource (newer than the guard) is protected even under --apply.
    let report = gc_providers(&providers, "dep", min_age, now, true).await.expect("gc apply");
    assert!(report.applied);
    assert_eq!(
        provider.destroyed(),
        vec!["pool@old".to_string()],
        "age guard protects newer resources even on apply"
    );
    let inv = provider.inventory("dep").await.unwrap();
    assert_eq!(inv.len(), 2);
    assert!(inv.iter().any(|r| r.identity == "pool@young"));
    assert!(inv.iter().any(|r| r.identity == "pool@unknown"));
}

#[tokio::test]
async fn unified_gc_never_mutates_zfs_without_closure_authority() {
    let now = SystemTime::now();
    let log = write_cleanup_test_log(
        "unified-gc-excludes-zfs",
        "Age alone is not ZFS deletion authority; specialized GC validates leases and origins.\n",
    );
    let old_zfs = with_zfs_lease(
        mk_res(
            ResourceProviderKind::Zfs,
            "clone",
            "pool/work",
            Some("branch"),
            0,
            Some(now - Duration::from_secs(7 * 24 * 3600)),
        ),
        "active-lease",
        2_000_000_000,
    );
    let provider = FakeProvider::new(ResourceProviderKind::Zfs, vec![old_zfs]);
    let providers: Vec<Box<dyn ResourceProvider>> = vec![Box::new(provider.clone())];

    let report = gc_providers(&providers, "dep", Duration::from_secs(3600), now, true)
        .await
        .expect("generic GC safely excludes ZFS");

    assert!(
        report.entries.is_empty() && report.to_delete().is_empty(),
        "generic GC must not claim ZFS deletion authority; log={}",
        log.display()
    );
    assert!(
        provider.destroyed().is_empty() && provider.destroy_all_calls().is_empty(),
        "generic GC must not mutate ZFS under --apply; log={}",
        log.display()
    );
    assert_eq!(
        provider.inventory("dep").await.unwrap().len(),
        1,
        "ZFS resource remains for the specialized closure-validating path; log={}",
        log.display()
    );
}

// ---------------------------------------------------------------------------
// M10 verification: the daemon's live reconcile → publish loop + inbox-response
// consumer, driven against a REAL on-disk NotificationStore + real router + real
// WebUiInboxSink (the delivery boundary is real, not faked). These exercise the
// exact functions `spawn_local_reconciler` calls each pass
// (`run_cleanup_publish_pass`, `pending_cleanup_selection`,
// `consume_cleanup_response`), composed with a REAL in-memory ledger + quarantine
// store and a fake substrate provider. In-process-real-delivery (see the M10
// milestone note): the store/router/sink are the production types opened on a
// real SQLite file.
// ---------------------------------------------------------------------------

/// Seed the quarantine store so `identity` is a surfaced orphan: two DISTINCT
/// scans (reaches the scan threshold) for the generic AgentHarborFS FUSE provider.
async fn seed_orphan_scans(qstore: &ah_local_db::quarantine::QuarantineStore<'_>, identity: &str) {
    use ah_local_db::quarantine::ObservedUnknown;
    let obs = ObservedUnknown {
        orchestrator: ResourceProviderKind::AgentHarborFsFuse.as_tag().to_string(),
        vm_id: identity.to_string(),
        owner: "dep".to_string(),
        lease_id: None,
        cloud_resource_uri: None,
        session_group_id: None,
    };
    qstore.record_seen(&obs, "scan-1").await.expect("seen 1");
    qstore.record_seen(&obs, "scan-2").await.expect("seen 2");
}

/// M10: a running daemon (its reconcile → publish pass) surfaces cleanup
/// candidates as ONE level-triggered inbox item keyed by `correlation_id`,
/// updated IN PLACE across passes (no duplicate delivery), and auto-retracted
/// when the candidate set clears — observed through the REAL on-disk
/// notification store (the exact `run_cleanup_publish_pass` the daemon loop
/// calls each pass).
#[tokio::test]
async fn e2e_daemon_publishes_cleanup_candidates_to_live_inbox() {
    use ah_local_db::Database;
    use ah_local_db::quarantine::QuarantineStore;

    // REAL delivery boundary: on-disk NotificationStore + BasicNotificationRouter
    // + WebUiInboxSink, opened exactly as the local daemon opens it.
    let tmp = tempfile::tempdir().expect("tempdir");
    let url = format!("sqlite:{}", tmp.path().join("nr.sqlite").display());
    let router = open_local_notification_router(&url).await.expect("open router");
    let store = router.store().clone();
    let recipient = local_cleanup_recipient();

    // REAL in-memory ledger + quarantine store driving the candidate production.
    let db = Database::open_in_memory().await.expect("open db");
    let now = SystemTime::now();
    let qstore = QuarantineStore::new(db.pool());
    seed_orphan_scans(&qstore, "pool@orphan1").await;
    seed_orphan_scans(&qstore, "pool@orphan2").await;

    // Fake substrate provider; inventory starts with orphan1 only.
    let orphan1 = mk_res(
        ResourceProviderKind::AgentHarborFsFuse,
        "snapshot",
        "pool@orphan1",
        None,
        1,
        Some(now - Duration::from_secs(7200)),
    );
    let orphan2 = mk_res(
        ResourceProviderKind::AgentHarborFsFuse,
        "snapshot",
        "pool@orphan2",
        None,
        1,
        Some(now - Duration::from_secs(7200)),
    );
    let provider = FakeProvider::new(ResourceProviderKind::AgentHarborFsFuse, vec![orphan1]);
    let providers: Vec<Box<dyn ResourceProvider>> = vec![Box::new(provider.clone())];

    let cfg = CleanupConfig::new("dep");
    let scope = "dep";
    let cid = cleanup_correlation_id(scope);

    // Pass 1: one candidate → CREATE one live item, one delivery.
    let action = run_cleanup_publish_pass(
        &router,
        recipient.clone(),
        scope,
        db.pool(),
        &providers,
        &cfg,
        now,
    )
    .await
    .expect("pass1");
    assert_eq!(action, LevelTriggeredAction::Create);
    let live = store
        .find_live_by_correlation(DEFAULT_LOCAL_TENANT, &cid)
        .await
        .expect("find")
        .expect("live after create");
    let item_id = live.id;
    assert_eq!(live.payload.extras["count"], serde_json::json!(1));
    let deliveries = store.list_deliveries(item_id).await.expect("deliveries");
    assert_eq!(deliveries.len(), 1, "exactly one delivery created");

    // Pass 2: the condition grows (orphan2 appears) → UPDATE IN PLACE, same id,
    // NO new delivery (no per-pass spam).
    provider.inventory.lock().unwrap().push(orphan2);
    let action = run_cleanup_publish_pass(
        &router,
        recipient.clone(),
        scope,
        db.pool(),
        &providers,
        &cfg,
        now,
    )
    .await
    .expect("pass2");
    assert_eq!(action, LevelTriggeredAction::UpdateInPlace);
    let live2 = store
        .find_live_by_correlation(DEFAULT_LOCAL_TENANT, &cid)
        .await
        .expect("find")
        .expect("still live");
    assert_eq!(live2.id, item_id, "same item id — updated in place");
    assert_eq!(
        live2.payload.extras["count"],
        serde_json::json!(2),
        "extras mirror the current condition"
    );
    let deliveries = store.list_deliveries(item_id).await.expect("deliveries");
    assert_eq!(deliveries.len(), 1, "update-in-place adds no delivery");

    // Pass 3: the condition clears (inventory empties) → auto-RETRACT.
    provider.inventory.lock().unwrap().clear();
    let action = run_cleanup_publish_pass(
        &router,
        recipient.clone(),
        scope,
        db.pool(),
        &providers,
        &cfg,
        now,
    )
    .await
    .expect("pass3");
    assert_eq!(action, LevelTriggeredAction::Retract);
    assert!(
        store
            .find_live_by_correlation(DEFAULT_LOCAL_TENANT, &cid)
            .await
            .expect("find")
            .is_none(),
        "no live item after the set empties"
    );
    let retracted = store
        .get_notification(DEFAULT_LOCAL_TENANT, item_id)
        .await
        .expect("get")
        .expect("row present");
    assert_eq!(retracted.state, NotificationState::Retracted);

    // Pass 4: empty set, no live item → NoChange (idempotent).
    let action =
        run_cleanup_publish_pass(&router, recipient, scope, db.pool(), &providers, &cfg, now)
            .await
            .expect("pass4");
    assert_eq!(action, LevelTriggeredAction::NoChange);
}

/// M10: a multi-select "Clean up selected" response delivered THROUGH the real
/// notification store/response path reaps EXACTLY the selected resources (via the
/// providers, children before parents) and the item PERSISTS mirroring the
/// remainder — never terminally `Completed`.
#[tokio::test]
async fn e2e_inbox_response_executes_multiselect_cleanup_live() {
    use ah_local_db::Database;
    use ah_local_db::quarantine::QuarantineStore;

    let tmp = tempfile::tempdir().expect("tempdir");
    let url = format!("sqlite:{}", tmp.path().join("nr.sqlite").display());
    let router = open_local_notification_router(&url).await.expect("open router");
    let store = router.store().clone();
    let recipient = local_cleanup_recipient();

    let db = Database::open_in_memory().await.expect("open db");
    let now = SystemTime::now();
    let qstore = QuarantineStore::new(db.pool());

    // Three orphans: branch A's clone (child, rank 0) + snapshot (parent, rank 1),
    // and an unrelated branch B orphan (rank 1). All past the age guard + scan
    // threshold, so `collect_cleanup_candidates` surfaces all three.
    let child = mk_res(
        ResourceProviderKind::AgentHarborFsFuse,
        "clone",
        "pool/a-clone",
        Some("A"),
        0,
        Some(now - Duration::from_secs(7200)),
    );
    let parent = mk_res(
        ResourceProviderKind::AgentHarborFsFuse,
        "snapshot",
        "pool/a@snap",
        Some("A"),
        1,
        Some(now - Duration::from_secs(7200)),
    );
    let orphan_b = mk_res(
        ResourceProviderKind::AgentHarborFsFuse,
        "snapshot",
        "pool/b@snap",
        Some("B"),
        1,
        Some(now - Duration::from_secs(7200)),
    );
    for id in ["pool/a-clone", "pool/a@snap", "pool/b@snap"] {
        seed_orphan_scans(&qstore, id).await;
    }
    let provider = FakeProvider::new(
        ResourceProviderKind::AgentHarborFsFuse,
        vec![child.clone(), parent.clone(), orphan_b.clone()],
    );
    let providers: Vec<Box<dyn ResourceProvider>> = vec![Box::new(provider.clone())];

    let cfg = CleanupConfig::new("dep");
    let scope = "dep";
    let cid = cleanup_correlation_id(scope);

    // Daemon publish pass surfaces all three as one live item.
    let action = run_cleanup_publish_pass(
        &router,
        recipient.clone(),
        scope,
        db.pool(),
        &providers,
        &cfg,
        now,
    )
    .await
    .expect("publish");
    assert_eq!(action, LevelTriggeredAction::Create);
    let item = store
        .find_live_by_correlation(DEFAULT_LOCAL_TENANT, &cid)
        .await
        .expect("find")
        .expect("live item");
    assert_eq!(item.payload.extras["count"], serde_json::json!(3));

    // Deliver the "Clean up selected" response for branch A's two resources
    // THROUGH the real store/response path: the level-triggered response handler
    // records it on the live item's delivery WITHOUT terminally completing the
    // parent (the daemon-side consumer picks it up and executes it).
    let selection_value = serde_json::json!({
        "action": "cleanup_selected",
        "selected_item_ids": ["agentharborfs-fuse:pool/a-clone", "agentharborfs-fuse:pool/a@snap"],
    });
    let resolved = record_level_triggered_response(
        &store,
        router.registry(),
        DEFAULT_LOCAL_TENANT,
        item.id,
        ResponsePayload::Structured {
            value: selection_value.clone(),
        },
        None,
    )
    .await
    .expect("record")
    .expect("recorded (parent still live)");
    assert_ne!(
        resolved.notification.state,
        NotificationState::Completed,
        "a level-triggered response must NOT complete the item"
    );
    // The response is persisted on the delivery as Responded, through the store.
    let dels = store.list_deliveries(item.id).await.expect("deliveries");
    assert!(
        dels.iter().any(|d| d.state == DeliveryState::Responded
            && matches!(&d.response_payload, Some(ResponsePayload::Structured { value }) if *value == selection_value)),
        "the response is recorded on the delivery through the store"
    );

    // The daemon reads the pending selection back from the store and consumes it.
    let pending = pending_cleanup_selection(&store, DEFAULT_LOCAL_TENANT, scope)
        .await
        .expect("pending lookup")
        .expect("a pending selection is visible in the store");
    assert_eq!(pending, selection_value);

    let outcome = consume_cleanup_response(
        &router,
        recipient,
        scope,
        db.pool(),
        &providers,
        &cfg,
        now,
        &pending,
    )
    .await
    .expect("consume");

    // EXACTLY branch A's two resources were reaped, child (clone) before parent
    // (snapshot); branch B's orphan is untouched.
    assert_eq!(
        provider.destroyed(),
        vec!["pool/a-clone".to_string(), "pool/a@snap".to_string()],
        "exactly the selected subset, child before parent"
    );
    assert_eq!(outcome.executed.len(), 2);
    assert!(outcome.executed.iter().all(|e| e.outcome == DestroyOutcome::Destroyed));
    let remaining_inv = provider.inventory("dep").await.expect("inv");
    assert_eq!(remaining_inv.len(), 1);
    assert_eq!(remaining_inv[0].identity, "pool/b@snap");

    // The item PERSISTS mirroring the one remaining candidate — not Completed.
    assert_eq!(outcome.republished, LevelTriggeredAction::UpdateInPlace);
    let live = store
        .find_live_by_correlation(DEFAULT_LOCAL_TENANT, &cid)
        .await
        .expect("find")
        .expect("item still live — mirrors the remainder, not completed");
    assert_eq!(live.id, item.id, "same persisting item");
    assert_ne!(live.state, NotificationState::Completed);
    assert_eq!(live.payload.extras["count"], serde_json::json!(1));
    assert_eq!(
        live.payload.extras["items"][0]["identity"],
        serde_json::json!("pool/b@snap")
    );
}
