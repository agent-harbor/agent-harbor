/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A reviewer that reviewed a DIFFERENT subsystem is re-asked, and a reviewer
 * that keeps doing it fails the round.
 *
 * `reviewIsOnTopic` is unit-tested in
 * `packages/workflow-sdk/tests/guardrails.test.ts`. The predicate is not the
 * property: what protects a campaign is the LOOP around it in `dispatchReview` —
 * re-ask once, archive the answer that was thrown away, and refuse the round if
 * the second answer is off-topic too. Until this file existed, a round that
 * called `reviewIsOnTopic` and ignored the answer left the whole suite green, and
 * the convergence gate would have been fed evidence about a subsystem nobody
 * reviewed.
 *
 * The archive half is not bookkeeping either. A rejected answer that were merely
 * discarded would leave an operator unable to tell "the reviewer wandered" from
 * "the reviewer was never asked", and the second attempt is written under its own
 * name so the round's artifacts show both.
 */

import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { readCompletedSession } from './session-double.js';

let tmp: string;

/** The review answers each reviewer gives, in order, keyed by persona lens. */
let scripts: Record<string, string[]> = {};

/** Every triage prompt the round dispatched — the evidence that reached triage. */
const triagePrompts: string[] = [];

/** How many review dispatches each reviewer received. */
let attempts: Record<string, number> = {};

const BUNDLE = '# File: Architecture.md\n\nThe `retry_budget_policy` bounds `attempt_ceiling`.\n';

/** A review that plainly engages THIS subsystem. */
const ON_TOPIC = 'Architecture.md: the `retry_budget_policy` needs a bound on `attempt_ceiling`.\n';

/**
 * A review of somebody else's subsystem.
 *
 * It names a foreign document and shares no distinctive token with the bundle,
 * which is exactly the shape `reviewIsOnTopic` is built to reject — the
 * predicate is deliberately lenient, so a case that merely *reads* off-topic
 * would not exercise the loop.
 */
const OFF_TOPIC = 'Payments.md: the refund window and the chargeback policy are unstated.\n';

/** Which reviewer a dispatched prompt belongs to, by its persona text. */
function lensOf(prompt: string): string {
  if (prompt.includes('security lens')) return 'security';
  return 'sre';
}

vi.mock('../loops/ask.js', () => ({
  runAh: async (args: string[]) => {
    const outDir = args.find(a => a.startsWith('--out-dir='))!.slice('--out-dir='.length);
    fs.mkdirSync(outDir, { recursive: true });
    fs.writeFileSync(path.join(outDir, 'full-spec.md'), BUNDLE);
    return '["full-spec"]\n';
  },
  askOne: async (prompt: string) => {
    const lens = lensOf(prompt);
    const index = attempts[lens] ?? 0;
    attempts[lens] = index + 1;
    const script = scripts[lens] ?? [ON_TOPIC];
    return { provider: 'mock', content: script[Math.min(index, script.length - 1)]! };
  },
  askStructured: async (prompt: string) => {
    if (prompt.includes('Frame Challenge')) {
      return { kind: 'value', provider: 'mock', value: { openChallenges: [] } };
    }
    triagePrompts.push(prompt);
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

const reviewers = [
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

function round() {
  return runRefinementRound(context(), {
    bundleName: 'full-spec',
    roundNumber: 1,
    reviewers,
    consolidate: false,
  });
}

/** The round's artifact directory, where reviews and rejections are archived. */
function roundDir(): string {
  return path.join(tmp, 'work', 'full-spec', 'round-1');
}

beforeEach(() => {
  scripts = {};
  attempts = {};
  triagePrompts.length = 0;
  tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'ah-refine-offtopic-'));
  fs.mkdirSync(path.join(tmp, 'specs', 'demo'), { recursive: true });
});

afterEach(() => {
  vi.restoreAllMocks();
  fs.rmSync(tmp, { recursive: true, force: true });
});

describe('a reviewer that reviewed the wrong subsystem is re-asked', () => {
  it('triages the on-topic retry and archives the answer it threw away', async () => {
    scripts = { security: [OFF_TOPIC, ON_TOPIC] };
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});

    const result = await round();

    // The reviewer was asked TWICE and its clean second answer counts, so the
    // round is a normal round rather than a survivor.
    expect(attempts.security).toBe(2);
    expect(attempts.sre).toBe(1);
    expect(result.reviewers).toEqual(['alpha:security', 'beta:sre']);

    // THE assertion: only the on-topic answer reached triage. A round that
    // re-asked and then triaged the FIRST answer anyway would satisfy the
    // attempt count above and still feed the gate evidence about Payments.md.
    const securityTriage = triagePrompts.find(prompt => prompt.includes('retry_budget_policy'));
    expect(securityTriage, 'the on-topic answer must be the one triaged').toBeDefined();
    expect(
      triagePrompts.some(prompt => prompt.includes('chargeback policy')),
      'the rejected answer must never reach triage',
    ).toBe(false);

    // And the rejected answer is archived under its own name, so the round's
    // artifacts show that a reviewer wandered rather than silently losing it.
    const rejected = path.join(roundDir(), 'review-alpha-security.rejected.md');
    expect(fs.existsSync(rejected)).toBe(true);
    expect(fs.readFileSync(rejected, 'utf8')).toContain('chargeback policy');
    const retry = path.join(roundDir(), 'review-alpha-security.attempt-2.md');
    expect(fs.readFileSync(retry, 'utf8')).toContain('retry_budget_policy');

    expect(warn.mock.calls.map(call => String(call[0])).join('\n')).toMatch(
      /alpha:security reviewed a different subsystem; re-asking/,
    );
    warn.mockRestore();
  });

  it('fails the round, naming the reviewer, when the retry is off-topic too', async () => {
    // No native twin: the retired Rust test only covered the re-ask that
    // succeeded. A round whose reviewer never comes back on topic must not
    // proceed on one lens — the gate counts reviewers, and a round that quietly
    // dropped the wanderer would record a one-reviewer round as if it were the
    // roster the operator configured.
    scripts = { security: [OFF_TOPIC, OFF_TOPIC] };
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});

    await expect(round()).rejects.toThrow(/reviewer alpha:security produced off-topic output/);

    expect(attempts.security, 'the reviewer is re-asked exactly once, then it stops').toBe(2);
    warn.mockRestore();
  });

  it('asks a reviewer that stayed on topic exactly once — the control', async () => {
    // Without this the cases above would also pass against a round that re-asked
    // every reviewer unconditionally, which would double the cost of every
    // campaign while looking identical from the outside.
    scripts = { security: [ON_TOPIC], sre: [ON_TOPIC] };

    await round();

    expect(attempts).toEqual({ security: 1, sre: 1 });
    expect(fs.existsSync(path.join(roundDir(), 'review-alpha-security.rejected.md'))).toBe(false);
  });
});
