// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **accessibility pipeline's** record format: a focused-window tree,
//! reduced to what the archive keeps (SAA-AREQ3, "text first": roles, names,
//! text and bounds), stored on change as a full snapshot or as a delta
//! against the previous one.
//!
//! A capture loop hands each focused-window tree to
//! [`SnapshotDiffer::observe`] (the SDS14 benchmark polls GuiAssert's
//! `tree --focused`; an SDS15 snapshot's tree has its secure fields
//! removed already). An unchanged tree stores nothing. A changed one stores
//! the nodes that were added or changed and the paths that were removed,
//! and a full snapshot is stored at least every `full_interval_ms`, so a
//! reader never needs more than one full snapshot and the deltas after
//! it — the same bound the pixel pipeline's keyframe interval gives.
//!
//! Records are JSON compressed with zstd (level [`ZSTD_LEVEL`]); the bytes the
//! SDS14 report counts are those compressed bytes. Moved here from the
//! benchmark by SDS15 so the archive and the benchmark share one format.

use std::collections::BTreeMap;

use ah_desktop_guiassert::contract::Node;
use serde::{Deserialize, Serialize};

/// zstd level for text records: the library default, a balance the archive
/// would also pick for a write path that runs continuously.
pub const ZSTD_LEVEL: i32 = 3;

/// The states worth keeping: they change what a reader of the archive would
/// conclude about the screen. Transient states (`focusable`, `visible`, …)
/// are dropped, so a repaint does not look like a change.
const KEPT_STATES: &[&str] = &[
    "focused", "selected", "checked", "pressed", "expanded", "disabled", "modal",
];

/// One node, reduced.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlatNode {
    pub path: String,
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The node's text, or its value when it has no text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bounds: Option<[i64; 4]>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub states: Vec<String>,
}

fn non_empty(value: &Option<String>) -> Option<String> {
    value.as_ref().filter(|s| !s.is_empty()).cloned()
}

/// Flatten `root` into its nodes by path. A protected field (`text` and
/// `value` both `null`, GuiAssert C3) keeps its role and name only.
pub fn flatten(root: &Node) -> BTreeMap<String, FlatNode> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        out.insert(node.path.clone(), reduce(node));
        stack.extend(node.children.iter());
    }
    out
}

/// One node reduced to what the archive keeps (its children are not
/// visited).
pub fn reduce(node: &Node) -> FlatNode {
    let mut states: Vec<String> = node
        .states
        .iter()
        .filter(|s| KEPT_STATES.contains(&s.as_str()))
        .cloned()
        .collect();
    states.sort();
    FlatNode {
        path: node.path.clone(),
        role: node.role.clone(),
        name: non_empty(&node.name),
        text: non_empty(&node.text).or_else(|| non_empty(&node.value)),
        bounds: node.bounds,
        states,
    }
}

/// What the pipeline stores for one changed tree.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum SnapshotRecord {
    Full {
        t_ms: u64,
        nodes: Vec<FlatNode>,
    },
    Delta {
        t_ms: u64,
        changed: Vec<FlatNode>,
        removed: Vec<String>,
    },
}

impl SnapshotRecord {
    pub fn is_full(&self) -> bool {
        matches!(self, Self::Full { .. })
    }

    /// The stored bytes: JSON, zstd-compressed.
    pub fn encode(&self) -> std::io::Result<Vec<u8>> {
        let json = serde_json::to_vec(self).map_err(std::io::Error::other)?;
        zstd::encode_all(json.as_slice(), ZSTD_LEVEL)
    }

    pub fn decode(bytes: &[u8]) -> std::io::Result<Self> {
        let json = zstd::decode_all(bytes)?;
        serde_json::from_slice(&json).map_err(std::io::Error::other)
    }
}

/// Decides, tree by tree, what to store.
#[derive(Debug)]
pub struct SnapshotDiffer {
    full_interval_ms: u64,
    last: Option<BTreeMap<String, FlatNode>>,
    last_full_ms: Option<u64>,
}

impl SnapshotDiffer {
    pub fn new(full_interval_ms: u64) -> Self {
        Self {
            full_interval_ms,
            last: None,
            last_full_ms: None,
        }
    }

    /// The record for the tree seen at `t_ms`, or `None` when nothing the
    /// archive keeps has changed.
    pub fn observe(&mut self, t_ms: u64, root: &Node) -> Option<SnapshotRecord> {
        self.observe_flat(t_ms, flatten(root))
    }

    /// [`Self::observe`] over an already flattened tree.
    pub fn observe_flat(
        &mut self,
        t_ms: u64,
        nodes: BTreeMap<String, FlatNode>,
    ) -> Option<SnapshotRecord> {
        let record = match (&self.last, self.last_full_ms) {
            (Some(last), _) if *last == nodes => return None,
            (Some(last), Some(full_at)) if t_ms.saturating_sub(full_at) < self.full_interval_ms => {
                let changed: Vec<FlatNode> =
                    nodes.values().filter(|n| last.get(&n.path) != Some(*n)).cloned().collect();
                let removed: Vec<String> =
                    last.keys().filter(|p| !nodes.contains_key(*p)).cloned().collect();
                SnapshotRecord::Delta {
                    t_ms,
                    changed,
                    removed,
                }
            }
            _ => {
                self.last_full_ms = Some(t_ms);
                SnapshotRecord::Full {
                    t_ms,
                    nodes: nodes.values().cloned().collect(),
                }
            }
        };
        self.last = Some(nodes);
        Some(record)
    }
}

