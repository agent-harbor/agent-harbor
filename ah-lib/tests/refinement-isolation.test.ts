/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Two lenses are two independent perspectives, not one conversation asked twice.
 *
 * `Spec-Writing.md` §"Reviewer diversity and isolation" is the reason the
 * convergence gate is allowed to count reviewers at all: two clean verdicts are
 * evidence only if the second one could have disagreed with the first. Three
 * things make that true, and a round can lose any of them without changing a
 * single signal the ledger records:
 *
 *   1. each review is PINNED to its own reviewer's provider (`include`),
 *   2. each review runs INCOGNITO, so no lens inherits another's transcript,
 *   3. each review carries THAT reviewer's persona rather than a shared one.
 *
 * `ah-lib/tests/ask.test.ts` proves `include` and `incognito` survive the wire to
 * `ah ask`. It cannot prove the ROUND sets them, and until this file existed
 * nothing did: dropping `include: [reviewer.provider]` from `dispatchReview`,
 * flipping its `incognito` to `false`, doing either to `dispatchTriage`, or
 * dropping the roster from the frame-challenge lens each left the whole 179-test
 * `ah-lib` suite green. A campaign that had quietly collapsed onto one chat would
 * have gone on producing "two independent clean reviewers" and converging on it.
 *
 * The frame-challenge lens is asserted here for the same reason it is dispatched
 * to the resolved roster rather than left to the server's default selection: an
 * open frame challenge is gate signal 3, so WHICH model produced it — or failed
 * to — is part of the campaign's evidence.
 *
 * Every assertion is on the options object handed to the dispatch, which is the
 * last point on this side at which the round still owns the decision. Asserting
 * on anything the round wrote afterwards would be asserting on a consequence.
 */

import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { readCompletedSession } from './session-double.js';

let tmp: string;

/** One dispatch the round made, as the round configured it. */
interface Dispatch {
  kind: 'review' | 'triage' | 'frame-challenge';
  label: string;
  prompt: string;
  include?: string[];
  incognito?: boolean;
}

const dispatches: Dispatch[] = [];

const BUNDLE = '# File: Architecture.md\n\nThe `retry_budget_policy` bounds `attempt_ceiling`.\n';

/**
 * A distinct on-topic answer per persona.
 *
 * Distinct matters: the triage prompt embeds the review it is judging, so a
 * per-reviewer token is what lets the test pair a triage dispatch with the
 * reviewer whose findings it carries — and therefore catch a round that pinned
 * every triage to one provider while still making the right NUMBER of calls.
 */
function reviewFor(persona: string): string {
  return `Architecture.md: the \`retry_budget_policy\` bound is unstated (${persona} angle).\n`;
}

/** Which reviewer a dispatched review prompt belongs to, by its persona text. */
function personaOf(prompt: string): string {
  for (const persona of ['security lens', 'sre lens', 'cost lens']) {
    if (prompt.includes(persona)) return persona;
  }
  return 'unknown';
}

vi.mock('../loops/ask.js', () => ({
  runAh: async (args: string[]) => {
    const outDir = args.find(a => a.startsWith('--out-dir='))!.slice('--out-dir='.length);
    fs.mkdirSync(outDir, { recursive: true });
    fs.writeFileSync(path.join(outDir, 'full-spec.md'), BUNDLE);
    return '["full-spec"]\n';
  },
  askOne: async (
    prompt: string,
    label: string,
    options: { include?: string[]; incognito?: boolean },
  ) => {
    dispatches.push({ kind: 'review', label, prompt, ...options });
    return { provider: 'mock', content: reviewFor(personaOf(prompt)) };
  },
  askStructured: async (
    prompt: string,
    label: string,
    _schema: unknown,
    options: { include?: string[]; incognito?: boolean },
  ) => {
    if (prompt.startsWith('# Frame Challenge')) {
      dispatches.push({ kind: 'frame-challenge', label, prompt, ...options });
      return { kind: 'value', provider: 'mock', value: { openChallenges: [] } };
    }
    dispatches.push({ kind: 'triage', label, prompt, ...options });
    // Every reviewer CLEAN, so the round makes its dispatches and then stops:
    // no apply, no checkpoint, nothing between the dispatch and the assertion.
    return { kind: 'value', provider: 'mock', value: { findings: [] } };
  },
}));

vi.mock('@agent-harbor/sdk', () => ({
  sdk: {
    // The durable session read `waitForSession` performs on every exit;
    // `tests/session-double.ts` explains why it must report completion.
    // Called through a wrapper, not passed by reference: `vi.mock` is hoisted
    // above the imports, so touching the binding while the factory object is
    // being built can hit its temporal dead zone.
    readSession: () => readCompletedSession(),
    appendMilestoneEntry: async () => ({}),
    spawnSession: async () => ({ id: 'session-1' }),
    subscribeEvents: async function* () {
      yield { type: 'turn_complete', final: true };
    },
  },
}));

const { runRefinementRound } = await import('../loops/refinement.js');

/** Two lenses on two DIFFERENT models — the roster the spec asks for. */
const TWO_MODELS = [
  { provider: 'alpha', persona: 'security lens', key: 'alpha:security' },
  { provider: 'beta', persona: 'sre lens', key: 'beta:sre' },
];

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

function round(reviewers = TWO_MODELS) {
  return runRefinementRound(context(), {
    bundleName: 'full-spec',
    roundNumber: 1,
    reviewers,
    consolidate: false,
  });
}

