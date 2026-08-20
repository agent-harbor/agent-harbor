/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * THE regression test for M15.
 *
 * A reviewer whose verdict cannot be read has certified nothing. Before a
 * declared shape existed, an unreadable verdict parsed to an empty finding list
 * — indistinguishable from a reviewer that genuinely found nothing — and an
 * empty finding list is what ADVANCES the convergence gate. So the one parse
 * failure that mattered was the one that made a campaign declare itself done,
 * and it was silent.
 *
 * The assertions are on the GATE'S COUNT, never on the parse. A test that
 * checked "the parser returned an error" would pass while the count that
 * actually decides convergence stayed wrong; only the count is the property.
 */

import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  convergenceSignals,
  parseRefinementLedger,
  subsystemHasConverged,
  type LedgerRound,
  type LedgerSubsystem,
} from '@agent-harbor/workflow-sdk';

let tmp: string;

/**
 * Which reviewers the triage lens can be read for, per test.
 *
 * Keyed on the REVIEW text carried in the triage prompt, not on call order:
 * both reviewers are triaged in the same round and a positional script would
 * answer whichever call happened to land first.
 */
let unreadableFor: string[] = [];

vi.mock('../loops/ask.js', () => ({
  runAh: async (args: string[]) => {
    const outDir = args.find(a => a.startsWith('--out-dir='))!.slice('--out-dir='.length);
    fs.mkdirSync(outDir, { recursive: true });
    fs.writeFileSync(
      path.join(outDir, 'full-spec.md'),
      '# File: Architecture.md\n\nThe `retry_budget_policy` bounds `attempt_ceiling`.\n',
    );
    return '["full-spec"]\n';
  },
  askOne: async (prompt: string) => {
    // Each reviewer's review names itself, so the triage prompt that quotes it
    // can be attributed back to the reviewer that produced it.
    const lens = prompt.includes('security lens') ? 'security' : 'sre';
    return {
      provider: 'mock',
      content:
        `Reviewed by the ${lens} lens. ` +
        'The `retry_budget_policy` bounds `attempt_ceiling` adequately.\n',
    };
  },
  askStructured: async (prompt: string) => {
    if (prompt.includes('Frame Challenge')) {
      return { kind: 'value', provider: 'mock', value: { openChallenges: [] } };
    }
    const lens = prompt.includes('security lens') ? 'security' : 'sre';
    if (unreadableFor.includes(lens)) {
      // What the server reports when a provider could not answer in the
      // declared shape after its repair budget: a result carrying `error`, and
      // therefore no readable verdict at all.
      return {
        kind: 'unreadable',
        reason: `no provider produced the triage in the declared shape (mock: provider could not satisfy the requested schema)`,
      };
    }
    return { kind: 'value', provider: 'mock', value: { findings: [] } };
  },
}));

vi.mock('@agent-harbor/sdk', () => ({
  sdk: {
    appendMilestoneEntry: async () => ({}),
    spawnSession: async () => ({ id: 'session-1' }),
  },
}));

const { runRefinementRound, MIN_INDEPENDENT_REVIEWERS } = await import('../loops/refinement.js');

function context() {
  return {
    projectName: 'demo',
    projectDir: path.join(tmp, 'specs', 'demo'),
    ledgerPath: path.join(tmp, 'demo.milestones.org'),
    workDir: path.join(tmp, 'work'),
    domain: 'spec' as const,
    guidance: '',
    delivery: 'commit',
    ask: {},
  };
}

const reviewers = [
  { provider: 'alpha', persona: 'security lens', key: 'alpha:security' },
  { provider: 'beta', persona: 'sre lens', key: 'beta:sre' },
];

async function round(roundNumber: number): Promise<LedgerRound & { bundleFile: string }> {
  return runRefinementRound(context(), {
    bundleName: 'full-spec',
    roundNumber,
    reviewers,
    consolidate: false,
  });
}

/**
 * The rounds as the DURABLE ledger holds them.
 *
 * The gate reads a parsed ledger, not the in-memory round objects, so the
 * rounds are rendered to org and read back. A change that recorded the right
 * numbers in memory and the wrong ones on disk would pass a test that skipped
 * this step.
 */
function ledgerSubsystem(rounds: LedgerRound[]): LedgerSubsystem {
  const body = rounds
    .map(
      entry =>
        `**** Round ${entry.roundNumber}\n` +
        `:PROPERTIES:\n` +
        `:reviewers: ${entry.reviewers.length > 0 ? entry.reviewers.join(',') : 'none'}\n` +
        `:new_must_fix_count: ${entry.newMustFixCount}\n` +
        `:contradictions_introduced: ${entry.contradictionsIntroduced}\n` +
        `:frame_challenge_open_count: ${entry.frameChallengeOpenCount}\n` +
        `:rounds_since_new_must_fix: ${entry.roundsSinceNewMustFix}\n` +
        `:consolidation_passes: ${entry.consolidationPasses}\n` +
        `:END:\n`,
    )
    .join('\n');
  const ledger = `* Milestones\n\n** M1: full-spec\n:PROPERTIES:\n:status: in_progress\n:subsystem: full-spec\n:END:\n\n${body}`;
  const parsed = parseRefinementLedger(ledger).subsystems[0];
  if (!parsed) throw new Error('the rendered ledger did not parse');
  return parsed;
}

