// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Concurrent ZFS branch lifecycle — `specs/Task-Resource-Management.md` R1–R3 and §6.
//!
//! `ah review` runs one reviewer per ZFS branch, concurrently: a nine-reviewer
//! run allocates nine snapshot+clone pairs off the same source dataset at the
//! same time and must tear all of them down. The existing suites cover the
//! neighbouring ground but not this:
//!
//! - `crash_injection_acceptance.rs` drives the real reconciler and ledger, but
//!   against a fake substrate and one branch at a time per scenario.
//! - `scripts/tests/test-zfs-cleanup-scope.sh` checks the ZFS commands a single
//!   teardown issues, using a fake `zfs` binary.
//!
//! Neither pins the *concurrency* invariants, which are the ones a
//! pane-per-reviewer run depends on:
//!
//! 1. **Identities cannot collide.** Two concurrent branches off one dataset must
//!    plan distinct snapshot and clone names (R1 plans the name before creating
//!    it, R3 makes it self-describing). A collision would silently hand two
//!    reviewers the same workspace.
//! 2. **Teardown is child-before-parent and scoped.** A clone holds its origin
//!    snapshot, so the clone must be destroyed first (§6 "destroy children
//!    before parents"), and one branch's teardown must never name another live
//!    branch's resources.
//! 3. **Terminal only after confirmed absence.** R2 forbids marking an intent
//!    `terminated` optimistically, and that must hold when many teardowns run
//!    concurrently against one ledger.
//!
//! These run everywhere: they exercise the real identity planner, the real
//! cleanup-token decoder and the real ledger state machine, with the substrate's
//! *observed* absence supplied by the test. Verifying against a live pool needs
//! a delegated ZFS test dataset and is a separate concern.
//!
//! "Everywhere" means every platform on which the crate's `zfs` feature is on:
//! the cleanup-token decoder (`zfs_cleanup_targets`) only exists under that
//! feature, so without it this target has nothing to compile against. That is
//! what broke `just test-rust-package-focused ah-fs-snapshots` on Windows: the
//! package's only route to the feature in a package-scoped build is the unix
//! `fs-snapshots-test-harness` dev-dependency (features `zfs`, `btrfs`), so a
//! Windows `cargo nextest run -p ah-fs-snapshots` built this file without it.
//! Every run that has the feature still runs the test: package-scoped runs on
//! Linux and macOS (via that dev-dependency), and workspace-wide runs on every
//! OS (`just test-rust`, CI's `cargo nextest run --workspace`), where
//! `ah-cli`'s default `zfs` feature turns on `ah-fs-snapshots/zfs` through
//! Cargo's feature unification. On Windows, `-p ah-fs-snapshots --features zfs`
//! runs it package-scoped.

#![cfg(feature = "zfs")]

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use ah_fs_snapshots::resource_provider::zfs_identity::{plan_clone_name, plan_snapshot_name};
use ah_fs_snapshots::{run_zfs_cleanup_state_machine, zfs_cleanup_targets};
use ah_local_db::Database;
use ah_local_db::resource_intents::{
    ResourceIntentPlan, ResourceIntentState, ResourceIntentStore,
    ResourceProvider as LedgerProvider,
};

/// The dataset a review's reviewers all branch from.
const SOURCE: &str = "rpool/AH_test_zfs/test_dataset";

/// `ah review` runs nine reviewers by default, which is what exposed the
/// concurrency in the first place.
const REVIEWERS: usize = 9;

fn branch_ids(count: usize) -> Vec<String> {
    (0..count).map(|index| format!("branch-{index:08x}-concurrent")).collect()
}

/// The cleanup token the CoW-v2 workspace path records, which is what teardown
/// decodes to find its targets.
fn cow_v2_token(snapshot: &str, clone: &str) -> String {
    format!("zfs:cow-v2:{}:{snapshot}{clone}", snapshot.len())
}

/// R1 + R3: concurrent branches off one dataset plan distinct, self-describing
/// snapshot and clone names.
///
/// A collision here would give two concurrent reviewers the same clone, so each
/// would see the other's edits and the first teardown would pull the workspace
/// out from under the second.
#[test]
fn concurrent_branches_plan_distinct_self_describing_identities() {
    let branches = branch_ids(REVIEWERS);

    let mut snapshots = HashSet::new();
    let mut clones = HashSet::new();

    for branch in &branches {
        let snapshot = plan_snapshot_name(SOURCE, branch);
        let clone = plan_clone_name(SOURCE, branch);

        // R3: the name alone identifies the owning branch, so a resource
        // discovered by inventory can be matched back without a DB row.
        assert!(
            snapshot.contains(branch),
            "snapshot {snapshot} does not name its branch {branch}"
        );
        assert!(
            clone.contains(branch),
            "clone {clone} does not name its branch {branch}"
        );
        assert!(
            snapshot.starts_with(&format!("{SOURCE}@")),
            "snapshot {snapshot} is not a snapshot of {SOURCE}"
        );
        assert!(
            clone.starts_with(SOURCE),
            "clone {clone} is not derived from {SOURCE}"
        );
        // The markers the spec names, so inventory can enumerate by convention.
        assert!(
            snapshot.contains("ah_snapshot_"),
            "snapshot {snapshot} lacks the ah_snapshot_ marker"
        );
        assert!(
            clone.contains("ah_branch_"),
            "clone {clone} lacks the ah_branch_ marker"
        );
        // A clone must not be mistakable for a snapshot of the source.
        assert!(
            !clone.contains('@'),
            "clone {clone} must not be a snapshot name"
        );

        assert!(
            snapshots.insert(snapshot.clone()),
            "duplicate snapshot {snapshot}"
        );
        assert!(clones.insert(clone.clone()), "duplicate clone {clone}");
    }

    assert_eq!(
        snapshots.len(),
        REVIEWERS,
        "expected one snapshot per branch"
    );
    assert_eq!(clones.len(), REVIEWERS, "expected one clone per branch");
    // The two namespaces must stay disjoint.
    assert!(
        snapshots.is_disjoint(&clones),
        "a planned snapshot name collided with a planned clone name"
    );
}

