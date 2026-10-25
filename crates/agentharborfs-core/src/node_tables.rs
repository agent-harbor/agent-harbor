// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-branch and per-snapshot copy-on-write object tables
//! (`specs/AgentHarborFS/AgentHarborFS-Persistence.md` § "Copy-on-write
//! model").
//!
//! Every file, directory and link is an object whose [`NodeId`] is stable
//! for its whole life. Each branch and each snapshot owns a table mapping
//! object numbers to object versions. Tables are persistent hash maps
//! ([`imbl::HashMap`]) of reference-counted versions, so:
//!
//! - copying a table ([`NodeTables::fork`]) is O(1) and shares every
//!   version — that is all `snapshot.create` and `branch.create` do;
//! - changing an object ([`NodeTables::get_mut`]) replaces its version in
//!   one table only, copying the version first when another table still
//!   holds it. Nothing else is copied and no parent is rewritten, so open
//!   handles keep naming the same object and hard links stay one object.
//!
//! When a version is copied because it was shared, its streams are marked
//! shared: their content is still referenced by the other table, so the
//! first write to each clones it (the existing stream-level copy-on-write).

use crate::types::{BranchId, ContentId, SnapshotId};
use crate::vfs::{Node, NodeId, NodeKind};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// The table of one branch or one snapshot.
pub(crate) type NodeMap = imbl::HashMap<NodeId, Arc<Node>>;

/// Which table an operation addresses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Scope {
    Branch(BranchId),
    Snapshot(SnapshotId),
}

impl From<BranchId> for Scope {
    fn from(id: BranchId) -> Self {
        Scope::Branch(id)
    }
}

impl From<SnapshotId> for Scope {
    fn from(id: SnapshotId) -> Self {
        Scope::Snapshot(id)
    }
}

/// Every object table of one `FsCore`.
#[derive(Default)]
pub(crate) struct NodeTables {
    tables: HashMap<Scope, NodeMap>,
    /// Objects changed in each branch since the store last committed it
    /// (`AgentHarborFS-Persistence.md` § Transactions). Only kept for a
    /// persistent core.
    dirty: Option<HashMap<BranchId, HashSet<NodeId>>>,
    /// Blobs a branch version named before it was removed or replaced since
    /// the last commit; the store decides which nothing references any more
    /// (`AgentHarborFS-Persistence.md` § Reclaiming space). Kept with
    /// `dirty`.
    released: Vec<(BranchId, ContentId)>,
}

/// One branch object to write to the store: its new version, or `None`
/// where the branch removed it.
pub(crate) type DirtyObject = (BranchId, NodeId, Option<Node>);

impl NodeTables {
    /// Start recording which branch objects change, for a persistent core.
    pub(crate) fn track_changes(&mut self) {
        self.dirty.get_or_insert_with(HashMap::new);
    }

    fn mark(&mut self, scope: Scope, id: NodeId) {
        if let (Some(dirty), Scope::Branch(branch)) = (self.dirty.as_mut(), scope) {
            dirty.entry(branch).or_default().insert(id);
        }
    }

    /// Record that `id` changed in `branch` (a commit that failed gives its
    /// changes back this way).
    pub(crate) fn mark_changed(&mut self, branch: BranchId, id: NodeId) {
        self.mark(Scope::Branch(branch), id);
    }

    /// Whether any branch has changes the store has not committed.
    pub(crate) fn has_changes(&self) -> bool {
        self.dirty.as_ref().is_some_and(|d| d.values().any(|ids| !ids.is_empty()))
    }

    /// Take the uncommitted changes of `branch` (or of every branch), with
    /// the current version of each changed object. Called under the same
    /// lock that guards every change, so what it returns is one consistent
    /// state.
    pub(crate) fn drain_changes(&mut self, branch: Option<BranchId>) -> Vec<DirtyObject> {
        let Some(dirty) = self.dirty.as_mut() else {
            return Vec::new();
        };
        let taken: Vec<(BranchId, HashSet<NodeId>)> = match branch {
            Some(b) => dirty.remove(&b).map(|ids| vec![(b, ids)]).unwrap_or_default(),
            None => dirty.drain().collect(),
        };
        let mut out = Vec::new();
        for (branch, ids) in taken {
            let table = self.tables.get(&Scope::Branch(branch));
            for id in ids {
                let node = table.and_then(|t| t.get(&id)).map(|n| (**n).clone());
                out.push((branch, id, node));
            }
        }
        out
    }

