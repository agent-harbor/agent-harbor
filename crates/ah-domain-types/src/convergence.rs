// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The reviewer floor — one definition, several gates.
//!
//! `Long-Horizon-Task-Execution.md` says a round is clean when **at least two
//! distinct reviewers report no findings**. That sentence is enforced in more
//! than one place, and the places have already drifted once: M15 tightened the
//! TypeScript ledger gate (`packages/workflow-sdk/src/ledger.ts`) and left the
//! native one (`crates/ah-cli/src/spec.rs::convergence_signals`) on the older
//! rule, so the gate that WRITES `:status: completed` into the durable ledger
//! and the gate the loop reads now disagree. That divergence is M21.
//!
//! M16 adds a third consumer — the task graph's convergence gate, which counts
//! reviewer NODES rather than ledger rounds. Rather than restate the rule a
//! third time, the part that is genuinely shared lives here:
//!
//! * [`MIN_CLEAN_INDEPENDENT_REVIEWERS`] — the floor itself.
//! * [`ReviewerVerdict`] — the THREE outcomes. "Could not be counted" is not
//!   the same as "reported no findings", and collapsing them is the exact bug
//!   M15 existed to close: an unreadable verdict that reads as clean advances
//!   the gate, silently and in the direction that ends the campaign.
//! * [`count_clean_reviewers`] / [`meets_reviewer_floor`] — distinct-identity
//!   counting and the comparison against the floor.
//!
//! What is deliberately NOT here: how a verdict is *derived*. The graph reads a
//! node's validated `result`; the ledger reads a recorded round. Those are
//! different inputs to the same rule, and pretending otherwise would put ledger
//! parsing in a domain-types crate.
//!
//! **For whoever picks up M21:** consume this module rather than editing
//! `convergence_signals` to match the TypeScript gate by hand. Two
//! implementations that agree because someone kept them in step is the defect,
//! not the fix.

use std::collections::BTreeSet;

/// A clean round needs at least this many DISTINCT reviewers that reported no
/// findings.
///
/// Two, not one, because a single reviewer's silence is indistinguishable from
/// a single reviewer's absence. Mirrors `MIN_CLEAN_INDEPENDENT_REVIEWERS` in
/// `packages/workflow-sdk/src/ledger.ts`.
pub const MIN_CLEAN_INDEPENDENT_REVIEWERS: usize = 2;

/// What one reviewer contributed to a round.
///
/// The third variant is the whole point. A reviewer that was skipped, failed,
/// deferred, or whose verdict could not be read has said NOTHING — it is
/// neither a clean review nor a dirty one, so it can only ever fail to advance
/// the gate. Without that, `onFailure: "skip"` becomes a route to manufacturing
/// convergence: a campaign whose reviewers keep timing out skips its way to two
/// "clean" rounds and declares the work done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewerVerdict {
    /// Reported, and reported no findings.
    Clean,
    /// Reported, and reported findings.
    Dirty,
    /// Said nothing that can be counted either way.
    Uncounted,
}

impl ReviewerVerdict {
    pub fn is_clean(self) -> bool {
        matches!(self, Self::Clean)
    }

    pub fn is_dirty(self) -> bool {
        matches!(self, Self::Dirty)
    }

    pub fn is_uncounted(self) -> bool {
        matches!(self, Self::Uncounted)
    }
}

/// How many DISTINCT reviewers reported no findings.
///
/// `identity` is what makes two reviewers different. The graph passes the
/// reviewer node's id; the ledger passes the reviewer's name. Counting a set
/// rather than a list is not a detail: one reviewer that answered twice is one
/// reviewer, and a gate that counted it twice would clear the floor on a single
/// opinion.
pub fn count_clean_reviewers<'a, I>(verdicts: I) -> usize
where
    I: IntoIterator<Item = (&'a str, ReviewerVerdict)>,
{
    verdicts
        .into_iter()
        .filter(|(_, verdict)| verdict.is_clean())
        .map(|(identity, _)| identity)
        .collect::<BTreeSet<_>>()
        .len()
}

/// Does this many distinct clean reviewers clear the floor?
pub fn meets_reviewer_floor(distinct_clean_reviewers: usize) -> bool {
    distinct_clean_reviewers >= MIN_CLEAN_INDEPENDENT_REVIEWERS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uncounted_reviewers_neither_advance_nor_block() {
        let verdicts = [
            ("review-correctness", ReviewerVerdict::Uncounted),
            ("review-security", ReviewerVerdict::Uncounted),
        ];
        assert_eq!(count_clean_reviewers(verdicts), 0);
        assert!(!meets_reviewer_floor(count_clean_reviewers(verdicts)));
    }

    #[test]
    fn one_reviewer_answering_twice_is_still_one_opinion() {
        let verdicts = [
            ("review-correctness", ReviewerVerdict::Clean),
            ("review-correctness", ReviewerVerdict::Clean),
        ];
        assert_eq!(count_clean_reviewers(verdicts), 1);
        assert!(!meets_reviewer_floor(count_clean_reviewers(verdicts)));
    }

    #[test]
    fn two_distinct_clean_reviewers_clear_the_floor() {
        let verdicts = [
            ("review-correctness", ReviewerVerdict::Clean),
            ("review-security", ReviewerVerdict::Clean),
            ("review-perf", ReviewerVerdict::Dirty),
        ];
        assert_eq!(count_clean_reviewers(verdicts), 2);
        assert!(meets_reviewer_floor(count_clean_reviewers(verdicts)));
    }
}