/// §6: each branch's teardown destroys its clone before its origin snapshot, and
/// names only its own resources.
///
/// ZFS refuses to destroy a snapshot that a clone still depends on, so the
/// ordering is a hard requirement rather than tidiness. The cross-branch check is
/// the concurrency half: with nine live branches, one teardown naming another's
/// clone would destroy a running reviewer's workspace.
#[test]
fn each_branch_tears_down_its_child_before_its_parent_and_touches_nothing_else() {
    let branches = branch_ids(REVIEWERS);

    let planned: Vec<(String, String, String)> = branches
        .iter()
        .map(|branch| {
            let snapshot = plan_snapshot_name(SOURCE, branch);
            let clone = plan_clone_name(SOURCE, branch);
            (branch.clone(), snapshot, clone)
        })
        .collect();

    for (branch, snapshot, clone) in &planned {
        let targets = zfs_cleanup_targets(&cow_v2_token(snapshot, clone))
            .unwrap_or_else(|error| panic!("decoding {branch}'s cleanup token failed: {error}"));

        assert_eq!(
            targets,
            vec![clone.clone(), snapshot.clone()],
            "{branch} must destroy its clone before its origin snapshot"
        );

        // Nothing belonging to another concurrent branch may appear.
        for (other, other_snapshot, other_clone) in &planned {
            if other == branch {
                continue;
            }
            assert!(
                !targets.contains(other_clone),
                "{branch}'s teardown names {other}'s clone {other_clone}"
            );
            assert!(
                !targets.contains(other_snapshot),
                "{branch}'s teardown names {other}'s snapshot {other_snapshot}"
            );
        }

        // Nor may it widen to the shared source dataset every branch came from.
        assert!(
            !targets.contains(&SOURCE.to_string()),
            "{branch}'s teardown names the shared source dataset {SOURCE}"
        );
    }
}

/// Commit a `running` intent with its identity written back, as a successful
/// allocation leaves it (R1 then R2).
async fn running_intent(
    store: &ResourceIntentStore,
    branch: &str,
    clone: &str,
) -> ah_local_db::resource_intents::ResourceIntent {
    store.ensure_branch(branch).await.expect("ensure branch");
    let intent = store
        .commit_intent(&ResourceIntentPlan {
            branch_id: branch.to_string(),
            provider: LedgerProvider::Zfs,
            resource_kind: "workspace".to_string(),
            planned_name: clone.to_string(),
            idempotency_token: format!("token-{branch}"),
        })
        .await
        .expect("commit intent");
    // `record_identity` IS the R2 write-back and moves the intent to `running`.
    store.record_identity(&intent.id, clone).await.expect("record identity")
}

/// R2: a teardown whose target is still present must NOT reach `terminated`.
///
/// Marking terminal on the strength of a successful delete call is the leak this
/// forbids: the row would say "gone" while the clone still held its snapshot and
/// its disk space, and no later inventory would look for it again.
#[tokio::test]
async fn an_unconfirmed_teardown_never_reaches_terminated() {
    let db = Database::open_in_memory().await.expect("open db");
    let store = ResourceIntentStore::new(db.pool());

    let branch = "branch-unconfirmed";
    let clone = plan_clone_name(SOURCE, branch);
    let intent = running_intent(&store, branch, &clone).await;

    let result = run_zfs_cleanup_state_machine(
        &store,
        &intent,
        || async { Ok(()) },
        // The substrate still lists the clone.
        || async { Ok(false) },
    )
    .await;

    assert!(
        result.is_err(),
        "cleanup must fail when absence is not confirmed"
    );
    let observed = store.get(&intent.id).await.expect("get").expect("intent");
    assert_eq!(
        observed.state,
        ResourceIntentState::Terminating,
        "an unconfirmed teardown must stay terminating so the reaper retries it"
    );
}