    /// Take the blobs released since the last call.
    pub(crate) fn drain_released(&mut self) -> Vec<(BranchId, ContentId)> {
        std::mem::take(&mut self.released)
    }

    /// Give back blobs a failed commit took.
    pub(crate) fn restore_released(&mut self, released: Vec<(BranchId, ContentId)>) {
        self.released.extend(released);
    }

    fn release(&mut self, scope: Scope, old: &Node, new: Option<&Node>) {
        let (Some(_), Scope::Branch(branch)) = (self.dirty.as_ref(), scope) else {
            return;
        };
        let NodeKind::File { streams } = &old.kind else {
            return;
        };
        let kept = |id: ContentId| match new.map(|n| &n.kind) {
            Some(NodeKind::File { streams }) => streams.values().any(|s| s.content_id == id),
            _ => false,
        };
        for stream in streams.values() {
            if !kept(stream.content_id) {
                self.released.push((branch, stream.content_id));
            }
        }
    }

    /// Install a table loaded from the store.
    pub(crate) fn install_table(&mut self, scope: impl Into<Scope>, table: NodeMap) {
        self.tables.insert(scope.into(), table);
    }

    /// The table of `scope`, if it exists.
    pub(crate) fn table(&self, scope: impl Into<Scope>) -> Option<&NodeMap> {
        self.tables.get(&scope.into())
    }

    /// Make `to`'s table a copy of `from`'s, sharing every version. O(1).
    /// Returns false (and changes nothing) when `from` has no table.
    pub(crate) fn fork(&mut self, from: impl Into<Scope>, to: impl Into<Scope>) -> bool {
        let Some(table) = self.tables.get(&from.into()).cloned() else {
            return false;
        };
        self.tables.insert(to.into(), table);
        true
    }

    /// Drop `scope`'s table. Versions no other table holds are freed.
    pub(crate) fn drop_table(&mut self, scope: impl Into<Scope>) -> Option<NodeMap> {
        let scope = scope.into();
        if let (Some(dirty), Scope::Branch(branch)) = (self.dirty.as_mut(), scope) {
            dirty.remove(&branch);
            self.released.retain(|(b, _)| *b != branch);
        }
        self.tables.remove(&scope)
    }

    /// The version of object `id` in `scope`.
    pub(crate) fn get(&self, scope: impl Into<Scope>, id: &NodeId) -> Option<&Node> {
        self.tables.get(&scope.into())?.get(id).map(|node| &**node)
    }

    /// The version of object `id` in `scope`, for changing it. When another
    /// table still holds the same version, `scope` gets its own copy first
    /// (with its streams marked shared), so the change is seen nowhere else.
    /// Snapshots are immutable; asking for a snapshot's object is a bug and
    /// returns `None`.
    pub(crate) fn get_mut(&mut self, scope: impl Into<Scope>, id: &NodeId) -> Option<&mut Node> {
        let scope = scope.into();
        if matches!(scope, Scope::Snapshot(_)) {
            debug_assert!(false, "snapshot tables are immutable");
            return None;
        }
        self.tables.get(&scope)?.get(id)?;
        self.mark(scope, *id);
        let slot = self.tables.get_mut(&scope)?.get_mut(id)?;
        if Arc::get_mut(slot).is_none() {
            let mut private = (**slot).clone();
            mark_streams_shared(&mut private);
            *slot = Arc::new(private);
        }
        Arc::get_mut(slot)
    }

    /// Put `node` into `scope` as object `id`, replacing any version there.
    pub(crate) fn insert(&mut self, scope: impl Into<Scope>, id: NodeId, node: Node) {
        let scope = scope.into();
        debug_assert!(
            !matches!(scope, Scope::Snapshot(_)),
            "snapshot tables are immutable"
        );
        self.mark(scope, id);
        let node = Arc::new(node);
        let old = self.tables.entry(scope).or_default().insert(id, node.clone());
        if let Some(old) = old {
            self.release(scope, &old, Some(&node));
        }
    }

    /// Remove object `id` from `scope`, returning its version.
    pub(crate) fn remove(&mut self, scope: impl Into<Scope>, id: &NodeId) -> Option<Node> {
        let scope = scope.into();
        debug_assert!(
            !matches!(scope, Scope::Snapshot(_)),
            "snapshot tables are immutable"
        );
        let removed = self.tables.get_mut(&scope)?.remove(id)?;
        self.mark(scope, *id);
        self.release(scope, &removed, None);
        Some(Arc::try_unwrap(removed).unwrap_or_else(|shared| (*shared).clone()))
    }
}

