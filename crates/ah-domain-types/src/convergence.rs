// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The reviewer floor — one definition, several gates.
//!
//! `Long-Horizon-Task-Execution.md` says a round is clean when **at least two
//! distinct reviewers report no findings**. That sentence is enforced by four
//! different gates, and they drifted once already: M15 tightened the TypeScript
//! ledger gate and left the native one — the gate that WRITES
//! `:status: completed` into the durable ledger — on the older rule, so a
//! campaign could be declared done by the looser of the two. M21 removed the
//! restatement rather than re-synchronising the copies.
//!
//! **This module is the only place any of it is written down.** What lives here:
//!
//! * [`MIN_CLEAN_INDEPENDENT_REVIEWERS`] — the reviewer floor.
//! * [`MIN_SURVIVED_RE_REVIEWS`] — how long the clean streak must be.
//! * [`ReviewerVerdict`] — the THREE outcomes. "Could not be counted" is not
//!   the same as "reported no findings", and collapsing them is the exact bug
//!   M15 existed to close: an unreadable verdict that reads as clean advances
//!   the gate, silently and in the direction that ends the campaign.
//! * [`count_clean_reviewers`] / [`meets_reviewer_floor`] — distinct-identity
//!   counting and the comparison against the floor.
//! * [`round_counts_as_survived_re_review`] /
//!   [`meets_survived_re_review_floor`] — the streak rule, which is where the
//!   reviewer floor has to be applied to EVERY round of the streak rather than
//!   only to the last one.
//!
//! What is deliberately NOT here: how a verdict is *derived*. The graph reads a
//! node's validated `result`; the ledger reads a recorded round. Those are
//! different inputs to the same rule, and pretending otherwise would put ledger
//! parsing in a domain-types crate.
//!
//! # The callers
//!
//! | caller | what it gates | how it reaches this module |
//! |---|---|---|
//! | `ah-rest-server::task_graph::convergence` | reviewer NODES in a task graph | `use` |
//! | `ah-cli::spec::subsystem_has_converged` | the DURABLE org ledger `:status:` | `use` |
//! | `packages/workflow-sdk/src/ledger.ts` | the in-memory ledger gate | generated constants |
//! | `ah-lib/loops/refinement.ts` | the round's eligibility check | re-export of the above |
//!
//! TypeScript cannot `use` a Rust module, so the seam for the two TS callers is
//! GENERATED CONSTANTS: [`typescript_module`] renders the checked-in file at
//! [`GENERATED_TYPESCRIPT_PATH`], and `generated_typescript_is_in_sync` fails
//! the moment the constants here and the file there disagree — in EITHER
//! direction, so hand-editing the generated file breaks the build just as
//! surely as forgetting to regenerate it. That is what makes "changing the
//! floor moves every gate" a fact rather than a convention.
//!
//! Three alternative seams were rejected. A shared JSON schema carries no
//! behaviour, so [`round_counts_as_survived_re_review`] would be restated
//! anyway. Making the CLI the single evaluator would put a subprocess spawn
//! inside a pure predicate `ledger.ts` calls from a render path. Publishing the
//! constant from TypeScript and reading it here inverts the dependency: the
//! gate that writes the durable ledger would depend on a Node package at build
//! time.

use std::collections::BTreeSet;

/// A clean round needs at least this many DISTINCT reviewers that reported no
/// findings.
///
/// Two, not one, because a single reviewer's silence is indistinguishable from
/// a single reviewer's absence.
///
/// Every other statement of this number is DERIVED from this one — including
/// `MIN_CLEAN_INDEPENDENT_REVIEWERS` in `packages/workflow-sdk/src/ledger.ts`,
/// which re-exports the generated view rather than declaring its own.
pub const MIN_CLEAN_INDEPENDENT_REVIEWERS: usize = 2;

/// A subsystem converges only after surviving at least this many consecutive
/// re-reviews.
///
/// Here for the same reason as the reviewer floor: a gate condition spelled
/// `>= 2` inline in each gate is a gate condition that can be relaxed in one of
/// them without anyone noticing.
pub const MIN_SURVIVED_RE_REVIEWS: usize = 2;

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

/// Does a recorded round join the survived-re-review streak?
///
/// "No new must-fix findings" is NOT sufficient, and the difference is
/// load-bearing. A round whose reviewers could not be read records no findings,
/// because there were no findings to record — and if that counted as a survived
/// re-review, silence would accumulate into a convergence claim one round at a
/// time. A round survives re-review only when enough independent reviewers
/// actually came back clean, which is the same floor the final claim needs.
///
/// `distinct_clean_reviewers` must be counted over the reviewers whose verdicts
/// were READ. A caller that passes every reviewer it dispatched has already
/// lost the property this function exists to hold.
pub fn round_counts_as_survived_re_review(
    new_must_fix_count: usize,
    distinct_clean_reviewers: usize,
) -> bool {
    new_must_fix_count == 0 && meets_reviewer_floor(distinct_clean_reviewers)
}

/// Is a survived-re-review streak long enough to certify convergence?
pub fn meets_survived_re_review_floor(survived_re_reviews: usize) -> bool {
    survived_re_reviews >= MIN_SURVIVED_RE_REVIEWS
}