/// R2 under concurrency: nine teardowns against one ledger each confirm their
/// own target's absence and each reach `terminated`, with every delete issued
/// exactly once.
///
/// This is the shape a finishing review has — all reviewers releasing at once.
#[tokio::test]
async fn concurrent_teardowns_each_confirm_and_terminate_exactly_once() {
    let db = Database::open_in_memory().await.expect("open db");
    let store = ResourceIntentStore::new(db.pool());

    let branches = branch_ids(REVIEWERS);
    let mut intents = Vec::new();
    for branch in &branches {
        let clone = plan_clone_name(SOURCE, branch);
        intents.push((
            branch.clone(),
            clone.clone(),
            running_intent(&store, branch, &clone).await,
        ));
    }

    // Records which targets were asked to be destroyed, so a teardown that
    // deletes twice, or deletes someone else's clone, is visible.
    let destroyed: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

    // Genuinely concurrent: one task per branch, each with its own store handle
    // over the shared pool, all released at once the way a finishing review does.
    let mut tasks = tokio::task::JoinSet::new();
    for (branch, clone, intent) in &intents {
        let destroyed = Arc::clone(&destroyed);
        let clone = clone.clone();
        let branch = branch.clone();
        let intent = intent.clone();
        let task_store = ResourceIntentStore::new(db.pool());
        tasks.spawn(async move {
            let cleanup_clone = clone.clone();
            let result = run_zfs_cleanup_state_machine(
                &task_store,
                &intent,
                move || {
                    let destroyed = Arc::clone(&destroyed);
                    async move {
                        destroyed.lock().unwrap().push(cleanup_clone);
                        Ok(())
                    }
                },
                // The substrate confirms this branch's clone is gone.
                || async { Ok(true) },
            )
            .await;
            (branch, result)
        });
    }

    while let Some(joined) = tasks.join_next().await {
        let (branch, result) = joined.expect("teardown task panicked");
        result.unwrap_or_else(|error| panic!("{branch}'s teardown failed: {error}"));
    }

    // Every intent reached terminal state.
    for (branch, _clone, intent) in &intents {
        let observed = store.get(&intent.id).await.expect("get").expect("intent");
        assert_eq!(
            observed.state,
            ResourceIntentState::Terminated,
            "{branch} did not reach terminated"
        );
    }

    // Each clone was destroyed exactly once, and only the nine planned clones.
    let destroyed = destroyed.lock().unwrap().clone();
    assert_eq!(
        destroyed.len(),
        REVIEWERS,
        "expected one destroy per branch, got {destroyed:?}"
    );
    let unique: HashSet<&String> = destroyed.iter().collect();
    assert_eq!(
        unique.len(),
        REVIEWERS,
        "a clone was destroyed more than once"
    );
    for (branch, clone, _intent) in &intents {
        assert!(
            destroyed.contains(clone),
            "{branch}'s clone {clone} was never destroyed"
        );
    }
}

/// Replaying a teardown that already reached `terminated` must not reissue the
/// delete, and must refuse outright if the target has reappeared.
///
/// Name reuse is the hazard: a later branch could plan the same clone name, and
/// a blind replay of an old terminal intent would destroy the new branch's live
/// workspace.
#[tokio::test]
async fn a_terminal_teardown_refuses_to_delete_a_target_that_is_present_again() {
    let db = Database::open_in_memory().await.expect("open db");
    let store = ResourceIntentStore::new(db.pool());

    let branch = "branch-replayed";
    let clone = plan_clone_name(SOURCE, branch);
    let intent = running_intent(&store, branch, &clone).await;

    // First teardown succeeds and goes terminal.
    run_zfs_cleanup_state_machine(&store, &intent, || async { Ok(()) }, || async { Ok(true) })
        .await
        .expect("first teardown");
    let terminal = store.get(&intent.id).await.expect("get").expect("intent");
    assert_eq!(terminal.state, ResourceIntentState::Terminated);

    // Replay while something with that exact name exists again: refuse, and do
    // not issue a delete.
    let deleted = Arc::new(Mutex::new(false));
    let deleted_in_cleanup = Arc::clone(&deleted);
    let replay = run_zfs_cleanup_state_machine(
        &store,
        &terminal,
        move || {
            let deleted_in_cleanup = Arc::clone(&deleted_in_cleanup);
            async move {
                *deleted_in_cleanup.lock().unwrap() = true;
                Ok(())
            }
        },
        || async { Ok(false) },
    )
    .await;

    assert!(
        replay.is_err(),
        "replaying a terminal teardown onto a present target must fail"
    );
    assert!(
        !*deleted.lock().unwrap(),
        "a terminal replay must not reissue the delete"
    );

    // Replay when it really is absent is a no-op success (idempotent).
    let deleted_again = Arc::new(Mutex::new(false));
    let deleted_in_cleanup = Arc::clone(&deleted_again);
    run_zfs_cleanup_state_machine(
        &store,
        &terminal,
        move || {
            let deleted_in_cleanup = Arc::clone(&deleted_in_cleanup);
            async move {
                *deleted_in_cleanup.lock().unwrap() = true;
                Ok(())
            }
        },
        || async { Ok(true) },
    )
    .await
    .expect("idempotent replay when absent");
    assert!(
        !*deleted_again.lock().unwrap(),
        "an absent target needs no delete"
    );
}
