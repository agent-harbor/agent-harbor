// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Layer 7's platform-independent half: how long a case's tree gets to die,
//! and what a finished case reports.
//!
//! The boundary a case is held in is per-platform — a cgroup or a subreaper
//! on Linux ([`crate::bounded`]), a PPID-walked process tree on macOS
//! ([`crate::bounded_macos`]) — but the budgets and the verdict are not, and
//! a second copy of them is a second thing to keep in step. Both
//! implementations build the same [`CaseReport`], so
//! [`CaseReport::verdict`] is the one place that decides whether a case was
//! contained.

use std::time::Duration;

/// How long a case's tree gets after `SIGTERM` before `SIGKILL`.
pub const TERM_GRACE: Duration = Duration::from_secs(2);

/// How long the kernel then gets to finish the tree off.
pub const KILL_BUDGET: Duration = Duration::from_secs(5);

/// How often the watchdog looks at the clock.
pub const WATCHDOG_TICK: Duration = Duration::from_millis(100);

/// How long the watchdog thread gets to notice the case is finished and
/// return. It polls `finished` every [`WATCHDOG_TICK`], so this is two
/// orders of magnitude more than it needs; it exists so that the wait is
/// bounded BY CONSTRUCTION rather than by an argument about the loop, which
/// is the property this harness is required to have.
pub const WATCHDOG_JOIN_BUDGET: Duration = Duration::from_secs(10);

/// How a bounded case ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaseReport {
    /// The case's name.
    pub name: String,
    /// Wall-clock time the case took.
    pub elapsed: Duration,
    /// The limit it ran under.
    pub limit: Duration,
    /// Whether the watchdog fired (and therefore killed the tree).
    pub timed_out: bool,
    /// Processes the case's boundary still held after the kill budget. Any
    /// entry here is a layer-7 failure.
    pub survivors: Vec<u32>,
    /// Pids the case adopted into its boundary.
    pub adopted: Vec<u32>,
    /// Why the case's watchdog thread could not be stopped within its
    /// budget, if it could not. `Some` is a layer-7 failure.
    pub watchdog: Option<String>,
}

impl CaseReport {
    /// The layer-7 verdict: a case that overran its limit, or left a
    /// process behind, has not been contained.
    ///
    /// # Errors
    ///
    /// The case timed out, left a survivor, or could not stop its watchdog.
    pub fn verdict(&self) -> Result<(), String> {
        if self.timed_out {
            return Err(format!(
                "case `{}` exceeded its {}s wall-clock limit and its process tree was killed",
                self.name,
                self.limit.as_secs()
            ));
        }
        if !self.survivors.is_empty() {
            return Err(format!(
                "case `{}` left {} process(es) alive after the kill budget: {:?}",
                self.name,
                self.survivors.len(),
                self.survivors
            ));
        }
        if let Some(reason) = &self.watchdog {
            return Err(format!(
                "case `{}` could not be shut down: {reason}",
                self.name
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean() -> CaseReport {
        CaseReport {
            name: "c".to_string(),
            elapsed: Duration::from_secs(1),
            limit: Duration::from_secs(10),
            timed_out: false,
            survivors: Vec::new(),
            adopted: vec![1234],
            watchdog: None,
        }
    }

    /// Each of the three ways a case can fail to be contained is a failing
    /// verdict naming the case, and a clean case passes.
    #[test]
    fn every_uncontained_outcome_is_a_failing_verdict() {
        clean().verdict().expect("a clean case is contained");

        let timed_out = CaseReport {
            timed_out: true,
            ..clean()
        };
        let error = timed_out.verdict().expect_err("a timed-out case");
        assert!(
            error.contains("case `c`") && error.contains("10s"),
            "{error}"
        );

        let survivor = CaseReport {
            survivors: vec![77],
            ..clean()
        };
        let error = survivor.verdict().expect_err("a case with a survivor");
        assert!(error.contains("[77]"), "{error}");

        let stuck = CaseReport {
            watchdog: Some("the watchdog would not stop".to_string()),
            ..clean()
        };
        let error = stuck.verdict().expect_err("a case whose watchdog stalled");
        assert!(error.contains("would not stop"), "{error}");
    }
}
