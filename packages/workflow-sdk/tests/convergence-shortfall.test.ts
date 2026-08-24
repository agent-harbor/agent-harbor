/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `ah spec status` prints the floors it is comparing against. The M21
 * verification pass found the FIFTH restatement of both of them living in
 * `ah-lib/loops/subcommands/spec-status.ts`, as the literals in
 * `clean independent reviewers: N/2` and `survived re-reviews: N/2`. It gates
 * nothing, so it cannot stamp anything — but it would tell an operator `2/2`
 * while the gate demanded three, and a status display that disagrees with the
 * gate is worse than no status display.
 *
 * The renderer now lives beside the gate (`convergenceShortfall`) and reads the
 * same constants. This test PROVES that by moving the constants: the generated
 * view of `crates/ah-domain-types/src/convergence.rs` is mocked to say the
 * floors are 3 and 4, and the rendered lines have to move with them. A renderer
 * holding its own literal `2` fails here while every other ledger test — which
 * runs against the real constants — keeps passing, which is exactly the case a
 * behavioural probe exists to catch.
 */

import { describe, expect, it, vi } from 'vitest';

/** Floors that are deliberately NOT the real ones, and not equal to each other. */
const MOCK_MIN_CLEAN_INDEPENDENT_REVIEWERS = 3;
const MOCK_MIN_SURVIVED_RE_REVIEWS = 4;

vi.mock('../src/generated/convergence.js', () => ({
  MIN_CLEAN_INDEPENDENT_REVIEWERS: MOCK_MIN_CLEAN_INDEPENDENT_REVIEWERS,
  MIN_SURVIVED_RE_REVIEWS: MOCK_MIN_SURVIVED_RE_REVIEWS,
  roundCountsAsSurvivedReReview: (mustFix: number, cleanReviewers: number) =>
    mustFix === 0 && cleanReviewers >= MOCK_MIN_CLEAN_INDEPENDENT_REVIEWERS,
}));

const { convergenceShortfall, subsystemHasConverged, MIN_CLEAN_INDEPENDENT_REVIEWERS } =
  await import('../src/ledger.js');

describe('convergenceShortfall', () => {
  it('prints the floors the gate compares against, not its own literals', () => {
    const lines = convergenceShortfall({
      cleanIndependentReviewers: 2,
      contradictionsIntroduced: 0,
      frameChallengeOpenCount: 0,
      survivedReReviews: 2,
    });

    expect(lines).toEqual([
      `clean independent reviewers: 2/${MOCK_MIN_CLEAN_INDEPENDENT_REVIEWERS} (a round that found something resets this)`,
      `survived re-reviews: 2/${MOCK_MIN_SURVIVED_RE_REVIEWS}`,
    ]);
    // The mock is what the module actually saw — a stale import would make the
    // assertion above vacuous.
    expect(MIN_CLEAN_INDEPENDENT_REVIEWERS).toBe(MOCK_MIN_CLEAN_INDEPENDENT_REVIEWERS);
  });

  it('reports nothing for a subsystem the gate would pass', () => {
    const signals = {
      cleanIndependentReviewers: MOCK_MIN_CLEAN_INDEPENDENT_REVIEWERS,
      contradictionsIntroduced: 0,
      frameChallengeOpenCount: 0,
      survivedReReviews: MOCK_MIN_SURVIVED_RE_REVIEWS,
    };
    expect(convergenceShortfall(signals)).toEqual([]);
    // The CONTROL: the shortfall list is empty for exactly the signals
    // `subsystemHasConverged` accepts, so the display and the gate cannot
    // disagree in either direction.
    expect(
      subsystemHasConverged({
        milestoneId: 'M1',
        bundleName: 'full-spec',
        status: 'in_progress',
        rounds: Array.from({ length: MOCK_MIN_SURVIVED_RE_REVIEWS }, (_, index) => ({
          roundNumber: index + 1,
          reviewers: Array.from(
            { length: MOCK_MIN_CLEAN_INDEPENDENT_REVIEWERS },
            (_, r) => `reviewer-${r}`,
          ),
          newMustFixCount: 0,
          contradictionsIntroduced: 0,
          frameChallengeOpenCount: 0,
          roundsSinceNewMustFix: index + 1,
          consolidationPasses: 1,
          convergenceVerdict: 'pending',
        })),
      }),
    ).toBe(true);
  });

  it('reports the contradiction and frame-challenge signals as raw counts', () => {
    expect(
      convergenceShortfall({
        cleanIndependentReviewers: MOCK_MIN_CLEAN_INDEPENDENT_REVIEWERS,
        contradictionsIntroduced: 2,
        frameChallengeOpenCount: 1,
        survivedReReviews: MOCK_MIN_SURVIVED_RE_REVIEWS,
      }),
    ).toEqual(['contradictions introduced last round: 2', 'open frame challenges: 1']);
  });
});
