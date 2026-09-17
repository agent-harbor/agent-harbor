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

const {
  campaignContextFromArgs,
  distinctProviders,
  parseReviewers,
  resolveReviewers,
  sessionAgentOf,
  MIN_INDEPENDENT_REVIEWERS,
} = await import('../loops/refinement.js');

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

/**
 * M14: the campaign's own SESSIONS — apply, voice repair, consolidation and the
 * smart loop's Manager heartbeat — run the agent the operator named.
 *
 * The roster is NOT that answer. It names one provider per LENS, because two
 * lenses are two perspectives the convergence gate counts; an editing session is
 * the campaign doing its work and there is one of it at a time. A session that
 * names no agent falls back to the daemon's default, so `ah spec refine --agent
 * codex` reviewed with codex and then edited the documents with Claude.
 */
describe('the campaign agent', () => {
  const ctxArgs = (flags: Record<string, string>) => ({ flags, positional: [] as string[] });

  it('travels on the context, separately from the reviewer roster', () => {
    const ctx = campaignContextFromArgs(
      ctxArgs({ agent: 'codex', reviewers: 'gemini:security,claude:sre' }),
      'spec',
    );
    expect(ctx.agent).toBe('codex');
    expect(sessionAgentOf(ctx)).toEqual({ agent: 'codex' });
  });

  // The spelling matters as much as the value: the SDK treats an unknown agent
  // name as a 400 and `""` is an unknown name, so an unset `--agent` has to
  // leave the field ABSENT rather than empty. Spreading the result of
  // `sessionAgentOf` into the request is what makes that expressible at all.
  it('stays absent — not empty — when no agent was named', () => {
    const ctx = campaignContextFromArgs(ctxArgs({}), 'spec');
    expect(ctx.agent).toBeUndefined();
    expect(sessionAgentOf(ctx)).toEqual({});
    expect('agent' in { ...sessionAgentOf(ctx), role: 'implementation' }).toBe(false);
  });

  it('treats a blank --agent as unnamed rather than as the empty agent', () => {
    const ctx = campaignContextFromArgs(ctxArgs({ agent: '   ' }), 'spec');
    expect(sessionAgentOf(ctx)).toEqual({});
  });
});

/**
 * The campaign's thinking modality: decided ONCE, and not the same default the
 * `ah ask` CLI uses.
 *
 * `ask.test.ts` covers the translation of a modality onto the wire. What it
 * cannot cover is which modality a refinement campaign resolves when the
 * operator names none — and that is not an idle question, because there are TWO
 * defaults for the one concept:
 *
 *   - `askOptionsFromFlags` (`ah-lib/loops/ask.js`), which serves `ah ask`,
 *     defaults to `deep-research` and takes `--deep-think` as the override;
 *   - `campaignContextFromArgs` (here), which serves every refinement campaign,
 *     defaults to `deep-think` and takes `--deep-research` as the override.
 *
 * They are mirror images, and the divergence is deliberate: a one-shot question
 * is worth a research budget, while a campaign spends its modality once per
 * dispatch across every reviewer of every round. Nothing asserted either default
 * before, so a "tidy-up" that unified them on the `ah ask` value would have
 * silently multiplied the cost of every campaign and changed the evidence every
 * convergence claim rests on.
 */
describe('the campaign thinking modality', () => {
  const ctxArgs = (flags: Record<string, string>) => ({ flags, positional: [] as string[] });

  it('defaults a refinement campaign to deep-think', () => {
    expect(campaignContextFromArgs(ctxArgs({}), 'spec').ask.modality).toBe('deep-think');
  });

  it('takes --deep-research and --instant as the overrides, in that precedence', () => {
    expect(campaignContextFromArgs(ctxArgs({ 'deep-research': 'true' }), 'spec').ask.modality).toBe(
      'deep-research',
    );
    expect(campaignContextFromArgs(ctxArgs({ instant: 'true' }), 'spec').ask.modality).toBe(
      'instant',
    );
    // `--instant` wins over `--deep-research`: the cheapest modality an operator
    // asked for is the one they meant, and a campaign that resolved the more
    // expensive of two named flags would surprise the operator paying for it.
    expect(
      campaignContextFromArgs(ctxArgs({ instant: 'true', 'deep-research': 'true' }), 'spec').ask
        .modality,
    ).toBe('instant');
  });

  it('resolves the modality once per campaign, not once per domain', () => {
    for (const domain of ['spec', 'research', 'plan'] as const) {
      expect(campaignContextFromArgs(ctxArgs({}), domain).ask.modality).toBe('deep-think');
    }
  });

  it('is deliberately NOT the default `ah ask` resolves', async () => {
    // Asserted against the real `askOptionsFromFlags` rather than against a
    // remembered constant, so the day someone unifies the two this fails on the
    // side that was changed rather than passing on a stale copy of the rule.
    const { askOptionsFromFlags } =
      await vi.importActual<typeof import('../loops/ask.js')>('../loops/ask.js');
    const askDefault = askOptionsFromFlags(
      (_name, fallback) => fallback,
      () => undefined,
      () => false,
      () => [],
    ).modality;

    expect(askDefault).toBe('deep-research');
    expect(campaignContextFromArgs(ctxArgs({}), 'spec').ask.modality).not.toBe(askDefault);
  });
});
