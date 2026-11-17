// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The miss table: where tokens that resolved to nothing occurred, filed under
//! the keys they were looked up by.
//!
//! `specs/Clickable-Identifiers.md` § "Registry sources": an entry a source
//! adds while a session runs must be marked in text already shown, because
//! agents commonly name a file in a thought and then create it (CLK-AREQ1) and
//! marks must match what is displayed now (CLK-AREQ6). Re-annotating every
//! event and every line that left the screen on each addition would cost time
//! proportional to the session's length. Instead the annotation stage files
//! each missed token here under its [`RegistryKey`], and an addition probes the
//! table with each key the new entry registers
//! ([`crate::Registry::registered_keys`]): one hash probe per key, plus the
//! work of each hit.
//!
//! The table is bounded in bytes ([`MissTable::new`]); when an insertion
//! would exceed the bound, the oldest entries are dropped first, and an
//! identifier registered after that is not marked in the text they came from.

use std::collections::{HashMap, VecDeque};

use crate::registry::RegistryKey;

/// The bound the annotation stage uses: 16 MiB of keys and locations
/// (`specs/Clickable-Identifiers.md` § "Registry sources").
pub const DEFAULT_MISS_TABLE_BYTES: usize = 16 * 1024 * 1024;

/// What a miss-table entry records about where a token occurred. Its size
/// counts toward the table's bound.
pub trait MissLocation {
    /// Bytes the location occupies, including what it points to.
    fn size_bytes(&self) -> usize;
}

/// Missed tokens by key, oldest dropped first past a byte bound.
#[derive(Debug)]
pub struct MissTable<L> {
    /// Entries in insertion order; `None` once taken. The entry with sequence
    /// number `seq` is at `seq - first_seq`.
    entries: VecDeque<Option<(RegistryKey, L, usize)>>,
    first_seq: u64,
    /// Sequence numbers of the live entries of each key, oldest first.
    by_key: HashMap<RegistryKey, Vec<u64>, ahash::RandomState>,
    bytes: usize,
    max_bytes: usize,
    dropped: u64,
}

impl<L: MissLocation> MissTable<L> {
    /// An empty table that holds at most `max_bytes` of keys and locations.
    pub fn new(max_bytes: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            first_seq: 0,
            by_key: HashMap::default(),
            bytes: 0,
            max_bytes,
            dropped: 0,
        }
    }

    /// File `location` under `key`. An entry larger than the whole bound is
    /// not kept. Older entries are dropped until the new one fits.
    pub fn insert(&mut self, key: RegistryKey, location: L) {
        let size = key.size_bytes() + location.size_bytes() + ENTRY_OVERHEAD;
        if size > self.max_bytes {
            self.dropped += 1;
            return;
        }
        while self.bytes + size > self.max_bytes {
            if !self.drop_oldest() {
                break;
            }
        }
        let seq = self.first_seq + self.entries.len() as u64;
        self.by_key.entry(key.clone()).or_default().push(seq);
        self.entries.push_back(Some((key, location, size)));
        self.bytes += size;
    }

    /// Whether some live entry of `key` satisfies `same`: lets a caller skip
    /// filing a location already filed (a line annotated again after the
    /// registry changed).
    pub fn contains(&self, key: &RegistryKey, mut same: impl FnMut(&L) -> bool) -> bool {
        let Some(seqs) = self.by_key.get(key) else {
            return false;
        };
        seqs.iter().any(|seq| match self.entry(*seq) {
            Some((_, location, _)) => same(location),
            None => false,
        })
    }

    /// Remove and return every location filed under `key`, oldest first.
    pub fn take(&mut self, key: &RegistryKey) -> Vec<L> {
        let Some(seqs) = self.by_key.remove(key) else {
            return Vec::new();
        };
        let mut out = Vec::with_capacity(seqs.len());
        for seq in seqs {
            let index = (seq - self.first_seq) as usize;
            if let Some((_, location, size)) = self.entries.get_mut(index).and_then(Option::take) {
                self.bytes -= size;
                out.push(location);
            }
        }
        self.trim_front();
        out
    }

    /// Bytes held (keys, locations and per-entry overhead).
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// Number of live entries.
    pub fn len(&self) -> usize {
        self.by_key.values().map(Vec::len).sum()
    }

    /// Whether no entry is held.
    pub fn is_empty(&self) -> bool {
        self.by_key.is_empty()
    }

    /// Entries dropped to keep the bound, since the table was made.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    fn entry(&self, seq: u64) -> Option<&(RegistryKey, L, usize)> {
        let index = seq.checked_sub(self.first_seq)? as usize;
        self.entries.get(index)?.as_ref()
    }

    /// Drop the oldest live entry. Returns false when there is none.
    fn drop_oldest(&mut self) -> bool {
        self.trim_front();
        let Some(Some((key, _, size))) = self.entries.pop_front() else {
            return false;
        };
        let seq = self.first_seq;
        self.first_seq += 1;
        self.bytes -= size;
        self.dropped += 1;
        if let Some(seqs) = self.by_key.get_mut(&key) {
            // The oldest live entry of the table is the oldest of its key.
            if seqs.first() == Some(&seq) {
                seqs.remove(0);
            } else {
                seqs.retain(|s| *s != seq);
            }
            if seqs.is_empty() {
                self.by_key.remove(&key);
            }
        }
        true
    }

    /// Pop entries already taken from the front, so the deque does not keep
    /// their slots.
    fn trim_front(&mut self) {
        while matches!(self.entries.front(), Some(None)) {
            self.entries.pop_front();
            self.first_seq += 1;
        }
    }
}

