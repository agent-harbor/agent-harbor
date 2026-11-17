// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Prefix index for hexadecimal identifiers (git commits, session ids).
//!
//! An abbreviated id is any prefix of a full id of at least `min_nibbles`
//! digits (CLK-AREQ2: commits "in long and short form", short session ids).
//! Every id is filed under its first `min_nibbles` digits, so a lookup is one
//! hash probe on that fixed-length key followed by a walk of the bucket, whose
//! expected size is `entries / 16^min_nibbles` (for a million commits keyed
//! on 7 digits, 1 000 000 / 268 435 456 ≈ 0.004). The decision therefore
//! costs the same whatever the number of registered ids (CLK-AREQ5), unlike a
//! sorted array, whose binary search grows with `log2(entries)` and touches a
//! cache line per step; `benches/registry_lookup.rs` measures both.
//!
//! Ids are stored as packed bytes (20 for SHA-1 commits, 32 for SHA-256, 16
//! for a UUID), so a million commits take 20 MB of id storage. The slot of a
//! removed id is reused by the next insertion, so the storage follows the
//! number of ids present, not the number ever inserted: a repository whose
//! history is rewritten again and again (rebases, pruned branches) removes as
//! many commits as it adds.

use std::collections::HashMap;

use crate::exact::Postings;

/// Longest id the index accepts, in hex digits (a SHA-256 object name).
pub const MAX_NIBBLES: usize = 64;

/// Why an id could not be inserted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HexIndexError {
    /// The id's length differs from the index's id width.
    WrongWidth { expected: usize, got: usize },
}

impl std::fmt::Display for HexIndexError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HexIndexError::WrongWidth { expected, got } => {
                write!(
                    f,
                    "id is {got} bytes long, the index holds {expected}-byte ids"
                )
            }
        }
    }
}

impl std::error::Error for HexIndexError {}

/// A hexadecimal token parsed into digits (case-insensitive).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HexToken {
    nibbles: [u8; MAX_NIBBLES],
    len: u8,
}

impl HexToken {
    /// Parse `text`, which must be 1 to [`MAX_NIBBLES`] hex digits and
    /// nothing else.
    pub fn parse(text: &str) -> Option<Self> {
        let bytes = text.as_bytes();
        if bytes.is_empty() || bytes.len() > MAX_NIBBLES {
            return None;
        }
        let mut nibbles = [0u8; MAX_NIBBLES];
        for (slot, byte) in nibbles.iter_mut().zip(bytes) {
            *slot = hex_value(*byte)?;
        }
        Some(Self {
            nibbles,
            len: bytes.len() as u8,
        })
    }

    /// Parse the digits of `text`, skipping `-` (the separators of a UUID's
    /// canonical text form). The caller checks where the separators sit.
    pub fn parse_skipping_dashes(text: &str) -> Option<Self> {
        let mut nibbles = [0u8; MAX_NIBBLES];
        let mut len = 0usize;
        for byte in text.bytes() {
            if byte == b'-' {
                continue;
            }
            if len == MAX_NIBBLES {
                return None;
            }
            nibbles[len] = hex_value(byte)?;
            len += 1;
        }
        if len == 0 {
            return None;
        }
        Some(Self {
            nibbles,
            len: len as u8,
        })
    }

    /// The digits of a full id given as bytes.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.is_empty() || bytes.len() * 2 > MAX_NIBBLES {
            return None;
        }
        let mut nibbles = [0u8; MAX_NIBBLES];
        for (i, byte) in bytes.iter().enumerate() {
            nibbles[2 * i] = byte >> 4;
            nibbles[2 * i + 1] = byte & 0x0f;
        }
        Some(Self {
            nibbles,
            len: (bytes.len() * 2) as u8,
        })
    }

    /// Number of digits.
    pub fn len(&self) -> usize {
        self.len as usize
    }

    /// Always false: a parsed token has at least one digit.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Digit `i` (0..=15); `i < self.len()`.
    pub fn digit(&self, i: usize) -> u8 {
        self.digits()[i]
    }

    fn digits(&self) -> &[u8] {
        &self.nibbles[..self.len as usize]
    }

    /// The first `n` digits packed into a `u32` (`n <= 8`).
    fn key(&self, n: usize) -> u32 {
        self.nibbles[..n].iter().fold(0u32, |acc, d| (acc << 4) | u32::from(*d))
    }
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Hexadecimal ids of one fixed width, found by any prefix of at least
/// `min_nibbles` digits.
#[derive(Clone, Debug)]
pub struct HexPrefixIndex {
    width: usize,
    min_nibbles: usize,
    /// `width` bytes per slot. A removed id's slot goes to `free` and is
    /// reused by the next insertion.
    ids: Vec<u8>,
    live: Vec<bool>,
    live_count: usize,
    /// Slots of removed ids, reused before the arrays grow.
    free: Vec<u32>,
    by_prefix: HashMap<u32, Postings, ahash::RandomState>,
}

