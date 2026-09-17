// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Diagnostic counters for the overlay copy-up path.  Bumped by
//! `FsCore::copy_up_from_lower` on each materialisation so callers
//! (notably the `agentharborfs-microbench` binary) can confirm whether the
//! reflink fast path is firing or the byte-copy slow path is being
//! taken.  Process-wide atomics; cleared explicitly via `reset()`.
//!
//! Not part of any stable API — purely for introspection during
//! performance work.  Production callers should not depend on these.

use std::sync::atomic::{AtomicU64, Ordering};

static REFLINK_COUNT: AtomicU64 = AtomicU64::new(0);
static BYTE_COPY_COUNT: AtomicU64 = AtomicU64::new(0);

pub(crate) fn record_reflink() {
    REFLINK_COUNT.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn record_byte_copy() {
    BYTE_COPY_COUNT.fetch_add(1, Ordering::Relaxed);
}

/// Number of copy-up operations that took the reflink fast path
/// since process start (or the last `reset()`).
pub fn reflink_count() -> u64 {
    REFLINK_COUNT.load(Ordering::Relaxed)
}

/// Number of copy-up operations that fell back to the byte-copy
/// slow path since process start (or the last `reset()`).
pub fn byte_copy_count() -> u64 {
    BYTE_COPY_COUNT.load(Ordering::Relaxed)
}

/// Zero both counters.  Useful between microbench iterations to
/// isolate per-iteration measurements.
pub fn reset() {
    REFLINK_COUNT.store(0, Ordering::Relaxed);
    BYTE_COPY_COUNT.store(0, Ordering::Relaxed);
}
