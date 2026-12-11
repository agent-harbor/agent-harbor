// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The scope of a *bound* connection: one from a process bound to a branch.
//!
//! Under interpose every file operation of a session goes to the daemon, so a
//! hosted session reaches the daemon's control requests as well. The daemon
//! therefore confines a bound connection itself: it may snapshot, branch and
//! export within its own branch's scope and bind itself or its descendants
//! down into it, and nothing else of the branch and snapshot surface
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
//! The records are the core's: each branch and snapshot carries the branch
//! whose bound channel created it (`created_within`), in memory and in a
//! persistent store with the object itself, so a daemon that reopens its
//! store confines bound channels as before. Bindings themselves do not
//! survive a restart; a launcher binds its processes again.

use agentharborfs_core::{BranchId, SnapshotId};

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
    /// `daemon_state.*`): none of them is a request about the caller's own
    /// subtree.
    DaemonScope(&'static str),
    /// `snapshot.export` or its release on an *unbound* connection: an export
    /// is served only to a connection bound to the snapshot's scope, and
    /// handed to that connection's own uid (audit-mgr #361).
    UnboundExport,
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
            BoundRefusal::UnboundExport => "unbound_export_refused: snapshot.export is served \
                 only on a connection bound to the snapshot's branch scope"
                .to_string(),
        }
    }
}

/// Whether `branch` is in the scope of a connection bound to `root`:
/// `root` itself, or created within it (`created_within` answers, for a
/// branch, the scopes it was created within, nearest first; empty for one
/// created unbound). The chain is recorded whole at creation, so a branch
/// stays in scope after a branch between it and `root` is deleted.
pub fn branch_in_scope(
    root: BranchId,
    branch: BranchId,
    created_within: impl Fn(BranchId) -> Vec<BranchId>,
) -> bool {
    branch == root || created_within(branch).contains(&root)
}

/// Whether `snapshot` is in the scope of a connection bound to `root`:
/// whether it was created within `root`'s scope.
pub fn snapshot_in_scope(
    root: BranchId,
    snapshot: SnapshotId,
    snapshot_created_within: impl Fn(SnapshotId) -> Vec<BranchId>,
) -> bool {
    snapshot_created_within(snapshot).contains(&root)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_follows_the_creating_connection() {
        use std::collections::HashMap;
        let session = BranchId::new();
        let sibling = BranchId::new();
        let mut branches: HashMap<BranchId, Vec<BranchId>> = HashMap::new();
        let mut snapshots: HashMap<SnapshotId, Vec<BranchId>> = HashMap::new();

        // The session snapshots itself and branches the snapshot; that
        // branch makes a grandchild.
        let own_snapshot = SnapshotId::new();
        snapshots.insert(own_snapshot, vec![session]);
        let child = BranchId::new();
        branches.insert(child, vec![session]);
        let grandchild = BranchId::new();
        branches.insert(grandchild, vec![child, session]);
        let branch = |b: BranchId| branches.get(&b).cloned().unwrap_or_default();
        let snapshot = |s: SnapshotId| snapshots.get(&s).cloned().unwrap_or_default();

        assert!(branch_in_scope(session, session, branch));
        assert!(branch_in_scope(session, child, branch));
        assert!(branch_in_scope(session, grandchild, branch));
        assert!(snapshot_in_scope(session, own_snapshot, snapshot));
        // Below is not above: the child's scope excludes its parent.
        assert!(!branch_in_scope(child, session, branch));
        assert!(!snapshot_in_scope(child, own_snapshot, snapshot));
        // Unbound creations and siblings are outside.
        assert!(!branch_in_scope(session, sibling, branch));
        assert!(!branch_in_scope(session, BranchId::DEFAULT, branch));
        assert!(!snapshot_in_scope(session, SnapshotId::new(), snapshot));
    }

    #[test]
    fn refusals_start_with_their_names() {
        assert!(BoundRefusal::Rebind("x").message().starts_with("bound_connection_rebind"));
        assert!(BoundRefusal::OutsideScope.message().starts_with("outside_branch_scope"));
        assert!(BoundRefusal::PolicyInherited.message().starts_with("branch_policy_inherited"));
        assert!(BoundRefusal::OwnBranchImmutable.message().starts_with("own_branch_immutable"));
        assert!(BoundRefusal::DaemonScope("x").message().starts_with("daemon_scope_refused"));
        assert!(BoundRefusal::UnboundExport.message().starts_with("unbound_export_refused"));
    }
}
