// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The scope of a *bound* connection: one from a process bound to a branch.
//!
//! Under interpose every file operation of a session goes to the daemon, so a
//! hosted session reaches the daemon's control requests as well. The daemon
//! therefore confines a bound connection itself: it may snapshot and branch
//! within its own branch's scope and bind itself or its descendants down
//! into it, and nothing else of the branch and snapshot surface
//! (`issues/2026-11-20-the-interpose-daemon-does-not-confine-bound-connections.org`;
//! the operator, 2026-11-20: "A branch cannot change its own details, but it
//! can create new branches").
//!
//! The scope of a connection bound to branch `B` is `B` plus every branch and
//! snapshot created on a connection whose scope lay within `B`'s. Scope is
//! decided by *who created* an object, not by lineage alone: a branch the
//! operator makes, on an unbound connection, from one of `B`'s snapshots is
//! not in `B`'s scope, so a session cannot reach a later session forked from
//! its history.
//!
//! The records live in the daemon's memory. After a daemon restart nothing
//! is in any bound connection's scope but its own branch, which fails closed
//! (bindings themselves do not survive a restart either).

use agentharborfs_core::{BranchId, SnapshotId};
use std::collections::HashMap;

/// `code` of every refusal: `EPERM`.
pub const REFUSAL_CODE: u32 = 1;

/// Why a bound connection's request was refused. The error text begins with
/// the name, so a client can tell the refusals apart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BoundRefusal {
    /// `branch.bind` to a branch outside the caller's scope, of a process
    /// that is not the caller or its descendant, or any `branch.unbind`.
    Rebind(&'static str),
    /// A branch or snapshot not in the caller's scope, an id the daemon
    /// does not hold (the same answer, so the error reveals nothing), or a
    /// blank branch (it reads the lower layer, the baseline under
    /// interpose).
    OutsideScope,
    /// `branch.create` naming a path policy or workspace prefix: a child
    /// takes its parent's.
    PolicyInherited,
    /// `branch.delete` or `close_session` naming the caller's own branch: a
    /// branch cannot change its own details.
    OwnBranchImmutable,
    /// A daemon-wide request (`interpose.set`, `backstore.*`,
    /// `snapshot.export` and its release, `daemon_state.*`): none of them
    /// is a request about the caller's own subtree.
    DaemonScope(&'static str),
}

impl BoundRefusal {
    /// The error text sent to the client.
    pub fn message(&self) -> String {
        match self {
            BoundRefusal::Rebind(why) => format!("bound_connection_rebind: {why}"),
            BoundRefusal::OutsideScope => {
                "outside_branch_scope: the request names a branch or snapshot outside \
                 the caller's branch scope"
                    .to_string()
            }
            BoundRefusal::PolicyInherited => "branch_policy_inherited: a branch created from \
                 a bound connection takes its parent's path policy and workspace prefix"
                .to_string(),
            BoundRefusal::OwnBranchImmutable => "own_branch_immutable: a bound connection cannot \
                 delete or close its own branch; only a strict descendant"
                .to_string(),
            BoundRefusal::DaemonScope(what) => {
                format!("daemon_scope_refused: {what} is a daemon-wide request")
            }
        }
    }
}

/// Which bound branch's connection created each branch and snapshot. Objects
/// created on unbound connections have no entry.
#[derive(Debug, Default)]
pub struct ScopeRecords {
    branches: HashMap<BranchId, BranchId>,
    snapshots: HashMap<SnapshotId, BranchId>,
}

impl ScopeRecords {
    /// Record that a connection bound to `within` created `branch`.
    pub fn record_branch(&mut self, branch: BranchId, within: BranchId) {
        self.branches.insert(branch, within);
    }

    /// Record that a connection bound to `within` created `snapshot`.
    pub fn record_snapshot(&mut self, snapshot: SnapshotId, within: BranchId) {
        self.snapshots.insert(snapshot, within);
    }

    /// Whether `branch` is in the scope of a connection bound to `root`.
    pub fn branch_in_scope(&self, root: BranchId, branch: BranchId) -> bool {
        // Each step moves to the branch whose connection created the current
        // one; the chain ends at an object created unbound. Bounded, so a
        // corrupt record cannot loop.
        let mut current = branch;
        for _ in 0..=self.branches.len() {
            if current == root {
                return true;
            }
            match self.branches.get(&current) {
                Some(creator) => current = *creator,
                None => return false,
            }
        }
        false
    }

    /// Whether `snapshot` is in the scope of a connection bound to `root`.
    pub fn snapshot_in_scope(&self, root: BranchId, snapshot: SnapshotId) -> bool {
        self.snapshots
            .get(&snapshot)
            .is_some_and(|creator| self.branch_in_scope(root, *creator))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_follows_the_creating_connection() {
        let session = BranchId::new();
        let sibling = BranchId::new();
        let mut records = ScopeRecords::default();

        // The session snapshots itself and branches the snapshot; that
        // branch makes a grandchild.
        let own_snapshot = SnapshotId::new();
        records.record_snapshot(own_snapshot, session);
        let child = BranchId::new();
        records.record_branch(child, session);
        let grandchild = BranchId::new();
        records.record_branch(grandchild, child);

        assert!(records.branch_in_scope(session, session));
        assert!(records.branch_in_scope(session, child));
        assert!(records.branch_in_scope(session, grandchild));
        assert!(records.snapshot_in_scope(session, own_snapshot));
        // Below is not above: the child's scope excludes its parent.
        assert!(!records.branch_in_scope(child, session));
        assert!(!records.snapshot_in_scope(child, own_snapshot));
        // Unbound creations and siblings are outside.
        assert!(!records.branch_in_scope(session, sibling));
        assert!(!records.branch_in_scope(session, BranchId::DEFAULT));
        assert!(!records.snapshot_in_scope(session, SnapshotId::new()));
    }

    #[test]
    fn refusals_start_with_their_names() {
        assert!(BoundRefusal::Rebind("x").message().starts_with("bound_connection_rebind"));
        assert!(BoundRefusal::OutsideScope.message().starts_with("outside_branch_scope"));
        assert!(BoundRefusal::PolicyInherited.message().starts_with("branch_policy_inherited"));
        assert!(BoundRefusal::OwnBranchImmutable.message().starts_with("own_branch_immutable"));
        assert!(BoundRefusal::DaemonScope("x").message().starts_with("daemon_scope_refused"));
    }
}
