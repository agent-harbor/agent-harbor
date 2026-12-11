// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What a persistent core still owes its store
//! (`specs/AgentHarborFS/AgentHarborFS-Persistence.md` § Transactions): the
//! object tables record each branch object changed since the last commit, a
//! commit takes those changes, and a commit that fails gives them back
//! ([`NodeTables::mark_changed`]) so that the next commit writes them — they
//! are not lost.

use super::*;
use crate::node_tables::{DirtyObject, NodeTables};
use crate::vfs::{Node, NodeId};

/// Each change as `(branch, object number, still there)`, in order.
fn changed(changes: &[DirtyObject]) -> Vec<(BranchId, u64, bool)> {
    let mut out: Vec<_> = changes
        .iter()
        .map(|(branch, id, version)| (*branch, id.0, version.is_some()))
        .collect();
    out.sort_by_key(|(branch, id, _)| (branch.0, *id));
    out
}

/// Changes a failed commit gives back are owed again: the tables report
/// changes, and the next commit takes the same objects — a changed one with
/// its version, a removed one as removed — and then nothing is owed.
///
/// Kills `node_tables.rs: replace NodeTables::mark_changed with ()`.
#[test]
fn changes_a_failed_commit_gives_back_are_taken_by_the_next_commit() {
    let mut tables = NodeTables::default();
    tables.track_changes();
    let branch = BranchId(5);
    tables.insert(branch, NodeId(1), Node::test_file(1, 0o644));
    tables.insert(branch, NodeId(2), Node::test_file(2, 0o644));
    tables.remove(branch, &NodeId(2));

    let taken = tables.drain_changes(None);
    let expected = [(branch, 1, true), (branch, 2, false)];
    assert_eq!(changed(&taken), expected, "the commit takes every change");
    assert!(
        !tables.has_changes(),
        "nothing is owed once a commit took it"
    );

    // The commit failed: it gives its changes back, as
    // `Persistence::commit` does.
    for (branch, id, _) in &taken {
        tables.mark_changed(*branch, *id);
    }

    assert!(
        tables.has_changes(),
        "the given-back changes are owed again"
    );
    let retried = tables.drain_changes(Some(branch));
    assert_eq!(changed(&retried), expected, "the next commit takes them");
    let version = retried
        .iter()
        .find(|(_, id, _)| *id == NodeId(1))
        .and_then(|(_, _, version)| version.as_ref())
        .expect("the changed object's version");
    assert_eq!(version.mode, 0o644, "the version the branch holds");
    assert!(!tables.has_changes(), "and then nothing is owed");
}