impl HexPrefixIndex {
    /// An index of `width`-byte ids found by prefixes of at least
    /// `min_nibbles` digits.
    ///
    /// # Panics
    ///
    /// When `min_nibbles` is 0 or above 8 (the bucket key is a `u32`), or
    /// longer than an id, or `width` exceeds [`MAX_NIBBLES`] / 2: these are
    /// programming errors in the caller's constants, not input errors.
    pub fn new(width: usize, min_nibbles: usize) -> Self {
        assert!(
            (1..=8).contains(&min_nibbles),
            "min_nibbles must be 1..=8, got {min_nibbles}"
        );
        assert!(
            width >= 1 && width * 2 <= MAX_NIBBLES && min_nibbles <= width * 2,
            "width {width} cannot hold {min_nibbles}-digit prefixes"
        );
        Self {
            width,
            min_nibbles,
            ids: Vec::new(),
            live: Vec::new(),
            live_count: 0,
            free: Vec::new(),
            by_prefix: HashMap::default(),
        }
    }

    /// Bytes per id.
    pub fn width(&self) -> usize {
        self.width
    }

    /// The shortest prefix the index answers.
    pub fn min_nibbles(&self) -> usize {
        self.min_nibbles
    }

    /// Reserve room for `additional` more ids.
    pub fn reserve(&mut self, additional: usize) {
        let additional = additional.saturating_sub(self.free.len());
        self.ids.reserve(additional * self.width);
        self.live.reserve(additional);
        self.by_prefix.reserve(additional);
    }

    /// Insert a full id. Returns its slot; inserting an id already present
    /// returns the existing slot. A slot freed by [`Self::remove`] is reused
    /// before the index grows.
    pub fn insert(&mut self, id: &[u8]) -> Result<u32, HexIndexError> {
        if id.len() != self.width {
            return Err(HexIndexError::WrongWidth {
                expected: self.width,
                got: id.len(),
            });
        }
        let token = HexToken::from_bytes(id).expect("width checked against MAX_NIBBLES");
        let key = token.key(self.min_nibbles);
        if let Some(postings) = self.by_prefix.get(&key) {
            if let Some(&slot) = postings.as_slice().iter().find(|&&s| self.id(s) == Some(id)) {
                return Ok(slot);
            }
        }
        let slot = match self.free.pop() {
            Some(slot) => {
                let start = slot as usize * self.width;
                self.ids[start..start + self.width].copy_from_slice(id);
                self.live[slot as usize] = true;
                slot
            }
            None => {
                let slot = u32::try_from(self.live.len()).expect("more than u32::MAX hex ids");
                self.ids.extend_from_slice(id);
                self.live.push(true);
                slot
            }
        };
        self.live_count += 1;
        match self.by_prefix.get_mut(&key) {
            Some(postings) => {
                postings.add(slot);
            }
            None => {
                self.by_prefix.insert(key, Postings::One([slot]));
            }
        }
        Ok(slot)
    }

    /// Remove the id in `slot`. Returns whether it was present. The slot is
    /// reused by a later insertion.
    pub fn remove(&mut self, slot: u32) -> bool {
        let Some(id) = self.id(slot) else {
            return false;
        };
        let key = HexToken::from_bytes(id).expect("stored ids fit").key(self.min_nibbles);
        if let Some(postings) = self.by_prefix.get_mut(&key) {
            if postings.remove(slot).is_none() {
                self.by_prefix.remove(&key);
            }
        }
        self.live[slot as usize] = false;
        self.live_count -= 1;
        self.free.push(slot);
        true
    }

    /// Number of slots allocated (present ids plus free slots): what the
    /// index's id storage holds, which a removal does not shrink but a later
    /// insertion reuses.
    pub fn capacity_slots(&self) -> usize {
        self.live.len()
    }

    /// The full id in `slot`, when it is present.
    pub fn id(&self, slot: u32) -> Option<&[u8]> {
        let index = slot as usize;
        if !*self.live.get(index)? {
            return None;
        }
        Some(&self.ids[index * self.width..(index + 1) * self.width])
    }

    /// Append to `out` the slots of every id that `token` is a prefix of.
    /// A token shorter than `min_nibbles` or longer than an id matches
    /// nothing.
    pub fn lookup(&self, token: &HexToken, out: &mut Vec<u32>) {
        self.lookup_each(token, |slot| out.push(slot));
    }

    /// Call `found` with the slot of every id that `token` is a prefix of
    /// (the allocation-free form of [`Self::lookup`]).
    pub fn lookup_each(&self, token: &HexToken, mut found: impl FnMut(u32)) {
        if token.len() < self.min_nibbles || token.len() > self.width * 2 {
            return;
        }
        let Some(postings) = self.by_prefix.get(&token.key(self.min_nibbles)) else {
            return;
        };
        for &slot in postings.as_slice() {
            let id = &self.ids[slot as usize * self.width..(slot as usize + 1) * self.width];
            if starts_with_digits(id, token.digits()) {
                found(slot);
            }
        }
    }

