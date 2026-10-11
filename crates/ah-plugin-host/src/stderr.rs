// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Bounded stderr retention.
//!
//! A child's stderr is always drained (so a chatty child never blocks on a
//! full pipe), but only the most recent `stderr-max-bytes` are retained. The
//! tail is available to the owner on demand for bounded-log inspection; it is
//! never copied into health events.

use std::collections::VecDeque;

use crate::health::StderrStats;

/// The retained stderr tail plus counters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StderrTail {
    /// The most recent retained bytes (raw; may split a UTF-8 sequence).
    pub bytes: Vec<u8>,
    /// Volume counters.
    pub stats: StderrStats,
}

/// A byte ring that keeps the last `capacity` bytes.
#[derive(Debug)]
pub(crate) struct StderrRing {
    capacity: usize,
    bytes: VecDeque<u8>,
    total: u64,
    discarded: u64,
}

impl StderrRing {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            capacity,
            bytes: VecDeque::new(),
            total: 0,
            discarded: 0,
        }
    }

    pub(crate) fn push(&mut self, chunk: &[u8]) {
        let len = chunk.len() as u64;
        self.total = self.total.saturating_add(len);
        if chunk.len() >= self.capacity {
            self.discarded = self
                .discarded
                .saturating_add(self.bytes.len() as u64 + (chunk.len() - self.capacity) as u64);
            self.bytes.clear();
            self.bytes.extend(&chunk[chunk.len() - self.capacity..]);
            return;
        }
        let overflow = (self.bytes.len() + chunk.len()).saturating_sub(self.capacity);
        if overflow > 0 {
            self.bytes.drain(..overflow);
            self.discarded = self.discarded.saturating_add(overflow as u64);
        }
        self.bytes.extend(chunk);
    }

    pub(crate) fn stats(&self) -> StderrStats {
        StderrStats {
            retained_bytes: self.bytes.len() as u64,
            total_bytes: self.total,
            discarded_bytes: self.discarded,
        }
    }

    pub(crate) fn tail(&self) -> StderrTail {
        StderrTail {
            bytes: self.bytes.iter().copied().collect(),
            stats: self.stats(),
        }
    }
}
