// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Exact-key index: a normalized token maps to the entries it names.
//!
//! One hash probe per lookup, whatever the number of keys, which is the
//! constant-time decision CLK-AREQ5 requires for kinds looked up by their whole
//! (normalized) spelling. A key may name several entries (a bare `M6` defined
//! in several milestone files, `lib.rs` in several directories): those are
//! the candidates CLK-AREQ2 offers as a choice.

use std::collections::HashMap;

/// The entries one key names: inline for the common single-entry case, so an
/// index of a hundred thousand mostly unique keys allocates no list per key.
#[derive(Clone, Debug)]
pub(crate) enum Postings {
    One([u32; 1]),
    Many(Vec<u32>),
}

impl Postings {
    pub(crate) fn as_slice(&self) -> &[u32] {
        match self {
            Postings::One(one) => one,
            Postings::Many(many) => many,
        }
    }

    /// Add `slot` unless present. Returns whether it was added.
    pub(crate) fn add(&mut self, slot: u32) -> bool {
        if self.as_slice().contains(&slot) {
            return false;
        }
        match self {
            Postings::One([first]) => *self = Postings::Many(vec![*first, slot]),
            Postings::Many(many) => many.push(slot),
        }
        true
    }

    /// Remove `slot`. Returns `None` when no slot remains (the caller drops
    /// the key), otherwise whether `slot` was present.
    pub(crate) fn remove(&mut self, slot: u32) -> Option<bool> {
        match self {
            Postings::One([only]) => {
                if *only == slot {
                    None
                } else {
                    Some(false)
                }
            }
            Postings::Many(many) => {
                let before = many.len();
                many.retain(|s| *s != slot);
                let removed = many.len() != before;
                match many.as_slice() {
                    [] => None,
                    [single] => {
                        *self = Postings::One([*single]);
                        Some(removed)
                    }
                    _ => Some(removed),
                }
            }
        }
    }
}

/// Normalized token → slots of the entries it names.
#[derive(Clone, Debug, Default)]
pub struct ExactIndex {
    map: HashMap<Box<str>, Postings, ahash::RandomState>,
}

impl ExactIndex {
    /// An empty index.
    pub fn new() -> Self {
        Self::default()
    }

    /// Record that `key` names `slot`. Idempotent.
    pub fn insert(&mut self, key: &str, slot: u32) {
        if let Some(postings) = self.map.get_mut(key) {
            postings.add(slot);
        } else {
            self.map.insert(key.into(), Postings::One([slot]));
        }
    }

    /// Forget that `key` names `slot`. Returns whether it did.
    pub fn remove(&mut self, key: &str, slot: u32) -> bool {
        let Some(postings) = self.map.get_mut(key) else {
            return false;
        };
        match postings.remove(slot) {
            None => {
                self.map.remove(key);
                true
            }
            Some(removed) => removed,
        }
    }

    /// The slots `key` names, in insertion order; empty when it names none.
    pub fn get(&self, key: &str) -> &[u32] {
        self.map.get(key).map(Postings::as_slice).unwrap_or(&[])
    }

    /// Number of distinct keys.
    pub fn len(&self) -> usize {
        self.map.len()
    }

    /// Whether the index holds no key.
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_one_many_and_removal() {
        let mut index = ExactIndex::new();
        assert!(index.get("M6").is_empty());
        index.insert("M6", 1);
        assert_eq!(index.get("M6"), &[1]);
        index.insert("M6", 2);
        index.insert("M6", 2);
        assert_eq!(index.get("M6"), &[1, 2]);
        assert!(index.remove("M6", 1));
        assert_eq!(index.get("M6"), &[2]);
        assert!(!index.remove("M6", 7));
        assert!(index.remove("M6", 2));
        assert!(index.get("M6").is_empty());
        assert!(index.is_empty());
    }

    #[test]
    fn keys_are_exact() {
        let mut index = ExactIndex::new();
        index.insert("src/lib.rs", 0);
        assert!(index.get("src/lib.r").is_empty());
        assert!(index.get("SRC/lib.rs").is_empty());
        assert_eq!(index.len(), 1);
    }
}