    /// Number of ids present.
    pub fn len(&self) -> usize {
        self.live_count
    }

    /// Whether no id is present.
    pub fn is_empty(&self) -> bool {
        self.live_count == 0
    }
}

/// Whether the hex digits of `id` start with `digits`.
fn starts_with_digits(id: &[u8], digits: &[u8]) -> bool {
    digits.iter().enumerate().all(|(i, digit)| {
        let byte = id[i / 2];
        let nibble = if i % 2 == 0 { byte >> 4 } else { byte & 0x0f };
        nibble == *digit
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(hex: &str) -> Vec<u8> {
        (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect()
    }

    fn found(index: &HexPrefixIndex, token: &str) -> Vec<u32> {
        let mut out = Vec::new();
        index.lookup(&HexToken::parse(token).unwrap(), &mut out);
        out
    }

    const A: &str = "3f9a2c1d0e5b7a8c9d0e1f2a3b4c5d6e7f8a9b0c";
    const B: &str = "3f9a2c1ffffffffffffffffffffffffffffffff0";
    const C: &str = "0000000000000000000000000000000000000001";

    #[test]
    fn full_short_ambiguous_and_unknown() {
        let mut index = HexPrefixIndex::new(20, 7);
        let a = index.insert(&id(A)).unwrap();
        let b = index.insert(&id(B)).unwrap();
        let c = index.insert(&id(C)).unwrap();
        assert_eq!(found(&index, A), vec![a]);
        assert_eq!(found(&index, &A.to_uppercase()), vec![a]);
        assert_eq!(found(&index, "3f9a2c1d"), vec![a]);
        // A 7-digit prefix shared by A and B names both.
        let mut both = found(&index, "3f9a2c1");
        both.sort_unstable();
        assert_eq!(both, vec![a, b]);
        assert_eq!(found(&index, "0000000"), vec![c]);
        // Shorter than the minimum: never a match, even though it is a prefix.
        assert!(found(&index, "3f9a2c").is_empty());
        // Hex-looking word that is no commit.
        assert!(found(&index, "deadbeef").is_empty());
        // Longer than an id.
        assert!(found(&index, &format!("{A}0")).is_empty());
    }

    #[test]
    fn insert_is_idempotent_and_removal_is_visible() {
        let mut index = HexPrefixIndex::new(20, 7);
        let a = index.insert(&id(A)).unwrap();
        assert_eq!(index.insert(&id(A)).unwrap(), a);
        assert_eq!(index.len(), 1);
        assert!(index.remove(a));
        assert!(!index.remove(a));
        assert!(found(&index, A).is_empty());
        assert!(index.id(a).is_none());
        // The freed slot is reused, so storage follows the ids present.
        let again = index.insert(&id(A)).unwrap();
        assert_eq!(again, a);
        assert_eq!(found(&index, "3f9a2c1d"), vec![again]);
    }

    #[test]
    fn storage_does_not_grow_as_ids_are_replaced() {
        // A history rewritten many times: each round removes every commit and
        // adds as many new ones. The slots allocated stay at one round's size.
        let mut index = HexPrefixIndex::new(20, 7);
        let mut slots = Vec::new();
        for round in 0u8..50 {
            for slot in slots.drain(..) {
                assert!(index.remove(slot));
            }
            for n in 0u8..10 {
                let mut bytes = [0u8; 20];
                bytes[0] = round;
                bytes[1] = n;
                bytes[19] = 0xaa;
                slots.push(index.insert(&bytes).unwrap());
            }
            assert_eq!(index.len(), 10);
            assert_eq!(index.capacity_slots(), 10, "round {round}");
        }
        // The ids present are exactly the last round's, each found again.
        for (n, slot) in slots.iter().enumerate() {
            let mut bytes = [0u8; 20];
            bytes[0] = 49;
            bytes[1] = n as u8;
            bytes[19] = 0xaa;
            assert_eq!(index.id(*slot), Some(&bytes[..]));
            let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
            assert_eq!(found(&index, &hex[..7]).len(), 1, "{hex}");
        }
    }

    #[test]
    fn wrong_width_is_refused() {
        let mut index = HexPrefixIndex::new(16, 8);
        assert_eq!(
            index.insert(&id(A)),
            Err(HexIndexError::WrongWidth {
                expected: 16,
                got: 20
            })
        );
    }

    #[test]
    fn parse_rejects_non_hex_and_skips_dashes_only_when_asked() {
        assert!(HexToken::parse("3f9a2g1").is_none());
        assert!(HexToken::parse("").is_none());
        assert!(HexToken::parse("1b2c3d4e-5f6a").is_none());
        assert_eq!(
            HexToken::parse_skipping_dashes("1b2c3d4e-5f6a").unwrap().len(),
            12
        );
    }
}
