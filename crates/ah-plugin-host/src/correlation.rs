// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Generation-scoped request correlation.
//!
//! Every child process generation owns its own [`PendingTable`]. Ids are
//! issued only when a request is actually written, are monotonic within the
//! generation and embed the generation number (`"<generation>:<sequence>"`).
//! A response is accepted only by the table of the generation that issued its
//! id, so a response produced by (or forged to look like it came from) an
//! older generation can never complete a request owned by the current one.
//!
//! Because sequences are monotonic, a response id can be classified without
//! remembering every completed id: a sequence below the next one that is no
//! longer pending was already answered (duplicate); anything at or above it was
//! never issued (unknown).

use std::collections::BTreeMap;
use std::fmt;

use serde_json::Value;

use crate::codec::ViolationKind;

/// A host-issued request id: `<generation>:<sequence>`, both decimal, with no
/// leading zeros. Sequences start at 1 in every generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RequestId {
    generation: u64,
    sequence: u64,
}

impl RequestId {
    /// The process generation that issued this id.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The sequence within the generation.
    pub fn sequence(&self) -> u64 {
        self.sequence
    }

    /// Parse the canonical rendering; anything else (leading zeros, signs,
    /// whitespace, non-strings) is rejected.
    pub fn parse_wire(id: &Value) -> Option<Self> {
        let text = id.as_str()?;
        let (generation, sequence) = text.split_once(':')?;
        let parse = |part: &str| -> Option<u64> {
            let canonical = !part.is_empty()
                && part.bytes().all(|byte| byte.is_ascii_digit())
                && (part == "0" || !part.starts_with('0'));
            canonical.then(|| part.parse().ok()).flatten()
        };
        Some(Self {
            generation: parse(generation)?,
            sequence: parse(sequence)?,
        })
    }
}

impl fmt::Display for RequestId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.generation, self.sequence)
    }
}

/// Outstanding requests of one process generation.
#[derive(Debug)]
pub struct PendingTable<T> {
    generation: u64,
    next_sequence: u64,
    entries: BTreeMap<u64, T>,
}

impl<T> PendingTable<T> {
    /// An empty table for `generation`.
    pub fn new(generation: u64) -> Self {
        Self {
            generation,
            next_sequence: 1,
            entries: BTreeMap::new(),
        }
    }

    /// The generation this table correlates.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Issue the next id for `entry` (called when the request is written).
    pub fn issue(&mut self, entry: T) -> RequestId {
        let sequence = self.next_sequence;
        self.next_sequence += 1;
        self.entries.insert(sequence, entry);
        RequestId {
            generation: self.generation,
            sequence,
        }
    }

    /// Correlate a response's wire id, removing and returning its entry.
    pub fn resolve(&mut self, wire_id: &Value) -> Result<(RequestId, T), ViolationKind> {
        let Some(id) = RequestId::parse_wire(wire_id) else {
            return Err(ViolationKind::UnknownResponseId);
        };
        if id.generation < self.generation {
            return Err(ViolationKind::StaleGenerationResponse);
        }
        if id.generation > self.generation || id.sequence == 0 || id.sequence >= self.next_sequence
        {
            return Err(ViolationKind::UnknownResponseId);
        }
        match self.entries.remove(&id.sequence) {
            Some(entry) => Ok((id, entry)),
            None => Err(ViolationKind::DuplicateResponseId),
        }
    }

    /// The entry for an outstanding id, if still pending.
    pub fn get_mut(&mut self, id: RequestId) -> Option<&mut T> {
        if id.generation != self.generation {
            return None;
        }
        self.entries.get_mut(&id.sequence)
    }

    /// Outstanding requests.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether nothing is outstanding.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Remove every outstanding entry (the generation ended).
    pub fn drain(&mut self) -> Vec<(RequestId, T)> {
        let generation = self.generation;
        std::mem::take(&mut self.entries)
            .into_iter()
            .map(|(sequence, entry)| {
                (
                    RequestId {
                        generation,
                        sequence,
                    },
                    entry,
                )
            })
            .collect()
    }
}
