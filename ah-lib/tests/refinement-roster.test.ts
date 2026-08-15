/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The reviewer roster is the round's EVIDENCE, and the convergence gate counts
 * it. `Spec-Writing.md` §"Reviewer diversity and isolation" refuses a
 * single-reviewer convergence claim because models have correlated blind spots,
 * and treats "the same model run with different framings" as the fallback when
 * two model families are not available — never as the default.
 *
 * The gate itself counts distinct reviewer KEYS, so two personas on one provider
 * pass it. These tests pin the thing the gate cannot see: that the loop can tell
 * a two-model roster from a two-persona one, and says so when it is the latter.
 */

import { describe, expect, it, vi } from 'vitest';

vi.mock('../loops/ask.js', () => ({
  runAh: async () => '',
  askOne: async () => ({ provider: 'mock', content: '' }),
}));
vi.mock('@agent-harbor/sdk', () => ({ sdk: { appendMilestoneEntry: async () => ({}) } }));

const { distinctProviders, parseReviewers, resolveReviewers, MIN_INDEPENDENT_REVIEWERS } =
  await import('../loops/refinement.js');

function args(reviewers?: string[]) {
  return {
    flags: reviewers ? { reviewers: reviewers.join(',') } : {},
    positional: [] as string[],
  };
}

describe('the reviewer roster', () => {
  it('counts two models as two providers and two personas as one', () => {
    expect(distinctProviders(parseReviewers(['chatgpt:security', 'gemini:sre'])).size).toBe(2);
    expect(distinctProviders(parseReviewers(['claude:security', 'claude:sre'])).size).toBe(1);
  });

  it('refuses a roster that cannot reach the two-perspective floor at all', () => {
    // A duplicate key is one perspective, not two: `parseReviewers` dedups, and a
    // convergence claim from one reviewer is exactly what the spec refuses.
    expect(() => resolveReviewers(args(['chatgpt:security', 'chatgpt:security']))).toThrow(
      new RegExp(`at least ${MIN_INDEPENDENT_REVIEWERS} independent reviewers`),
    );
  });

  it('warns loudly when the "independent" perspectives share one model', () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
    const reviewers = resolveReviewers(args(['claude:security', 'claude:sre']));
    expect(reviewers).toHaveLength(2);
    expect(warn).toHaveBeenCalledOnce();
    expect(warn.mock.calls[0]![0]).toMatch(/spans 1 provider/);
    expect(warn.mock.calls[0]![0]).toMatch(/correlation/);
    warn.mockRestore();
  });

  it('says nothing when the roster really is two models', () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
    resolveReviewers(args(['chatgpt:security', 'gemini:sre']));
    expect(warn).not.toHaveBeenCalled();
    warn.mockRestore();
  });

  it('warns — and names the flag that fixes it — when no roster was given at all', () => {
    // A campaign started from `ah spec refine` never reaches this: the CLI
    // resolves the roster from real provider discovery and forwards it. A loop
    // invoked by hand does, and must not pass the fallback off as equivalent.
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
    const reviewers = resolveReviewers(args());
    expect(distinctProviders(reviewers).size).toBe(1);
    expect(warn.mock.calls[0]![0]).toMatch(/--reviewers provider-a,provider-b/);
    warn.mockRestore();
  });
});
