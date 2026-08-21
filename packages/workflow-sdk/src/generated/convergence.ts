// Copyright 2026 Schelling Point Labs Inc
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
export const MIN_CLEAN_INDEPENDENT_REVIEWERS = 2;

/**
 * A subsystem converges only after surviving at least this many consecutive
 * re-reviews.
 */
export const MIN_SURVIVED_RE_REVIEWS = 2;

/**
 * Does a recorded round join the survived-re-review streak?
 *
 * Mirrors `round_counts_as_survived_re_review` in the Rust home. `cleanReviewers`
 * must be counted over the reviewers whose verdicts were READ.
 */
export function roundCountsAsSurvivedReReview(
  newMustFixCount: number,
  distinctCleanReviewers: number,
): boolean {
  return newMustFixCount === 0 && distinctCleanReviewers >= MIN_CLEAN_INDEPENDENT_REVIEWERS;
}
