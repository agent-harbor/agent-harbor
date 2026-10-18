// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! [`MacosClassifier`]: the macOS implementation of [`Classifier`] (anti-
//! halting status M12).
//!
//! - **L0** ([`Classifier::classify_quick`]): one [`ProcessSnapshot`],
//!   classified by [`classify_snapshot`].
//! - **L1** ([`Classifier::classify_detailed`]): a second snapshot
//!   [`L1_INTERVAL`] later, classified by [`classify_interval`].
//!
//! Every result is marked degraded in its evidence: macOS exposes no system
//! call or wait channel without `task_for_pid`, so categories are inferred
//! from run states, CPU and syscall deltas and the descriptor inventory, and
//! the confidences reflect that (`specs/Agent-Anti-Halting.md` § "macOS:
//! confidence by level"). Stack sampling (L2) and socket deep-dives (L3) are
//! layered on by [`crate::engine::HangDiagnosticEngine`].

use std::time::Duration;

use crate::budget::DiagnosticBudget;
use crate::classification::Classification;
use crate::error::DiagError;
use crate::traits::Classifier;

use super::l0_basic::classify_snapshot;
use super::l1_fd::classify_interval;
use super::snapshot::ProcessSnapshot;

/// The interval between L1's two snapshots.
pub const L1_INTERVAL: Duration = Duration::from_millis(400);

/// The evidence line every macOS classification carries.
pub const MACOS_DEGRADED_NOTE: &str = "macOS degraded mode: no system call or wait-channel \
     visibility without task_for_pid; inferred from thread run states, CPU and syscall deltas \
     and the descriptor inventory";

/// macOS hang classifier. Stateless, `Send + Sync`.
#[derive(Debug, Default, Clone, Copy)]
pub struct MacosClassifier;

impl MacosClassifier {
    /// A new classifier.
    pub fn new() -> Self {
        Self
    }

    /// L0 on an existing snapshot.
    pub fn classify_l0(snapshot: &ProcessSnapshot) -> Classification {
        classify_snapshot(snapshot).with_evidence(MACOS_DEGRADED_NOTE)
    }

    /// L1 on two existing snapshots.
    pub fn classify_l1(first: &ProcessSnapshot, second: &ProcessSnapshot) -> Classification {
        classify_interval(first, second).with_evidence(MACOS_DEGRADED_NOTE)
    }

    /// Take the second L1 snapshot no earlier than `interval` after `first`,
    /// within `budget`. Returns `None` when the budget cannot fit the wait.
    ///
    /// # Errors
    ///
    /// As [`ProcessSnapshot::capture`].
    pub fn second_snapshot(
        first: &ProcessSnapshot,
        interval: Duration,
        budget: &DiagnosticBudget,
    ) -> Result<Option<ProcessSnapshot>, DiagError> {
        let elapsed = first.taken_at.elapsed();
        let wait = interval.saturating_sub(elapsed);
        // Leave a little of the budget for the read itself.
        if !budget.has_time_for(wait + Duration::from_millis(20)) {
            return Ok(None);
        }
        std::thread::sleep(wait);
        // Compared with `first` only if it is the same process: the pid may
        // have been recycled during the wait.
        let second = ProcessSnapshot::capture(first.pid)?;
        first.continued_by(second).map(Some)
    }
}

impl Classifier for MacosClassifier {
    fn classify(&self, pid: u32, timeout: Duration) -> Result<Classification, DiagError> {
        let budget = DiagnosticBudget::new(timeout);
        let first = ProcessSnapshot::capture(pid)?;
        if timeout < Duration::from_millis(500) {
            return Ok(Self::classify_l0(&first));
        }
        let interval = L1_INTERVAL.min(timeout / 2);
        match Self::second_snapshot(&first, interval, &budget)? {
            Some(second) => Ok(Self::classify_l1(&first, &second)),
            None => Ok(Self::classify_l0(&first)
                .with_evidence("L1 skipped: the budget could not fit a second snapshot")),
        }
    }

    fn classify_quick(&self, pid: u32) -> Result<Classification, DiagError> {
        Ok(Self::classify_l0(&ProcessSnapshot::capture(pid)?))
    }

    fn classify_detailed(&self, pid: u32) -> Result<Classification, DiagError> {
        self.classify(pid, Duration::from_millis(crate::budget::L1_BUDGET_MS))
    }
}