/// Bytes counted per entry beyond its key and location: the deque slot, the
/// sequence number in its key's list and the list's share of the hash table.
const ENTRY_OVERHEAD: usize = 48;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::KeyTable;

    #[derive(Debug, PartialEq)]
    struct At(&'static str);

    impl MissLocation for At {
        fn size_bytes(&self) -> usize {
            self.0.len()
        }
    }

    fn key(text: &str) -> RegistryKey {
        RegistryKey::new(KeyTable::FileSuffix, text)
    }

    #[test]
    fn take_returns_every_location_of_a_key_once() {
        let mut table = MissTable::new(1 << 20);
        table.insert(key("a.rs"), At("line one"));
        table.insert(key("b.rs"), At("line two"));
        table.insert(key("a.rs"), At("line three"));
        assert!(table.contains(&key("a.rs"), |l| l.0 == "line three"));
        assert_eq!(
            table.take(&key("a.rs")),
            vec![At("line one"), At("line three")]
        );
        assert!(table.take(&key("a.rs")).is_empty());
        assert_eq!(table.len(), 1);
        assert_eq!(table.take(&key("b.rs")), vec![At("line two")]);
        assert!(table.is_empty());
        assert_eq!(table.bytes(), 0);
    }

    #[test]
    fn the_oldest_entries_are_dropped_past_the_bound() {
        let entry = key("x.rs").size_bytes() + "loc-0".len() + ENTRY_OVERHEAD;
        let mut table = MissTable::new(entry * 3);
        let locations = ["loc-0", "loc-1", "loc-2", "loc-3", "loc-4"];
        for (n, location) in locations.iter().enumerate() {
            table.insert(key(&format!("{n}.rs")[..4]), At(location));
        }
        assert!(table.bytes() <= entry * 3);
        assert_eq!(table.dropped(), 2);
        // The two oldest are gone, the three newest kept.
        assert!(table.take(&key("0.rs")).is_empty());
        assert!(table.take(&key("1.rs")).is_empty());
        assert_eq!(table.take(&key("4.rs")), vec![At("loc-4")]);
        assert_eq!(table.take(&key("2.rs")), vec![At("loc-2")]);
    }

    #[test]
    fn an_entry_larger_than_the_bound_is_not_kept() {
        let mut table = MissTable::new(8);
        table.insert(key("a.rs"), At("a location longer than the bound"));
        assert!(table.is_empty());
        assert_eq!(table.dropped(), 1);
    }
}
