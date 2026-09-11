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
const MOCK_MIN_ROUNDS_WITH_FINDINGS = 5;

vi.mock('../src/generated/convergence.js', () => ({
  MIN_CLEAN_INDEPENDENT_REVIEWERS: MOCK_MIN_CLEAN_INDEPENDENT_REVIEWERS,
  MIN_SURVIVED_RE_REVIEWS: MOCK_MIN_SURVIVED_RE_REVIEWS,
  MIN_ROUNDS_WITH_FINDINGS: MOCK_MIN_ROUNDS_WITH_FINDINGS,
  roundCountsAsSurvivedReReview: (mustFix: number, cleanReviewers: number) =>
    mustFix === 0 && cleanReviewers >= MOCK_MIN_CLEAN_INDEPENDENT_REVIEWERS,
  roundRecordedAFinding: (mustFix: number) => mustFix > 0,
  meetsFindingsHistoryFloor: (roundsWithFindings: number) =>
    roundsWithFindings >= MOCK_MIN_ROUNDS_WITH_FINDINGS,
}));

const {
  convergenceShortfall,
  subsystemHasConverged,
  MIN_CLEAN_INDEPENDENT_REVIEWERS,
  MIN_ROUNDS_WITH_FINDINGS,
} = await import('../src/ledger.js');

/** Signals that clear every floor the mocked module declares. */
const converged = {
  cleanIndependentReviewers: MOCK_MIN_CLEAN_INDEPENDENT_REVIEWERS,
  contradictionsIntroduced: 0,
  frameChallengeOpenCount: 0,
  survivedReReviews: MOCK_MIN_SURVIVED_RE_REVIEWS,
  roundsWithFindings: MOCK_MIN_ROUNDS_WITH_FINDINGS,
};

describe('convergenceShortfall', () => {
  it('prints the floors the gate compares against, not its own literals', () => {
    const lines = convergenceShortfall({
      ...converged,
      cleanIndependentReviewers: 2,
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
    expect(convergenceShortfall(converged)).toEqual([]);
    // The CONTROL: the shortfall list is empty for exactly the signals
    // `subsystemHasConverged` accepts, so the display and the gate cannot
    // disagree in either direction.
    expect(
      subsystemHasConverged({
        milestoneId: 'M1',
        bundleName: 'full-spec',
        status: 'in_progress',
        rounds: [
          // The productive prefix clause 5 asks for, at the MOCKED floor: if
          // the renderer or the gate held its own literal `1` here, this
          // subsystem would converge with fewer productive rounds than the
          // module declares and the two would disagree.
          ...Array.from({ length: MOCK_MIN_ROUNDS_WITH_FINDINGS }, (_, index) => ({
            roundNumber: index + 1,
            reviewers: Array.from(
              { length: MOCK_MIN_CLEAN_INDEPENDENT_REVIEWERS },
              (_, r) => `reviewer-${r}`,
            ),
            newMustFixCount: 1,
            contradictionsIntroduced: 0,
            frameChallengeOpenCount: 0,
            roundsSinceNewMustFix: 0,
            consolidationPasses: 1,
            convergenceVerdict: 'pending',
          })),
          ...Array.from({ length: MOCK_MIN_SURVIVED_RE_REVIEWS }, (_, index) => ({
            roundNumber: MOCK_MIN_ROUNDS_WITH_FINDINGS + index + 1,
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
        ],
      }),
    ).toBe(true);
  });

  it('reports the contradiction and frame-challenge signals as raw counts', () => {
    expect(
      convergenceShortfall({
        ...converged,
        contradictionsIntroduced: 2,
        frameChallengeOpenCount: 1,
      }),
    ).toEqual(['contradictions introduced last round: 2', 'open frame challenges: 1']);
  });

  // The shortfall an operator has no way to act on by waiting.
  //
  // Every other line above is a "not yet": more rounds close it. This one is a
  // "something upstream is broken", and an operator who reads it as "not yet"
  // burns a reviewer budget forever. So the line is asserted to carry the
  // diagnosis and the refusal of the wrong remedy, not just a fraction — a
  // counter alone would read exactly like the survived-re-review line above it.
  it('explains an inert campaign as a broken pipeline, not as an early one', () => {
    const [line, ...rest] = convergenceShortfall({ ...converged, roundsWithFindings: 0 });

    expect(rest, 'the inertness shortfall is the ONLY unmet condition here').toEqual([]);
    expect(line).toContain(`0/${MOCK_MIN_ROUNDS_WITH_FINDINGS}`);
    expect(line).toContain('no round has ever recorded a must-fix finding');
    // Names where the finding can be lost, so the operator knows what to open…
    expect(line).toContain('triage');
    // …and refuses the remedy the other shortfall lines invite.
    expect(line).toContain('More rounds will not clear this');
    // The floor in the text is the module's, not a literal: it moves with the
    // mock exactly as the two floors above it do.
    expect(line).not.toContain('/1');
    expect(MIN_ROUNDS_WITH_FINDINGS).toBe(MOCK_MIN_ROUNDS_WITH_FINDINGS);
  });
});
