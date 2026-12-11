// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `path_classify::generate_inode` keeps branches apart: the same node at the
//! same path has a different inode in every branch, so an adapter's
//! `inode -> path` cache for one branch can never answer for another
//! ("different branches with the same node still get different inodes via
//! `branch_id`").

use crate::BranchId;
use crate::path_classify::generate_inode;
use std::collections::HashMap;
use std::path::Path;

/// One node, one path, 65 branches (`0` and every single-bit id): 65
/// distinct inodes.
///
/// Kills `path_classify.rs: replace ^ with & in generate_inode` and
/// `path_classify.rs: replace ^ with | in generate_inode` (the branch term
/// masked by the path hash: branches whose ids differ only where the hash
/// has zero bits, or only where it has one bits, collide).
#[cfg(unix)]
#[test]
fn every_branch_gives_the_same_node_its_own_inode() {
    let path = Path::new("/src/lib.rs");
    let node_id = 42;
    let branches = std::iter::once(BranchId(0)).chain((0..64).map(|bit| BranchId(1u64 << bit)));
    let mut owners: HashMap<u64, BranchId> = HashMap::new();
    for branch in branches {
        let inode = generate_inode(branch, path, node_id);
        if let Some(other) = owners.insert(inode, branch) {
            panic!("branches {other:?} and {branch:?} share inode {inode:#x} for one node");
        }
    }
    assert_eq!(owners.len(), 65);
}
