// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WA3b: the session-subset store composes the shared snapshot, branch and
//! exec operations (`specs/Workspace-Repositories.md` § "Preparing a session
//! subset", step 2; milestone
//! `milestones/2026-10-06-Workspace-and-Execution-Profiles.milestones.org`,
//! WA3b, `wa3b_subset_store_composes_the_operations`).
//!
//! # Mocks (`allowed_mocks`)
//!
//! - **The operations** are `common::CopyOperations`, a recording
//!   implementation of `SubsetOperations` whose snapshot and branch steps are
//!   copies and whose `branch exec` runs the finishing helper's library in
//!   this process at the branch's directory. The production implementation
//!   spawns `ah`; the per-provider end-to-end tests
//!   (`crates/ah-rest-server/tests/wa3b_session_subsets_per_provider_e2e.rs`)
//!   drive it on real providers. What this test checks is the order and the
//!   arguments of the operations the store asks for, and that every step
//!   that writes the instance runs in the branch, not in the store's process
//!   on the host: real Git repositories, real `rename(2)` parking and real
//!   record files.

#![cfg(unix)]
#![allow(clippy::expect_used, clippy::unwrap_used)]

mod common;

use std::path::Path;
use std::sync::Arc;

use ah_session_subset::{
    ExecutorPlacement, InstancePhase, InstanceRecord, PreparationPath, SessionSubsetError,
    SessionSubsetStore, SubsetOperations,
};
use common::*;

const TENANT: &str = "org-wa3b";

/// The instance records of `store`'s state directory, read from disk.
fn records_on_disk(state: &Path) -> Vec<InstanceRecord> {
    let mut records: Vec<InstanceRecord> = std::fs::read_dir(state.join("instances"))
        .unwrap()
        .filter_map(|entry| {
            let path = entry.unwrap().path();
            let name = path.file_name()?.to_string_lossy().into_owned();
            (name.ends_with(".json") && !name.ends_with(".plan.json"))
                .then(|| serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap())
        })
        .collect();
    records.sort_by(|a, b| a.id.cmp(&b.id));
    records
}

/// Through a recording implementation of the store's operations:
/// `publish_built_baseline` asks for a snapshot of the root; `prepare`
/// records `preparing` under the branch's handle before it asks for the
/// branch, asks for a branch of that snapshot under that handle, and then
/// for `finish-subset` under `branch exec` of the branch; `cleanup` asks for
/// the branch's deletion, and retirement for the snapshot's. An answer
/// naming another provider is deleted and refused.
#[test]
fn wa3b_subset_store_composes_the_operations() {
    let mut log = TestLog::new("wa3b_subset_store_composes_the_operations");
    let base = base_dir();
    let ws = Workspace::create(
        base.path(),
        &base.path().join("cache"),
        &["app", "lib"],
        Layout::Alternates,
    );
    let ops = Arc::new(CopyOperations::new(&base.path().join("ops")));
    let state = base.path().join("state");
    let store =
        SessionSubsetStore::new(&state, Some(ops.clone() as Arc<dyn SubsetOperations>)).unwrap();

    // Baseline capture composes `ah snapshot create` of the root.
    let baseline = store.publish_baseline("b1", &ws.descriptor(TENANT), &ws.root).unwrap();
    assert_eq!(
        ops.calls(),
        vec![format!("capture baseline-b1 {}", ws.root.display())]
    );
    assert_eq!(baseline.provider.as_deref(), Some(COPY_PROVIDER));
    assert_eq!(baseline.snapshot.as_deref(), Some("baseline-b1"));
    let baseline_sum = tree_checksum(&ws.root);

    // The record is written `preparing`, naming the branch, before the
    // branch is asked for: a crash during `ah branch create` leaves a
    // record cleanup can delete it by. A stand-in that dies at the branch
    // step shows it.
    let view = store
        .prepare(&request("s1", "b1", &["app"], ExecutorPlacement::Developer))
        .unwrap();
    let record = view.record().clone();
    log.line(format!("{record:?}"));
    let name = record.branch.clone().expect("the branch's handle is recorded");
    let branch_id = record.branch_id.clone().expect("the branch id is recorded");
    let calls = ops.calls();
    assert_eq!(
        calls[1..],
        [
            format!(
                "branch create {name} --from-snapshot baseline-b1 --cwd {}",
                ws.root.display()
            ),
            format!("branch exec {branch_id} -- finish-subset"),
        ],
        "{calls:?}"
    );
    assert_eq!(
        *view.preparation_path(),
        PreparationPath::Clone {
            provider: COPY_PROVIDER.to_string()
        }
    );
    assert_eq!(record.parked, vec!["lib".to_string()]);
    assert_eq!(record.branch_path.as_deref(), Some(view.session_root()));
    // Parking happened in the branch, not in the store's process on the
    // host: the baseline is unchanged and the branch holds the parked
    // repository.
    assert_eq!(tree_checksum(&ws.root), baseline_sum);
    assert!(view.session_root().join(".ah-parked/lib").is_dir());
    assert!(!view.session_root().join("lib").exists());
    assert!(ws.root.join("lib").is_dir());

    // A crash between recording and the branch: the record names the
    // branch handle and is `preparing`, so cleanup asks for its deletion.
    let crashed = InstanceRecord {
        id: "crashed-1".into(),
        phase: InstancePhase::Preparing,
        branch: Some("subset-crashed-1".into()),
        branch_id: None,
        branch_path: None,
        parked: Vec::new(),
        ..record.clone()
    };
    std::fs::write(
        state.join("instances/crashed-1.json"),
        serde_json::to_vec(&crashed).unwrap(),
    )
    .unwrap();

    // Teardown composes `ah branch delete` (the ended instance by its id,
    // the crashed one by its recorded handle) and `ah snapshot delete`.
    store.end_session(&record.id).unwrap();
    let report = store.cleanup(&["b1".to_string()]).unwrap();
    let mut removed = report.removed_instances.clone();
    removed.sort();
    let mut expected = vec!["crashed-1".to_string(), record.id.clone()];
    expected.sort();
    assert_eq!(removed, expected);
    assert_eq!(report.removed_baselines, vec!["b1".to_string()]);
    let calls = ops.calls();
    let tail: Vec<&String> = calls[3..].iter().collect();
    assert!(
        tail.contains(&&format!("branch delete {branch_id}"))
            && tail.contains(&&"branch delete subset-crashed-1".to_string()),
        "{calls:?}"
    );
    assert_eq!(calls.last().unwrap(), "snapshot delete baseline-b1");
    assert!(!view.session_root().exists(), "the branch is deleted");
    assert!(records_on_disk(&state).is_empty());

    // An answer naming another provider than the baseline's is deleted and
    // refused, naming both.
    store.publish_baseline("b2", &ws.descriptor(TENANT), &ws.root).unwrap();
    *ops.branch_provider.lock().unwrap() = "other-provider".to_string();
    let refused = store
        .prepare(&request("s2", "b2", &["app"], ExecutorPlacement::Developer))
        .expect_err("a mismatched provider is refused");
    log.line(refused.to_string());
    assert!(
        matches!(&refused, SessionSubsetError::Provider(message)
            if message.contains("other-provider") && message.contains(COPY_PROVIDER)),
        "{refused}"
    );
    let calls = ops.calls();
    let created = calls
        .iter()
        .rev()
        .find(|call| call.starts_with("branch create"))
        .unwrap()
        .split(' ')
        .nth(2)
        .unwrap()
        .to_string();
    assert_eq!(
        calls.last().unwrap(),
        &format!("branch delete branch-{created}"),
        "{calls:?}"
    );
    assert!(
        !calls
            .iter()
            .any(|call| call.contains("finish-subset") && call.contains(&created)),
        "nothing ran in the refused branch: {calls:?}"
    );
}

