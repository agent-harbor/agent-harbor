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
  type RefinementDomain,
} from '@agent-harbor/workflow-sdk';

let tmp: string;

/**
 * Every session the round spawned, in order.
 *
 * A round's EDITS all run as sessions — the apply, the voice repair and the
 * consolidation pass — so "no session was spawned" is the mechanical statement
 * of "the round refused before it could touch a document".
 */
let spawned: string[] = [];

/**
 * Which reviewers the triage lens can be read for, per test.
 *
 * Keyed on the REVIEW text carried in the triage prompt, not on call order:
 * both reviewers are triaged in the same round and a positional script would
 * answer whichever call happened to land first.
 */
let unreadableFor: string[] = [];

/**
 * Which reviewer a dispatched prompt belongs to.
 *
 * Attribution is by the reviewer's own PERSONA text rather than by call order:
 * the reviewers of one round are dispatched concurrently, so a positional
 * script would answer for whichever call happened to land first — and a test
 * that cannot tell the reviewers apart cannot assert WHICH of them reached the
 * ledger, only how many did.
 */
function lensOf(prompt: string): string {
  if (prompt.includes('security lens')) return 'security';
  if (prompt.includes('cost lens')) return 'cost';
  return 'sre';
}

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
    const lens = lensOf(prompt);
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
    const lens = lensOf(prompt);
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
    spawnSession: async (request: { metadata?: { phase?: string } }) => {
      spawned.push(request.metadata?.phase ?? 'unknown');
      return { id: 'session-1' };
    },
    // A spawned session has to be able to COMPLETE here, or "the round edited
    // something" would surface as a missing-mock crash rather than as the
    // assertion it belongs to.
    subscribeEvents: async function* () {
      yield { type: 'turn_complete', final: true };
    },
  },
}));

const { runRefinementRound, MIN_INDEPENDENT_REVIEWERS } = await import('../loops/refinement.js');

function context(domain: RefinementDomain = 'spec') {
  return {
    projectName: 'demo',
    projectDir: path.join(tmp, 'specs', 'demo'),
    ledgerPath: path.join(tmp, 'demo.milestones.org'),
    workDir: path.join(tmp, 'work'),
    domain,
    guidance: '',
    delivery: 'commit',
    ask: {},
  };
}

const reviewers = [
  { provider: 'alpha', persona: 'security lens', key: 'alpha:security' },
  { provider: 'beta', persona: 'sre lens', key: 'beta:sre' },
];

/** A third perspective, for the rounds that need more reviewers than the floor. */
const thirdReviewer = { provider: 'gamma', persona: 'cost lens', key: 'gamma:cost' };

async function round(
  roundNumber: number,
  domain: RefinementDomain = 'spec',
): Promise<LedgerRound & { bundleFile: string }> {
  return runRefinementRound(context(domain), {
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
function renderLedger(rounds: LedgerRound[]): string {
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
  return `* Milestones\n\n** M1: full-spec\n:PROPERTIES:\n:status: in_progress\n:subsystem: full-spec\n:END:\n\n${body}`;
}

function ledgerSubsystem(rounds: LedgerRound[]): LedgerSubsystem {
  const parsed = parseRefinementLedger(renderLedger(rounds)).subsystems[0];
  if (!parsed) throw new Error('the rendered ledger did not parse');
  return parsed;
}

beforeEach(() => {
  unreadableFor = [];
  spawned = [];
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

  // The pre-existing guard, kept and sharpened. A one-reviewer roster can never
  // converge, which is a configuration error rather than a round that went
  // wrong — so it fails immediately instead of recording rounds towards a
  // verdict it can never reach. Only the UNREADABLE case is
  // recorded-and-stalled instead.
  //
  // Two things beyond "it throws" are asserted, and neither is decoration:
  //
  //  - The refusal lands BEFORE the round edits anything. A round that reviewed,
  //    applied, consolidated and only then noticed its roster was too small
  //    would still throw this error while having rewritten the documents it was
  //    refusing to certify. `consolidate: true` is what makes that assertable:
  //    without it the round has no edit to skip and "nothing was touched" would
  //    be true of any ordering.
  //  - The floor is domain-INDEPENDENT. One facet angle cannot certify a
  //    research catalog complete, and one lens cannot certify a plan coherent,
  //    for exactly the reason one reviewer cannot certify a spec sound; the
  //    round applies `MIN_INDEPENDENT_REVIEWERS` with no domain branch and this
  //    is what would notice a branch appearing.
  for (const domain of ['spec', 'research', 'plan'] as const) {
    it(`still fails loudly when the ROSTER, not the parse, is too small (${domain})`, async () => {
      unreadableFor = [];
      const document = path.join(tmp, 'specs', 'demo', 'Architecture.md');
      const seeded = '# Architecture\n\n## Reliability\n\n- Keep the first release simple.\n';
      fs.writeFileSync(document, seeded);

      await expect(
        runRefinementRound(context(domain), {
          bundleName: 'full-spec',
          roundNumber: 1,
          reviewers: [reviewers[0]!],
          consolidate: true,
        }),
      ).rejects.toThrow(/not convergence-eligible/);

      expect(spawned, 'the round must refuse before it runs any editing session').toEqual([]);
      expect(fs.readFileSync(document, 'utf8'), 'the documents are left byte-identical').toBe(
        seeded,
      );
    });
  }

  it('names only the readable reviewers in the ledger when THREE were dispatched', async () => {
    // M21's read-reviewers-only rule, at the size that can tell the rule apart
    // from its near-misses. With two reviewers and one unreadable, "record the
    // reviewers that were read", "record all but one" and "record however many
    // could be read, in roster order" all produce the same one-element answer.
    // Three dispatched and one unreadable separates them: the answer has to be
    // the TWO that spoke, by identity.
    unreadableFor = ['cost'];

    const result = await runRefinementRound(context(), {
      bundleName: 'full-spec',
      roundNumber: 1,
      reviewers: [...reviewers, thirdReviewer],
      consolidate: false,
    });

    // THE assertion is on the DURABLE artifact's text. `:reviewers:` is the
    // field `convergenceSignals` counts, so a round that held the right list in
    // memory and rendered the wrong one on disk would be a converging campaign
    // with no test to say otherwise.
    const text = renderLedger([result]);
    expect(text).toContain(':reviewers: alpha:security,beta:sre');
    expect(text, 'a reviewer nobody could read certified nothing').not.toContain('gamma:cost');

    const signals = convergenceSignals(ledgerSubsystem([result]));
    expect(signals?.cleanIndependentReviewers).toBe(2);
  });

  // The round's OTHER refusal, and it is domain-independent for the same reason
  // the roster floor above is: a research catalog nobody could read is no more
  // certified complete than a spec nobody could read is certified sound. The two
  // refusals sit in adjacent branches of one block, so a domain branch is as
  // easy to introduce here as there — and until this loop existed, only the
  // `spec` leg was ever driven, so a branch excluding research and plan left the
  // whole suite green.
  for (const domain of ['spec', 'research', 'plan'] as const) {
    it(`refuses the round outright when NO verdict can be read (${domain})`, async () => {
      unreadableFor = ['security', 'sre'];

      // Nothing happened that a ledger entry could honestly describe: no finding,
      // and no reviewer that spoke. Recording it would assert a re-review that
      // never took place.
      await expect(round(1, domain)).rejects.toThrow(/no readable verdict from any reviewer/);
    });
  }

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
