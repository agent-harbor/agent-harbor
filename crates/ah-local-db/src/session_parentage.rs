// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Who spawned a session, in the one encoding the ledger stores it in.
//!
//! ## Why this is a type and not a `Vec<String>`
//!
//! `sessions.parent_session_ids` is a JSON array in a `TEXT` column, and until
//! this module existed every writer encoded it for itself: the REST server's
//! durable store did `serde_json::to_string(&ids)`, and `ah review`'s registrar
//! did `serde_json::json!([run_id]).to_string()`. Two spellings of one fact is
//! how a query surface comes to answer correctly for sessions one path created
//! and wrongly for sessions the other did — which is exactly the drift
//! `specs/Auto-Daemonization.md` §"Implementation gap" item 3 asks the tree to
//! prevent by having "*one* resolution helper … *shared by every launching
//! command so their behaviour cannot drift apart*".
//!
//! ## Why `Detached` is a variant
//!
//! "This session has no parent" and "nobody filled the column in" are different
//! facts, and a `NULL` says both. [`SpawnParentage::Detached`] is a decision a
//! caller took and can be asserted on; it is what a spawn from outside any
//! session records, *by construction* rather than because a variable happened
//! to be unset. The TypeScript side states the same thing the same way
//! (`ah-lib/loops/spawn-parentage.ts`'s `SpawnOrigin`).
//!
//! ## Depth is not capped at one
//!
//! The ids recorded are the SPAWNER's, whoever that is. A spawner that is
//! itself a child records its own id, so a grandchild carries a two-level
//! chain. Nothing here flattens a chain to its root, because a flattened chain
//! is what made a live grandchild invisible while it shared a workspace clone
//! with its parent.

use crate::models::SessionRecord;

/// Who spawned a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpawnParentage {
    /// Spawned from outside any session. Parentless by decision.
    Detached,
    /// Spawned by these sessions, in the order the spawner named them.
    ///
    /// Plural because a session may also carry MERGE edges: a supervisor that
    /// must read every reviewer's verdict names all of them
    /// (`specs/Task-Orchestration-SDK.md` §"Loop driver patterns").
    SpawnedBy(Vec<String>),
}

impl SpawnParentage {
    /// The parentage of a session spawned by exactly one session.
    ///
    /// The common case, and the only one `ah review` has: a reviewer is a child
    /// of its run.
    #[must_use]
    pub fn of_spawner(spawner_session_id: impl Into<String>) -> Self {
        Self::SpawnedBy(vec![spawner_session_id.into()])
    }

    /// The parentage a list of ids describes.
    ///
    /// An empty list — and a list of nothing but blanks — is [`Self::Detached`]
    /// rather than `SpawnedBy(vec![])`, so there is only one representation of
    /// "no parent" to assert on and only one to read back. Blanks are dropped
    /// because the REST server refuses an empty parent id outright
    /// (`require_tenant_parent_sessions`), so storing one would record an edge
    /// no reader can follow.
    #[must_use]
    pub fn from_ids<S: AsRef<str>>(ids: &[S]) -> Self {
        let kept: Vec<String> = ids
            .iter()
            .map(|id| id.as_ref().trim())
            .filter(|id| !id.is_empty())
            .map(ToString::to_string)
            .collect();
        if kept.is_empty() {
            Self::Detached
        } else {
            Self::SpawnedBy(kept)
        }
    }

    /// The spawner ids, empty when detached.
    #[must_use]
    pub fn ids(&self) -> &[String] {
        match self {
            Self::Detached => &[],
            Self::SpawnedBy(ids) => ids,
        }
    }

    /// The `sessions.parent_session_ids` column value.
    ///
    /// `None` for [`Self::Detached`]: the column's own default for a session
    /// with no parent is `[]` (`DatabaseSessionStore`'s insert binds
    /// `unwrap_or("[]")`), so writing `Some("[]")` would be the same fact said a
    /// second way.
    #[must_use]
    pub fn encode(&self) -> Option<String> {
        match self {
            Self::Detached => None,
            // Infallible: a `Vec<String>` always serialises.
            Self::SpawnedBy(ids) => serde_json::to_string(ids).ok(),
        }
    }