#[cfg(test)]
impl NodeTables {
    /// The version of object `id` in `scope`, as the shared handle.
    fn get_arc(&self, scope: impl Into<Scope>, id: &NodeId) -> Option<Arc<Node>> {
        self.tables.get(&scope.into())?.get(id).cloned()
    }

    /// Whether `scope`'s version of `id` is held by no other table.
    fn is_private(&self, scope: impl Into<Scope>, id: &NodeId) -> bool {
        self.tables
            .get(&scope.into())
            .and_then(|t| t.get(id))
            .is_some_and(|node| Arc::strong_count(node) == 1)
    }
}

/// A copied version's streams still point at the other table's content.
fn mark_streams_shared(node: &mut Node) {
    if let NodeKind::File { streams } = &mut node.kind {
        for stream in streams.values_mut() {
            stream.mark_clean();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table_ids(tables: &NodeTables, scope: impl Into<Scope>) -> Vec<u64> {
        let mut ids: Vec<u64> = tables.table(scope).unwrap().keys().map(|id| id.0).collect();
        ids.sort();
        ids
    }

    #[test]
    fn fork_shares_versions_and_get_mut_copies_only_the_changed_object() {
        let mut tables = NodeTables::default();
        let branch = BranchId(1);
        let snap = SnapshotId([7; 16]);
        tables.insert(branch, NodeId(1), Node::test_file(1, 0o644));
        tables.insert(branch, NodeId(2), Node::test_file(2, 0o644));

        assert!(tables.fork(branch, snap));

        tables.get_mut(branch, &NodeId(1)).unwrap().mode = 0o600;
        assert_eq!(tables.get(branch, &NodeId(1)).unwrap().mode, 0o600);
        assert_eq!(tables.get(snap, &NodeId(1)).unwrap().mode, 0o644);
        // The untouched object is still the very same version.
        assert!(Arc::ptr_eq(
            &tables.get_arc(branch, &NodeId(2)).unwrap(),
            &tables.get_arc(snap, &NodeId(2)).unwrap()
        ));
        assert!(tables.is_private(branch, &NodeId(1)));

        // Removing or adding in the branch never reaches the snapshot.
        tables.remove(branch, &NodeId(2));
        tables.insert(branch, NodeId(3), Node::test_file(3, 0o644));
        assert_eq!(table_ids(&tables, branch), vec![1, 3]);
        assert_eq!(table_ids(&tables, snap), vec![1, 2]);
    }

    #[test]
    fn a_copied_version_marks_its_streams_shared() {
        let mut tables = NodeTables::default();
        let branch = BranchId(1);
        let mut file = Node::test_file(1, 0o644);
        if let NodeKind::File { streams } = &mut file.kind {
            for stream in streams.values_mut() {
                stream.mark_dirty();
            }
        }
        tables.insert(branch, NodeId(1), file);
        // Private: changing it does not mark its content shared.
        tables.get_mut(branch, &NodeId(1)).unwrap().mode = 0o600;
        let dirty = |t: &NodeTables, s: Scope| match &t.get(s, &NodeId(1)).unwrap().kind {
            NodeKind::File { streams } => streams.values().all(|s| !s.is_clean()),
            _ => unreachable!(),
        };
        assert!(dirty(&tables, branch.into()));

        tables.fork(branch, BranchId(2));
        tables.get_mut(branch, &NodeId(1)).unwrap().mode = 0o640;
        assert!(
            !dirty(&tables, branch.into()),
            "the copy must clone content on first write"
        );
    }

    #[test]
    fn snapshots_cannot_be_changed_and_dropping_a_table_frees_its_versions() {
        let mut tables = NodeTables::default();
        let branch = BranchId(1);
        let snap = SnapshotId([9; 16]);
        tables.insert(branch, NodeId(1), Node::test_file(1, 0o644));
        tables.fork(branch, snap);
        // Changing the branch gives it its own version; the snapshot's is
        // then held by the snapshot alone.
        tables.get_mut(branch, &NodeId(1)).unwrap().mode = 0o600;
        let snapshot_version = tables.get_arc(snap, &NodeId(1)).unwrap();
        assert_eq!(Arc::strong_count(&snapshot_version), 2);
        tables.drop_table(snap);
        assert_eq!(
            Arc::strong_count(&snapshot_version),
            1,
            "dropping the table did not free it"
        );
        assert!(tables.table(snap).is_none());
    }
}