/// Where [`typescript_module`]'s output is checked in, relative to the repo root.
pub const GENERATED_TYPESCRIPT_PATH: &str = "packages/workflow-sdk/src/generated/convergence.ts";

/// Render the TypeScript view of the constants above.
///
/// This is the seam. `ledger.ts` and `ah-lib/loops/refinement.ts` cannot `use`
/// a Rust module, so they import the file this function writes — and the
/// `generated_typescript_is_in_sync` test below fails the moment the file and
/// this module disagree. Changing a floor here therefore either regenerates the
/// TypeScript gates with it or breaks the build; it cannot silently move one
/// gate and leave the other behind, which is the exact drift M21 exists to
/// remove.
///
/// Regenerate with:
/// `AH_UPDATE_GENERATED=1 cargo nextest run -p ah-domain-types generated_typescript`
pub fn typescript_module() -> String {
    format!(
        r#"// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
//
// GENERATED FILE — DO NOT EDIT.
//
// The convergence floors have ONE home: `crates/ah-domain-types/src/convergence.rs`.
// This file is that home's TypeScript view, rendered by
// `ah_domain_types::convergence::typescript_module`. A Rust test
// (`generated_typescript_is_in_sync`) fails if the two disagree, so editing
// this file by hand does not change the rule — it only breaks the build.
//
// Regenerate with:
//   AH_UPDATE_GENERATED=1 cargo nextest run -p ah-domain-types generated_typescript

/**
 * A clean round needs at least this many DISTINCT reviewers that reported no
 * findings.
 *
 * Two, not one, because a single reviewer's silence is indistinguishable from a
 * single reviewer's absence.
 */
export const MIN_CLEAN_INDEPENDENT_REVIEWERS = {min_clean};

/**
 * A subsystem converges only after surviving at least this many consecutive
 * re-reviews.
 */
export const MIN_SURVIVED_RE_REVIEWS = {min_survived};

/**
 * Does a recorded round join the survived-re-review streak?
 *
 * Mirrors `round_counts_as_survived_re_review` in the Rust home. `cleanReviewers`
 * must be counted over the reviewers whose verdicts were READ.
 */
export function roundCountsAsSurvivedReReview(
  newMustFixCount: number,
  distinctCleanReviewers: number,
): boolean {{
  return newMustFixCount === 0 && distinctCleanReviewers >= MIN_CLEAN_INDEPENDENT_REVIEWERS;
}}
"#,
        min_clean = MIN_CLEAN_INDEPENDENT_REVIEWERS,
        min_survived = MIN_SURVIVED_RE_REVIEWS,
    )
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
    fn a_round_nobody_could_read_does_not_join_the_streak() {
        // Zero findings, because there were no findings to record — not because
        // the bundle is clean. It must not count.
        assert!(!round_counts_as_survived_re_review(0, 0));
        assert!(!round_counts_as_survived_re_review(
            0,
            MIN_CLEAN_INDEPENDENT_REVIEWERS - 1
        ));
        assert!(round_counts_as_survived_re_review(
            0,
            MIN_CLEAN_INDEPENDENT_REVIEWERS
        ));
        // Findings present: never a survived re-review, however many reviewers.
        assert!(!round_counts_as_survived_re_review(
            1,
            MIN_CLEAN_INDEPENDENT_REVIEWERS
        ));
    }

    /// The TypeScript gates consume the GENERATED file rather than restating the
    /// floor, so this test is what makes "changing the floor moves every gate"
    /// true: change `MIN_CLEAN_INDEPENDENT_REVIEWERS` and this fails until the
    /// file is regenerated, and a regenerated file moves `ledger.ts` and
    /// `ah-lib/loops/refinement.ts` with it.
    ///
    /// Regenerate with `AH_UPDATE_GENERATED=1`.
    #[test]
    fn generated_typescript_is_in_sync() {
        let repo_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(std::path::Path::parent)
            .expect("crates/ah-domain-types sits two levels below the repo root")
            .to_path_buf();
        let generated = repo_root.join(GENERATED_TYPESCRIPT_PATH);
        let expected = typescript_module();

        if std::env::var_os("AH_UPDATE_GENERATED").is_some() {
            if let Some(parent) = generated.parent() {
                std::fs::create_dir_all(parent).expect("create the generated/ directory");
            }
            std::fs::write(&generated, &expected).expect("write the generated TypeScript module");
            return;
        }

        let actual = std::fs::read_to_string(&generated).unwrap_or_else(|error| {
            panic!(
                "{} is missing ({error}); regenerate with AH_UPDATE_GENERATED=1",
                generated.display()
            )
        });
        // Compare line-endings-insensitively: a Windows checkout may hold CRLF,
        // and a line-ending difference is not a rule difference.
        assert_eq!(
            actual.replace("\r\n", "\n"),
            expected.replace("\r\n", "\n"),
            "{} is stale. The convergence floors live in this module and the \
             TypeScript gates consume the generated view of it; regenerate with \
             AH_UPDATE_GENERATED=1 rather than editing either side by hand.",
            generated.display()
        );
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
