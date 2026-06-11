// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Deterministic per-fire jitter (Phase S.3).
//!
//! `apply_jitter(spec_id, base, jitter_secs)` adds a stable
//! deterministic offset in the range
//! `[-jitter_secs/2, +jitter_secs/2]` to `base`, derived from a
//! `siphash(spec_id, base.timestamp())`.
//!
//! Determinism is load-bearing: two callers computing the same fire
//! must produce the same jittered timestamp so multi-host
//! coordination via the `(scheduled_task_id, fire_at)` UNIQUE index
//! does not race.

use std::hash::Hasher;

use chrono::{DateTime, Duration, Utc};
use siphasher::sip::SipHasher13;

/// Apply a stable per-(id, base) jitter to `base`.
///
/// `jitter_secs = 0` returns `base` unchanged.  Otherwise the offset
/// is uniformly distributed in `[-jitter_secs/2, +jitter_secs/2]`.
pub fn apply_jitter(spec_id: &str, base: DateTime<Utc>, jitter_secs: u32) -> DateTime<Utc> {
    if jitter_secs == 0 {
        return base;
    }
    // Stable seed: siphash(spec_id, base.timestamp()).  Siphash is
    // designed for keyed hashing of short messages and is stable
    // across releases of `siphasher`.  The two key halves are
    // arbitrary but fixed (do NOT change them — that would break
    // determinism for already-scheduled fires).
    let mut h = SipHasher13::new_with_keys(SIP_KEY_0, SIP_KEY_1);
    h.write(spec_id.as_bytes());
    h.write_i64(base.timestamp());
    let digest = h.finish();
    let span = jitter_secs as i64 + 1; // [-N/2, +N/2] inclusive → span of N+1.
    let half = jitter_secs as i64 / 2;
    let offset = (digest as i64).rem_euclid(span) - half;
    base + Duration::seconds(offset)
}

/// Stable siphash keys (arbitrary but fixed).  Once persisted they
/// must not change -- that would break determinism for already-
/// scheduled fires.
const SIP_KEY_0: u64 = 0xCEDD_517E_D5EE_DABC;
const SIP_KEY_1: u64 = 0x4A11_77E5_BADB_ABE5;

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn base() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 6, 11, 12, 0, 0).unwrap()
    }

    #[test]
    fn zero_jitter_returns_base() {
        let b = base();
        assert_eq!(apply_jitter("task-1", b, 0), b);
    }

    #[test]
    fn same_inputs_same_offset() {
        let b = base();
        let a = apply_jitter("task-1", b, 600);
        let b2 = apply_jitter("task-1", b, 600);
        assert_eq!(a, b2, "deterministic per (id, base, jitter) tuple");
    }

    #[test]
    fn different_ids_different_offsets() {
        let b = base();
        let a = apply_jitter("task-1", b, 600);
        let c = apply_jitter("task-2", b, 600);
        assert_ne!(
            a, c,
            "different spec_id should generally produce different offsets",
        );
    }

    #[test]
    fn offset_within_bounds() {
        let b = base();
        for id in ["a", "b", "c", "long-uuid-shaped-id-0123-4567-89ab-cdef"] {
            let j = apply_jitter(id, b, 600);
            let diff = (j - b).num_seconds().abs();
            assert!(diff <= 600, "offset {diff} for {id} exceeds bound");
        }
    }
}