const of = (kind: Dispatch['kind']) => dispatches.filter(entry => entry.kind === kind);

beforeEach(() => {
  dispatches.length = 0;
  tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'ah-refine-isolation-'));
  fs.mkdirSync(path.join(tmp, 'specs', 'demo'), { recursive: true });
});

afterEach(() => {
  vi.restoreAllMocks();
  fs.rmSync(tmp, { recursive: true, force: true });
});

describe('a round keeps its reviewers isolated from one another', () => {
  it('makes exactly five dispatches: two reviews, two triages, one frame challenge', async () => {
    // The count is a property, not bookkeeping. A round that asked the
    // frame-challenge lens once per reviewer would still return a plausible
    // `frameChallengeOpenCount` and still record a normal round, while spending
    // the roster's budget on a lens the campaign wanted asked ONCE, from the
    // roster as a whole.
    await round();

    expect(dispatches.map(entry => entry.kind).sort()).toEqual([
      'frame-challenge',
      'review',
      'review',
      'triage',
      'triage',
    ]);
  });

  it('sends each review to exactly one provider — that reviewer’s own', async () => {
    await round();

    const reviews = of('review');
    expect(reviews).toHaveLength(2);
    for (const reviewer of TWO_MODELS) {
      const dispatch = reviews.find(entry => entry.prompt.includes(reviewer.persona));
      expect(dispatch, `no review dispatch carried the ${reviewer.key} persona`).toBeDefined();
      // ONE provider, and that reviewer's. `toEqual` on the array rather than a
      // `toContain`: a round that widened `include` to the whole roster would
      // still contain the right provider, and would still be one conversation.
      expect(dispatch!.include).toEqual([reviewer.provider]);
    }

    // …and the two lenses therefore reached two different models. This is the
    // claim the convergence gate rests on when it counts two clean reviewers.
    expect(new Set(reviews.map(entry => entry.include!.join(',')))).toEqual(
      new Set(['alpha', 'beta']),
    );
  });

  it('runs every review and triage incognito', async () => {
    // A non-incognito chat inherits the profile's history, which is where the
    // previous round's review of this very bundle lives. The second lens would
    // then be agreeing with a transcript rather than with the document.
    await round();

    for (const dispatch of dispatches) {
      expect(
        dispatch.incognito,
        `${dispatch.kind} dispatch "${dispatch.label}" was not incognito`,
      ).toBe(true);
    }
  });

  it('gives each review its own persona, so the two lenses are two lenses', async () => {
    await round();

    const reviews = of('review');
    expect(reviews.filter(entry => entry.prompt.includes('security lens'))).toHaveLength(1);
    expect(reviews.filter(entry => entry.prompt.includes('sre lens'))).toHaveLength(1);
    // Neither prompt carries BOTH personas: a round that concatenated the roster
    // into one framing would satisfy the counts above.
    for (const dispatch of reviews) {
      const carried = ['security lens', 'sre lens'].filter(persona =>
        dispatch.prompt.includes(persona),
      );
      expect(carried).toHaveLength(1);
    }
  });

  it('pins each triage to the provider of the reviewer it is judging', async () => {
    // The triage is the step that decides which findings are genuinely new, so
    // it is as much a per-lens judgement as the review is. Crossing the pairing —
    // judging alpha's findings on beta's model — would silently make the two
    // "independent" verdicts share a judge.
    await round();

    const triages = of('triage');
    expect(triages).toHaveLength(2);
    for (const reviewer of TWO_MODELS) {
      // Paired by the review TEXT the triage prompt embeds, not by call order:
      // order would still line up under exactly the mutation this guards.
      const dispatch = triages.find(entry => entry.prompt.includes(`(${reviewer.persona} angle)`));
      expect(dispatch, `no triage carried the ${reviewer.key} review`).toBeDefined();
      expect(dispatch!.include).toEqual([reviewer.provider]);
      expect(dispatch!.label).toContain(reviewer.key);
    }
  });

  it('sends the frame-challenge lens to the resolved roster', async () => {
    await round();

    const frame = of('frame-challenge');
    expect(frame).toHaveLength(1);
    expect(frame[0].include).toEqual(['alpha', 'beta']);
    expect(frame[0].incognito).toBe(true);
  });

  it('sends the frame challenge to the roster’s DISTINCT providers, not one per reviewer', async () => {
    // Three lenses, two models — the fallback roster `Spec-Writing.md` permits.
    // `include` is a provider list, so it must carry the two distinct models and
    // not three entries, and the lens is still asked exactly once.
    const correlated = [
      { provider: 'alpha', persona: 'security lens', key: 'alpha:security' },
      { provider: 'alpha', persona: 'cost lens', key: 'alpha:cost' },
      { provider: 'beta', persona: 'sre lens', key: 'beta:sre' },
    ];

    await round(correlated);

    expect(of('review')).toHaveLength(3);
    const frame = of('frame-challenge');
    expect(frame).toHaveLength(1);
    expect(frame[0].include).toEqual(['alpha', 'beta']);
    // The reviews are still pinned one model each, including the two that share
    // a model: correlated is not the same as collapsed. Paired by persona rather
    // than by dispatch order, which a concurrent round does not promise.
    for (const reviewer of correlated) {
      const dispatch = of('review').find(entry => entry.prompt.includes(reviewer.persona));
      expect(dispatch, `no review dispatch carried the ${reviewer.key} persona`).toBeDefined();
      expect(dispatch!.include).toEqual([reviewer.provider]);
    }
  });
});
