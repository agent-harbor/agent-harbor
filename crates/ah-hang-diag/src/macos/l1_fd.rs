// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! macOS L1: classify from two snapshots (≤ 1 s).
//!
//! The [`ActivityDelta`] between an L0 snapshot and a second one taken a few
//! hundred milliseconds later separates the cases one snapshot cannot:
//!
//! - **CPU-bound with no kernel interaction** — at least
//!   [`BUSY_CPU_FRACTION`] of a CPU and fewer than [`QUIET_SYSCALL_RATE`]
//!   system calls per second: a user-space spin (`BusyLoop`, 0.8 — L2's stack
//!   stability is what makes it certain).
//! - **CPU-active with system calls** — working, not blocked.
//! - **Idle but waking up** — under [`IDLE_CPU_FRACTION`] of a CPU yet at
//!   least [`POLLING_SYSCALL_RATE`] system calls per second: a polling wait
//!   that sleeps between checks (`WaitingForEvent`, 0.6). It uses no CPU, so
//!   it is not a busy loop (`specs/Agent-Anti-Halting.md` § "What a busy
//!   loop is").
//! - **Fully quiescent** — no CPU and no system calls: the descriptor reading
//!   from L0 ([`super::l0_basic::blocked_reading`]) is confirmed across the
//!   interval and gains 0.05–0.1 of confidence.
//!
//! The descriptor inventory of the second snapshot is the one reported, so a
//! socket that moved from `SYN_SENT` to `ESTABLISHED` in between is not
//! misreported.

use crate::category::BlockedCategory;
use crate::classification::Classification;

use super::l0_basic::{blocked_reading, thread_entries};
use super::snapshot::{ActivityDelta, ProcessSnapshot};

/// CPU fraction (of one core) at or above which a process is busy.
pub const BUSY_CPU_FRACTION: f64 = 0.8;
/// System calls per second below which a busy process is not interacting
/// with the kernel.
pub const QUIET_SYSCALL_RATE: f64 = 20.0;
/// CPU fraction below which a process is idle.
pub const IDLE_CPU_FRACTION: f64 = 0.05;
/// System calls per second at or above which an idle process is polling.
pub const POLLING_SYSCALL_RATE: f64 = 5.0;
/// System calls per second below which an idle process is fully quiescent.
pub const QUIESCENT_SYSCALL_RATE: f64 = 1.0;

/// How a two-snapshot interval characterises the process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivityKind {
    /// Spinning in user space.
    Spinning,
    /// Busy with system calls — working.
    Working,
    /// Idle but waking periodically.
    Polling,
    /// Neither consuming CPU nor making system calls.
    Quiescent,
    /// Something in between.
    Ambiguous,
}

/// Characterise an interval.
pub fn activity_kind(delta: &ActivityDelta) -> ActivityKind {
    let cpu = delta.cpu_fraction();
    let rate = delta.syscall_rate();
    if cpu >= BUSY_CPU_FRACTION && rate < QUIET_SYSCALL_RATE {
        ActivityKind::Spinning
    } else if cpu >= 0.5 && rate >= QUIET_SYSCALL_RATE {
        ActivityKind::Working
    } else if cpu < IDLE_CPU_FRACTION && rate >= POLLING_SYSCALL_RATE {
        ActivityKind::Polling
    } else if cpu < IDLE_CPU_FRACTION && rate < QUIESCENT_SYSCALL_RATE {
        ActivityKind::Quiescent
    } else {
        ActivityKind::Ambiguous
    }
}

/// Classify the interval between `first` and `second`.
pub fn classify_interval(first: &ProcessSnapshot, second: &ProcessSnapshot) -> Classification {
    let delta = ActivityDelta::between(first, second);
    let observed = format!("over the interval the process used {}", delta.describe());
    match activity_kind(&delta) {
        ActivityKind::Spinning => Classification::new(BlockedCategory::BusyLoop, 0.8)
            .with_evidence(observed)
            .with_evidence(
                "CPU-bound without interacting with the kernel: a user-space spin (stack \
                 stability at L2 tells it from long computation)",
            )
            .with_threads(thread_entries(second, BlockedCategory::Unknown)),
        ActivityKind::Working => Classification::new(BlockedCategory::Unknown, 0.4)
            .with_evidence(observed)
            .with_evidence("busy and making system calls: working rather than blocked")
            .with_threads(thread_entries(second, BlockedCategory::Unknown)),
        ActivityKind::Polling => Classification::new(BlockedCategory::WaitingForEvent, 0.6)
            .with_evidence(observed)
            .with_evidence(
                "idle yet waking up repeatedly: a polling wait that sleeps between checks of a \
                 condition; it uses no CPU, so it is not a busy loop",
            )
            .with_threads(thread_entries(second, BlockedCategory::WaitingForEvent)),
        ActivityKind::Quiescent if second.all_threads_blocked() => {
            let (category, confidence, evidence) = blocked_reading(second);
            // The reading held across the whole interval with no CPU and no
            // system calls: nothing woke the process up in between.
            let confirmed = if category == BlockedCategory::Unknown {
                confidence
            } else {
                confidence + 0.1
            };
            Classification::new(category, confirmed.min(0.9))
                .with_evidence_list(evidence)
                .with_evidence(format!(
                    "{observed}: fully quiescent, nothing woke it in between"
                ))
                .with_threads(thread_entries(second, category))
        }
        ActivityKind::Quiescent | ActivityKind::Ambiguous => {
            let mut classification = super::l0_basic::classify_snapshot(second);
            classification.evidence.push(observed);
            classification
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn delta(cpu_ms: u64, syscalls: u64, interval_ms: u64) -> ActivityDelta {
        ActivityDelta {
            interval: Duration::from_millis(interval_ms),
            cpu_ns: cpu_ms * 1_000_000,
            syscalls,
            context_switches: 0,
            per_thread_cpu_ns: Vec::new(),
        }
    }

    #[test]
    fn intervals_are_characterised_by_cpu_and_syscall_rates() {
        assert_eq!(activity_kind(&delta(400, 0, 400)), ActivityKind::Spinning);
        assert_eq!(
            activity_kind(&delta(400, 2_000, 400)),
            ActivityKind::Working
        );
        assert_eq!(activity_kind(&delta(4, 40, 400)), ActivityKind::Polling);
        assert_eq!(activity_kind(&delta(0, 0, 400)), ActivityKind::Quiescent);
        assert_eq!(activity_kind(&delta(100, 3, 400)), ActivityKind::Ambiguous);
    }
}