/// Rebuild the tree a sequence of records describes (the reader's side, used
/// to prove the deltas lose nothing).
pub fn replay(records: &[SnapshotRecord]) -> BTreeMap<String, FlatNode> {
    let mut state = BTreeMap::new();
    for record in records {
        match record {
            SnapshotRecord::Full { nodes, .. } => {
                state = nodes.iter().map(|n| (n.path.clone(), n.clone())).collect();
            }
            SnapshotRecord::Delta {
                changed, removed, ..
            } => {
                for path in removed {
                    state.remove(path);
                }
                for node in changed {
                    state.insert(node.path.clone(), node.clone());
                }
            }
        }
    }
    state
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(path: &str, role: &str, text: Option<&str>, children: Vec<Node>) -> Node {
        Node {
            path: path.into(),
            role: role.into(),
            native_role: role.into(),
            name: Some(format!("{role} name")),
            value: None,
            text: text.map(Into::into),
            description: None,
            bounds: Some([0, 0, 10, 10]),
            states: vec!["visible".into(), "focusable".into()],
            actions: Vec::new(),
            child_count: children.len() as i64,
            children,
        }
    }

    fn window(editor_text: &str, extra: bool) -> Node {
        let mut children = vec![node(
            "/app[1]/window[0]/text[0]",
            "text-area",
            Some(editor_text),
            vec![],
        )];
        if extra {
            children.push(node(
                "/app[1]/window[0]/dialog[0]",
                "dialog",
                Some("Saved"),
                vec![],
            ));
        }
        node(
            "/app[1]",
            "application",
            None,
            vec![node("/app[1]/window[0]", "window", None, children)],
        )
    }

    #[test]
    fn unchanged_trees_store_nothing_and_transient_states_are_ignored() {
        let mut differ = SnapshotDiffer::new(60_000);
        assert!(differ.observe(0, &window("hello", false)).unwrap().is_full());
        assert!(differ.observe(1_000, &window("hello", false)).is_none());
        let mut repainted = window("hello", false);
        repainted.children[0].states.push("showing".into());
        assert!(
            differ.observe(2_000, &repainted).is_none(),
            "a transient state is not a change"
        );
    }

    #[test]
    fn a_change_stores_only_the_changed_nodes() {
        let mut differ = SnapshotDiffer::new(60_000);
        differ.observe(0, &window("hello", false));
        match differ.observe(1_000, &window("hello world", true)).unwrap() {
            SnapshotRecord::Delta {
                changed, removed, ..
            } => {
                let paths: Vec<&str> = changed.iter().map(|n| n.path.as_str()).collect();
                assert_eq!(
                    paths,
                    ["/app[1]/window[0]/dialog[0]", "/app[1]/window[0]/text[0]"]
                );
                assert!(removed.is_empty());
            }
            other => panic!("expected a delta, got {other:?}"),
        }
        match differ.observe(2_000, &window("hello world", false)).unwrap() {
            SnapshotRecord::Delta {
                changed, removed, ..
            } => {
                assert!(changed.is_empty());
                assert_eq!(removed, ["/app[1]/window[0]/dialog[0]"]);
            }
            other => panic!("expected a delta, got {other:?}"),
        }
    }

    #[test]
    fn a_full_snapshot_is_stored_at_least_every_interval() {
        let mut differ = SnapshotDiffer::new(10_000);
        assert!(differ.observe(0, &window("a", false)).unwrap().is_full());
        assert!(!differ.observe(9_999, &window("b", false)).unwrap().is_full());
        assert!(differ.observe(10_000, &window("c", false)).unwrap().is_full());
        assert!(!differ.observe(11_000, &window("d", false)).unwrap().is_full());
    }

    #[test]
    fn replaying_the_records_rebuilds_the_last_tree() {
        let mut differ = SnapshotDiffer::new(5_000);
        let trees = [
            window("a", false),
            window("ab", true),
            window("ab", false),
            window("abc", true),
            window("abcd", true),
            window("abcde", false),
        ];
        let mut records = Vec::new();
        for (i, tree) in trees.iter().enumerate() {
            if let Some(r) = differ.observe(i as u64 * 2_000, tree) {
                let bytes = r.encode().unwrap();
                records.push(SnapshotRecord::decode(&bytes).unwrap());
            }
        }
        assert!(records.iter().filter(|r| r.is_full()).count() >= 2);
        assert_eq!(replay(&records), flatten(trees.last().unwrap()));
    }

    #[test]
    fn protected_fields_keep_no_text() {
        let mut secret = node(
            "/app[1]/window[0]/password-field[0]",
            "password-field",
            None,
            vec![],
        );
        secret.value = None;
        let flat = flatten(&secret);
        assert_eq!(flat.values().next().unwrap().text, None);
    }
}