beforeEach(() => {
  unreadableFor = [];
  tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'ah-refine-verdict-'));
  fs.mkdirSync(path.join(tmp, 'specs', 'demo'), { recursive: true });
});

afterEach(() => {
  vi.restoreAllMocks();
  fs.rmSync(tmp, { recursive: true, force: true });
});

describe('an unreadable reviewer verdict is not a clean round', () => {
  it('keeps the gate below its reviewer floor when one verdict cannot be read', async () => {
    unreadableFor = ['security'];

    const first = await round(1);
    const second = await round(2);

    // Two rounds in which every reviewer was silent about findings — the exact
    // situation that used to converge a subsystem.
    expect(first.newMustFixCount).toBe(0);
    expect(second.newMustFixCount).toBe(0);

    const subsystem = ledgerSubsystem([first, second]);
    const signals = convergenceSignals(subsystem);

    // THE assertion. One reviewer answered in shape; the other could not be
    // read and therefore certified nothing.
    expect(signals?.cleanIndependentReviewers).toBe(1);
    expect(signals?.cleanIndependentReviewers).toBeLessThan(MIN_INDEPENDENT_REVIEWERS);
    // And silence does not accumulate into a claim one round at a time either:
    // a round below the reviewer floor is not a survived re-review.
    expect(signals?.survivedReReviews).toBe(0);
    expect(subsystemHasConverged(subsystem)).toBe(false);
  });

  it('converges on the same evidence once BOTH verdicts are readable', async () => {
    // The control. Without it the test above would also pass against a gate
    // that simply never converges — which is not the property under test.
    unreadableFor = [];

    const first = await round(1);
    const second = await round(2);
    const subsystem = ledgerSubsystem([first, second]);
    const signals = convergenceSignals(subsystem);

    expect(signals?.cleanIndependentReviewers).toBe(2);
    expect(signals?.survivedReReviews).toBe(2);
    expect(subsystemHasConverged(subsystem)).toBe(true);
  });

  it('still fails loudly when the ROSTER, not the parse, is too small', async () => {
    // The pre-existing guard, kept. A one-reviewer roster can never converge,
    // which is a configuration error rather than a round that went wrong — so
    // it fails immediately instead of recording rounds towards a verdict it can
    // never reach. Only the UNREADABLE case is recorded-and-stalled instead.
    unreadableFor = [];
    await expect(
      runRefinementRound(context(), {
        bundleName: 'full-spec',
        roundNumber: 1,
        reviewers: [reviewers[0]!],
        consolidate: false,
      }),
    ).rejects.toThrow(/not convergence-eligible/);
  });

  it('refuses the round outright when NO verdict can be read', async () => {
    unreadableFor = ['security', 'sre'];

    // Nothing happened that a ledger entry could honestly describe: no finding,
    // and no reviewer that spoke. Recording it would assert a re-review that
    // never took place.
    await expect(round(1)).rejects.toThrow(/no readable verdict from any reviewer/);
  });

  it('counts an unreadable frame challenge as an OPEN challenge, not an empty one', async () => {
    // `frameChallengeOpenCount === 0` is one of the four gate conditions, so a
    // lens that could not be read used to be a vote for "the frame survives
    // scrutiny". The lens has to SAY the frame survives.
    vi.resetModules();
    vi.doMock('../loops/ask.js', () => ({
      runAh: async (args: string[]) => {
        const outDir = args.find(a => a.startsWith('--out-dir='))!.slice('--out-dir='.length);
        fs.mkdirSync(outDir, { recursive: true });
        fs.writeFileSync(path.join(outDir, 'full-spec.md'), '# File: Architecture.md\n\nBody.\n');
        return '["full-spec"]\n';
      },
      askOne: async () => ({ provider: 'mock', content: 'Reviewed. Nothing to add.\n' }),
      askStructured: async (prompt: string) => {
        if (prompt.includes('Frame Challenge')) {
          return { kind: 'unreadable', reason: 'the lens answered with prose' };
        }
        return { kind: 'value', provider: 'mock', value: { findings: [] } };
      },
    }));
    const { runRefinementRound: freshRound } = await import('../loops/refinement.js');

    const result = await freshRound(context(), {
      bundleName: 'full-spec',
      roundNumber: 1,
      reviewers,
      consolidate: false,
    });

    expect(result.frameChallengeOpenCount).toBeGreaterThan(0);
    const subsystem = ledgerSubsystem([result, { ...result, roundNumber: 2 }]);
    expect(convergenceSignals(subsystem)?.frameChallengeOpenCount).toBeGreaterThan(0);
    expect(subsystemHasConverged(subsystem)).toBe(false);
  });
});