/// A baseline no copy-on-write provider captured, and one whose snapshot is
/// gone, give instances the fallback with the reason (Q6); the fallback's
/// finishing step runs in its own directory, with nothing to park.
#[test]
fn wa3b_a_baseline_without_its_snapshot_takes_the_fallback() {
    let base = base_dir();
    let ws = Workspace::create(
        base.path(),
        &base.path().join("cache"),
        &["app", "lib"],
        Layout::Alternates,
    );
    let ops = Arc::new(CopyOperations::new(&base.path().join("ops")));
    let store = SessionSubsetStore::new(
        base.path().join("state"),
        Some(ops.clone() as Arc<dyn SubsetOperations>),
    )
    .unwrap();
    store.publish_baseline("b1", &ws.descriptor(TENANT), &ws.root).unwrap();
    // The provider no longer holds the snapshot.
    ops.delete_snapshot("baseline-b1").unwrap();
    let materializer = CloneMaterializer(ws.upstreams.clone());
    let mut req = request("s1", "b1", &["app"], ExecutorPlacement::Developer);
    req.fallback = Some(&materializer);
    let view = store.prepare(&req).unwrap();
    match view.preparation_path() {
        PreparationPath::Fallback { reason } => {
            assert!(reason.contains("no longer held"), "{reason}")
        }
        other => panic!("expected the fallback, got {other:?}"),
    }
    assert!(view.record().parked.is_empty());
    assert!(!view.session_root().join("lib").exists());
    assert!(
        ops.calls().iter().any(|call| call.starts_with("finish-subset --root")),
        "{:?}",
        ops.calls()
    );
}

/// The fallback materializer: `git clone` of each selected repository's
/// upstream, checked out at its commit.
struct CloneMaterializer(std::collections::BTreeMap<String, std::path::PathBuf>);

impl ah_session_subset::ClosureMaterializer for CloneMaterializer {
    fn materialize(
        &self,
        repositories: &[ah_session_subset::SubsetRepository],
        destination: &Path,
    ) -> Result<(), String> {
        for repo in repositories {
            let upstream = self.0.get(&repo.id).ok_or("no upstream")?;
            let target = destination.join(&repo.path);
            git(
                destination,
                &["clone", "-q", &path_str(upstream), &path_str(&target)],
            );
            git(&target, &["checkout", "-q", &repo.commit]);
        }
        Ok(())
    }
}
