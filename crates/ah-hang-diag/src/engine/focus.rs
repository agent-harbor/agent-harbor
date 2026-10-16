// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which process of a command's tree the hang is in.
//!
//! The command's own pid is often only a wrapper — a shell, `npm`, `make` —
//! blocked waiting for a child that is the one actually stuck. L0 classifies
//! each process of the tree (bounded), and the focus is the process with the
//! most confident classification; among equally confident ones the deepest
//! leaf wins, because a parent blocked in `wait4` usually inherits whatever
//! its child is doing (`bash -c cat` reads like a terminal wait in both
//! processes, but only `cat` holds the read).

use ah_proc_inspect::ProcessInfo;

use crate::category::BlockedCategory;
use crate::classification::Classification;

/// One process of the tree with its L0 classification.
#[derive(Debug, Clone)]
pub(crate) struct Candidate {
    pub(crate) pid: u32,
    pub(crate) depth: usize,
    pub(crate) is_leaf: bool,
    pub(crate) classification: Classification,
}

/// Depth of each process in `tree` (root first, as
/// `ProcessInspector::get_process_tree` returns it) and whether it is a leaf.
pub(crate) fn shape(tree: &[ProcessInfo]) -> Vec<(u32, usize, bool)> {
    let Some(root) = tree.first() else {
        return Vec::new();
    };
    tree.iter()
        .map(|process| {
            let mut depth = 0;
            let mut current = process.clone();
            // Walk up the ppid chain inside the tree (bounded by its size).
            while current.pid != root.pid && depth <= tree.len() {
                match tree.iter().find(|p| p.pid == current.ppid) {
                    Some(parent) => {
                        depth += 1;
                        current = parent.clone();
                    }
                    None => break,
                }
            }
            let is_leaf =
                !tree.iter().any(|other| other.ppid == process.pid && other.pid != process.pid);
            (process.pid, depth, is_leaf)
        })
        .collect()
}

/// The candidate the diagnosis should focus on.
pub(crate) fn select(candidates: &[Candidate]) -> Option<&Candidate> {
    candidates.iter().max_by(|a, b| {
        let weight = |c: &Candidate| {
            // An Unknown reading never outranks a categorised one.
            let known = c.classification.category != BlockedCategory::Unknown;
            (known, c.classification.confidence)
        };
        let (a_known, a_conf) = weight(a);
        let (b_known, b_conf) = weight(b);
        a_known
            .cmp(&b_known)
            .then(a_conf.partial_cmp(&b_conf).unwrap_or(std::cmp::Ordering::Equal))
            .then(a.is_leaf.cmp(&b.is_leaf))
            .then(a.depth.cmp(&b.depth))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(pid: u32, ppid: u32) -> ProcessInfo {
        let mut info = ProcessInfo::new(pid);
        info.ppid = ppid;
        info
    }

    fn candidate(
        pid: u32,
        depth: usize,
        leaf: bool,
        category: BlockedCategory,
        confidence: f32,
    ) -> Candidate {
        Candidate {
            pid,
            depth,
            is_leaf: leaf,
            classification: Classification::new(category, confidence),
        }
    }

    #[test]
    fn depth_and_leaves_follow_the_ppid_chain() {
        let tree = vec![
            process(10, 1),
            process(11, 10),
            process(12, 11),
            process(13, 10),
        ];
        let shape = shape(&tree);
        assert_eq!(
            shape,
            vec![(10, 0, false), (11, 1, false), (12, 2, true), (13, 1, true)]
        );
    }

    #[test]
    fn a_tie_goes_to_the_deepest_leaf() {
        let candidates = vec![
            candidate(10, 0, false, BlockedCategory::Interactive, 0.6),
            candidate(12, 1, true, BlockedCategory::Interactive, 0.6),
        ];
        assert_eq!(select(&candidates).map(|c| c.pid), Some(12));
    }

    #[test]
    fn a_confident_reading_outranks_a_vague_one_and_unknown_never_wins() {
        let candidates = vec![
            candidate(10, 0, false, BlockedCategory::Unknown, 0.9),
            candidate(11, 1, true, BlockedCategory::BusyLoop, 0.5),
            candidate(12, 1, true, BlockedCategory::Network, 0.85),
        ];
        assert_eq!(select(&candidates).map(|c| c.pid), Some(12));
    }
}