    /// Read a stored column back.
    ///
    /// Tolerant on purpose — an unreadable or non-array value reads as
    /// [`Self::Detached`] rather than panicking a reader — because this is the
    /// side a `ah session children` query runs on, and a malformed row must not
    /// take out the whole answer. A row that *is* malformed shows up as a
    /// session with no parent, which is what it already looked like.
    #[must_use]
    pub fn decode(column: Option<&str>) -> Self {
        let Some(raw) = column else {
            return Self::Detached;
        };
        let Ok(serde_json::Value::Array(values)) = serde_json::from_str::<serde_json::Value>(raw)
        else {
            return Self::Detached;
        };
        let ids: Vec<String> = values
            .iter()
            .filter_map(|value| value.as_str().map(ToString::to_string))
            .collect();
        Self::from_ids(&ids)
    }

    /// Record this parentage on a session row being written.
    ///
    /// The one line a registrar that fills its record in steps calls, so no
    /// registrar spells the encoding itself: `ah review`'s reviewer
    /// registration. A registrar that builds its record as a single struct
    /// literal — the REST server's durable session store, its task-creation
    /// anchor row, `ah task`'s local launch row, and `ah review`'s blank
    /// record — names the column once and calls [`Self::encode`] in the field
    /// instead. Two call shapes, one encoding, which is the whole point:
    /// `encode` is where the column's spelling lives and nothing outside this
    /// type knows it.
    pub fn record_on(&self, record: &mut SessionRecord) {
        record.parent_session_ids = self.encode();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_single_spawner_encodes_as_a_one_element_array() {
        assert_eq!(
            SpawnParentage::of_spawner("run-1").encode().as_deref(),
            Some(r#"["run-1"]"#)
        );
    }

    #[test]
    fn detached_writes_no_column_rather_than_an_empty_array() {
        assert_eq!(SpawnParentage::Detached.encode(), None);
        assert!(SpawnParentage::Detached.ids().is_empty());
    }

    #[test]
    fn no_ids_and_blank_ids_are_both_detached() {
        let none: [&str; 0] = [];
        assert_eq!(SpawnParentage::from_ids(&none), SpawnParentage::Detached);
        assert_eq!(
            SpawnParentage::from_ids(&["", "   "]),
            SpawnParentage::Detached
        );
    }

    #[test]
    fn a_chain_round_trips_without_being_flattened() {
        // A grandchild names its own spawner, which is itself a child. The
        // encoding must not reduce that to the root.
        let parentage = SpawnParentage::of_spawner("child-1");
        let encoded = parentage.encode().expect("a spawned session encodes");
        assert_eq!(SpawnParentage::decode(Some(&encoded)), parentage);
    }

    #[test]
    fn merge_parents_keep_the_order_the_spawner_named_them_in() {
        let parentage = SpawnParentage::from_ids(&["reviewer-b", "reviewer-a"]);
        let encoded = parentage.encode().expect("merge parents encode");
        assert_eq!(encoded, r#"["reviewer-b","reviewer-a"]"#);
        assert_eq!(SpawnParentage::decode(Some(&encoded)), parentage);
    }

    #[test]
    fn an_unreadable_column_reads_as_detached_rather_than_panicking() {
        assert_eq!(SpawnParentage::decode(None), SpawnParentage::Detached);
        assert_eq!(
            SpawnParentage::decode(Some("not json")),
            SpawnParentage::Detached
        );
        assert_eq!(SpawnParentage::decode(Some("[]")), SpawnParentage::Detached);
        assert_eq!(
            SpawnParentage::decode(Some("{\"a\":1}")),
            SpawnParentage::Detached
        );
    }
}
