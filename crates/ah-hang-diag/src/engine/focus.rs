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

use std::collections::{HashMap, HashSet};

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
///
/// A process's depth is the number of ppid links from it up to the root, or —
/// for a process whose chain leaves the tree before reaching the root (its
/// parent exited between the reads) — up to the last ancestor inside the
/// tree.
///
/// Linear in the size of the tree (expected, over hash lookups): every depth
/// is resolved once and memoized, so a chain is walked once rather than once
/// per member. The tree is bounded only by the inspector's
/// `MAX_TREE_PROCESSES` (4096), and a fork-bomb-shaped chain of that size
/// must not turn one diagnosis into billions of steps on the engine's budget.
pub(crate) fn shape(tree: &[ProcessInfo]) -> Vec<(u32, usize, bool)> {
    let Some(root) = tree.first() else {
        return Vec::new();
    };
    // pid → index of its first occurrence (a pid listed twice — it cannot
    // be, but a racing read must not make this panic — is the first one).
    let mut index: HashMap<u32, usize> = HashMap::with_capacity(tree.len());
    for (position, process) in tree.iter().enumerate() {
        index.entry(process.pid).or_insert(position);
    }
    // Every pid that is some other process's parent is not a leaf.
    let parents: HashSet<u32> = tree
        .iter()
        .filter(|process| process.ppid != process.pid)
        .map(|process| process.ppid)
        .collect();

    // Depths, memoized: walk up from an unresolved process, pushing each
    // unresolved one on `path`, until reaching a process whose parent's depth
    // is known or a top (the root, a parent outside the tree, a self-parent,
    // or — impossible for a real tree, possible for a snapshot taken across
    // pid reuse — a ppid cycle); then assign the depths back down the path.
    let mut depth: Vec<Option<usize>> = vec![None; tree.len()];
    let mut on_path = vec![false; tree.len()];
    let mut path: Vec<usize> = Vec::new();
    for start in 0..tree.len() {
        if depth[start].is_some() {
            continue;
        }
        path.clear();
        let mut current = start;
        // The depth of the last process pushed on `path`.
        let mut next = loop {
            path.push(current);
            on_path[current] = true;
            let process = &tree[current];
            if process.pid == root.pid {
                break 0;
            }
            match index.get(&process.ppid) {
                Some(&parent) if parent != current => match depth[parent] {
                    Some(parent_depth) => break parent_depth + 1,
                    // A cycle: the walk is back on itself; this is its top.
                    None if on_path[parent] => break 0,
                    None => current = parent,
                },
                // The parent is not in the tree (or is the process itself).
                _ => break 0,
            }
        };
        for &position in path.iter().rev() {
            depth[position] = Some(next);
            on_path[position] = false;
            next += 1;
        }
    }

    tree.iter()
        .zip(depth)
        .map(|(process, depth)| {
            (
                process.pid,
                depth.unwrap_or(0),
                !parents.contains(&process.pid),
            )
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

    /// The shape of the largest tree the inspector returns
    /// (`MAX_TREE_PROCESSES`, a fork-bomb-shaped chain) is computed in linear
    /// time, whatever order the processes are listed in, and a ppid cycle (a
    /// snapshot taken across pid reuse) neither loops nor panics.
    ///
    /// The phase-1 implementation walked each process's ppid chain with a
    /// linear `find` and a clone per step — cubic for a chain: ~10^10 steps
    /// at 4096 processes, minutes of the diagnosis's 5 s budget.
    #[test]
    fn test_shape_is_linear_on_the_largest_tree() {
        const SIZE: u32 = 4096;
        // A chain 1000 → 1001 → … listed root first, then the same chain
        // listed leaf first (after the root), which defeats any reliance on
        // parents preceding children.
        let chain: Vec<ProcessInfo> =
            (0..SIZE).map(|i| process(1000 + i, if i == 0 { 1 } else { 999 + i })).collect();
        let mut reversed = vec![chain[0].clone()];
        reversed.extend(chain[1..].iter().rev().cloned());

        for (order, tree) in [("root first", &chain), ("leaf first", &reversed)] {
            let started = std::time::Instant::now();
            let shape = shape(tree);
            let took = started.elapsed();
            assert!(
                took < std::time::Duration::from_secs(2),
                "{order}: shaping a {SIZE}-process chain took {took:?}; it must be linear"
            );
            for (pid, depth, is_leaf) in shape {
                let expected = (pid - 1000) as usize;
                assert_eq!(depth, expected, "{order}: depth of pid {pid}");
                assert_eq!(
                    is_leaf,
                    pid == 1000 + SIZE - 1,
                    "{order}: leaf flag of {pid}"
                );
            }
        }

        // 20 → 21 → 22 → 21: a cycle below the root's subtree, and 30 whose
        // parent is not in the tree.
        let cyclic = vec![
            process(10, 1),
            process(21, 22),
            process(22, 21),
            process(30, 99),
            process(31, 30),
        ];
        let shape = shape(&cyclic);
        assert_eq!(shape.len(), 5);
        assert_eq!(shape[0], (10, 0, true));
        assert_eq!(
            shape[3],
            (30, 0, false),
            "a parent outside the tree makes a top"
        );
        assert_eq!(shape[4], (31, 1, true));
        assert!(
            shape[1].1 <= 1 && shape[2].1 <= 1,
            "a cycle is bounded: {shape:?}"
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
