/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * `ah spec consolidate` — the pass, and the round it records.
 *
 * ## The two properties this file holds together
 *
 * **A consolidation pass is not a review.** M25's live defect: the pass rewrites
 * documents and reviews nothing, yet it used to record the resolved roster in
 * the round's `reviewers` beside `newMustFixCount: 0` — precisely the shape
 * `roundCountsAsSurvivedReReview` accepts. Two passes over two providers stamped
 * `:status: completed` into the durable ledger with no review having happened at
 * all. The assertion is on the GATE'S reading of the recorded rounds, not on the
 * argument list: a test that only checked `reviewers === []` would pass while the
 * thing that decides convergence stayed wrong.
 *
 * **A consolidation pass does its work, and is held to it.** This half used to be
 * mocked away: `runConsolidationPass` was replaced wholesale by a stub returning
 * `{ contradictionsIntroduced: 0 }`, so the collapse of redundancy, the
 * contradiction accounting, the gutting floor, the fatal voice lint and the
 * `--delivery`-aware checkpoint were all unguarded on the shipped side. Seven
 * separate mutations of the real pass and the loop around it — trusting its own
 * self-report, ignoring its self-report, giving its voice lint a repair budget,
 * dropping its checkpoint, measuring its "before" contradictions after its own
 * rewrite, dropping the regression check in the loop, and holding no document to
 * any guardrail — left the whole 179-test `ah-lib` suite green. The pass now runs
 * for real here, with only the model session and the native seams doubled.
 *
 * ## What is doubled and what is not
 *
 * The consolidating SESSION is doubled, because it is the model. What it writes
 * is therefore this file's fixture, not its assertion — so nothing below asserts
 * on the text the double produced. The assertions are on what the PASS did with
 * it: the contradiction count it charged the round, whether it committed, which
 * documents it committed, and whether it refused.
 */

import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  subsystemHasConverged,
  type LedgerRound,
  type LedgerSubsystem,
} from '@agent-harbor/workflow-sdk';
import { readCompletedSession } from './session-double.js';

let tmp: string;

/** Every round the loop handed to `recordRound`, in order. */
const recorded: (LedgerRound & { bundleFile: string })[] = [];

/** Every native `ah` invocation the pass made — bundling and checkpointing. */
const ahCalls: string[][] = [];

/** The `metadata.phase` of every session the pass spawned, in order. */
const phases: string[] = [];

/** The loop body's promise, so the test can await a `runLoop`-launched body. */
let body: Promise<void> | undefined;

/** What the consolidating session does to the working copy, per test. */
let consolidate: (projectDir: string, roundDir: string) => void = () => {};

/**
 * The campaign's delivery mode, per test.
 *
 * A variable rather than a constant because the pass's `--delivery`
 * passthrough is only assertable against a mode the assertion did not also
 * supply: with `commit` fixed on both sides, a `checkpoint` that hardcoded
 * `--delivery=commit` would satisfy it, and a campaign run under
 * `--delivery branch` would commit to the operator's own branch instead.
 */
let delivery = 'commit';

const projectDir = () => path.join(tmp, 'specs', 'demo');
const roundDir = () => path.join(tmp, 'work', 'full-spec', 'consolidate');

/**
 * A subsystem with both failure modes the pass exists for: a duplicated
 * authority, and one key assigned two mutually exclusive values.
 */
const SEEDED = `# Billing

## Plans

- Pricing authority: Billing service
- Seat charge: $10 per seat

## Enterprise

- Pricing authority: Billing service
- Seat charge: $20 per seat
`;

/** The same subsystem with a single source of truth for both. */
const CONSOLIDATED = `# Billing

## Plans

- Pricing authority: Billing service
- Seat charge: $10 per seat

## Enterprise

- Enterprise plans use the Plans pricing.
`;

/** A subsystem that is already consistent, so a pass can only make it worse. */
const CONSISTENT = `# Billing

## Plans

- Pricing authority: Billing service
- Seat charge: $10 per seat

## Enterprise

- Enterprise plans use the Plans pricing.
- Invoicing cadence: monthly
`;

function seed(text: string): string {
  const doc = path.join(projectDir(), 'Billing.md');
  fs.mkdirSync(projectDir(), { recursive: true });
  fs.writeFileSync(doc, text);
  return doc;
}

/** The pass's self-report, as the session writes it. */
function selfReport(roundDirPath: string, report: unknown): void {
  fs.writeFileSync(path.join(roundDirPath, 'consolidation.json'), JSON.stringify(report));
}

vi.mock('../loops/utils.js', async importOriginal => ({
  ...(await importOriginal<typeof import('../loops/utils.js')>()),
  // `--bundles full-spec`, so the loop consolidates one named subsystem rather
  // than shelling out to subsystem discovery. `flagList` and `goalOf` stay REAL
  // and read this.
  parseArgs: () => ({ flags: { bundles: 'full-spec' }, positional: [] }),
  // The loop reads its domain rather than assuming one (M26). The property
  // under test is domain-agnostic — a consolidation pass reviews nothing in any
  // of the three — so the stub names the domain this test's route takes.
  refinementDomainFromArgs: () => 'spec' as const,
  runLoop: (_name: string, fn: () => Promise<void> | void) => {
    const result = fn();
    body = result instanceof Promise ? result : Promise.resolve();
    // A body that rejects is asserted on below; observe it here so the
    // rejection is never an unhandled one in the gap before the test awaits it.
    void body.catch(() => {});
  },
}));

/**
 * Only the campaign's EDGES are doubled: where the campaign lives
 * (`campaignContextFromArgs`), which subsystems it spans (`resolveBundles`) and
 * the durable ledger writer (`recordRound`, which is the native
 * `ah spec record-round`). `runConsolidationPass` and `bundleSubsystem` are the
 * real ones.
 */
vi.mock('../loops/refinement.js', async importOriginal => ({
  ...(await importOriginal<typeof import('../loops/refinement.js')>()),
  campaignContextFromArgs: () => ({
    projectName: 'demo',
    projectDir: projectDir(),
    ledgerPath: path.join(tmp, 'demo.milestones.org'),
    workDir: path.join(tmp, 'work'),
    domain: 'spec' as const,
    guidance: '',
    delivery,
    ask: {},
  }),
  resolveBundles: async () => ['full-spec'],
  recordRound: async (
    _ctx: unknown,
    _bundleName: string,
    round: LedgerRound & { bundleFile: string },
  ) => {
    recorded.push(structuredClone(round));
    return { milestoneId: 'M1', bundleName: 'full-spec', status: 'in_progress', rounds: [] };
  },
  // Deliberately AVAILABLE and deliberately two reviewers: this is the roster
  // the pre-M25 loop recorded, and the reviewer floor is two. If the lookup is
  // ever re-introduced, the gate loop below converges on the second pass.
  resolveReviewers: () => [
    { provider: 'alpha', persona: 'security lens', key: 'alpha:security' },
    { provider: 'beta', persona: 'sre lens', key: 'beta:sre' },
  ],
}));

vi.mock('../loops/ask.js', () => ({
  runAh: async (args: string[]) => {
    ahCalls.push(args);
    if (args[1] === 'bundle') {
      const outDir = args.find(a => a.startsWith('--out-dir='))!.slice('--out-dir='.length);
      fs.mkdirSync(outDir, { recursive: true });
      // The pack names the document it packed, which is what gives the pass its
      // `topic.files` — and therefore which documents it holds to the floor and
      // reads for contradictions.
      fs.writeFileSync(
        path.join(outDir, 'full-spec.md'),
        `# File: Billing.md\n\n${fs.readFileSync(path.join(projectDir(), 'Billing.md'), 'utf8')}`,
      );
      return '["full-spec"]\n';
    }
    if (args[1] === 'checkpoint') return 'deadbee1\n';
    return '';
  },
  askOne: async () => ({ provider: 'mock', content: '' }),
  askStructured: async () => ({ kind: 'value', provider: 'mock', value: {} }),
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
    spawnSession: async (request: { metadata?: { phase?: string } }) => {
      phases.push(request.metadata?.phase ?? 'unknown');
      if (request.metadata?.phase === 'consolidate') consolidate(projectDir(), roundDir());
      return { id: 'session-1' };
    },
    subscribeEvents: async function* () {
      yield { type: 'turn_complete', final: true };
    },
  },
}));

/** Run `ah spec consolidate` once, freshly. */
async function runConsolidate(): Promise<void> {
  await import('../loops/smart/spec-consolidate.js');
  await body;
}

/** The `ah spec checkpoint` invocations the pass made. */
const checkpoints = () => ahCalls.filter(call => call[0] === 'spec' && call[1] === 'checkpoint');

/** The rounds as the durable ledger would hold them, fed to the real gate. */
function ledgerSubsystem(rounds: LedgerRound[]): LedgerSubsystem {
  return {
    milestoneId: 'M1',
    bundleName: 'full-spec',
    status: 'in_progress',
    rounds,
  };
}

beforeEach(() => {
  tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'ah-consolidate-'));
  recorded.length = 0;
  ahCalls.length = 0;
  phases.length = 0;
  body = undefined;
  consolidate = () => {};
  delivery = 'commit';
  vi.resetModules();
  // The pass narrates every step; the assertions below are the output that
  // matters. `console.warn`/`console.error` are left alone.
  vi.spyOn(console, 'log').mockImplementation(() => {});
});

afterEach(() => {
  vi.restoreAllMocks();
  fs.rmSync(tmp, { recursive: true, force: true });
  vi.resetModules();
});

describe('ah spec consolidate records no reviewers', () => {
  it('records no reviewers, so no number of passes can converge a subsystem', async () => {
    seed(SEEDED);
    consolidate = dir => fs.writeFileSync(path.join(dir, 'Billing.md'), CONSOLIDATED);

    await runConsolidate();

    expect(recorded).toHaveLength(1);
    expect(recorded[0].consolidationPasses).toBe(1);

    // THE property, asserted through the gate rather than through the argument
    // list: repeat the recorded pass as many times as the streak floor could
    // ever ask for, and the gate stays shut every time.
    const passes = Array.from({ length: 6 }, (_, index) => ({
      ...recorded[0],
      roundNumber: index + 1,
    }));
    for (let count = 1; count <= passes.length; count++) {
      expect(
        subsystemHasConverged(ledgerSubsystem(passes.slice(0, count))),
        `${count} consolidation pass(es) must not converge a subsystem`,
      ).toBe(false);
    }

    // And the mechanism, so a failure above names its cause.
    expect(recorded[0].reviewers).toEqual([]);
  });
});

describe('the consolidation pass itself', () => {
  it('charges a pass nothing for resolving a contradiction it inherited, and commits it', async () => {
    // The pass walks into a subsystem that already assigns `Seat charge` two
    // values and leaves it assigning one. `contradictions_introduced` is an
    // ATTRIBUTION, so the pass that cleaned up must be charged zero — a pass
    // charged for what it fixed would fail `ah spec consolidate` for succeeding.
    seed(SEEDED);
    consolidate = dir => fs.writeFileSync(path.join(dir, 'Billing.md'), CONSOLIDATED);

    await runConsolidate();

    expect(recorded).toHaveLength(1);
    expect(recorded[0].contradictionsIntroduced).toBe(0);

    // The rewrite is CHECKED IN, through the delivery-aware native seam, naming
    // the document it actually changed. A pass whose edits never reached the
    // operator would look identical from the ledger's signal columns alone.
    expect(checkpoints()).toHaveLength(1);
    expect(checkpoints()[0]).toContain(`--delivery=${delivery}`);
    expect(checkpoints()[0]).toContain(path.join(projectDir(), 'Billing.md'));
    // …and the sha the seam printed is what reaches the durable round.
    expect(recorded[0].checkpointCommit).toBe('deadbee1');
  });

  it('names the campaign’s OWN delivery mode at the checkpoint seam', async () => {
    // The discriminating half of the assertion above. `--delivery` is the only
    // thing `checkpoint` can get wrong — the policy itself is native, in
    // `SpecCheckpointArgs::run` — and getting it wrong is silent: the pass
    // still commits, just to the wrong place. A campaign started with
    // `--delivery no-commit` asked for its rewrite to be left for review, and a
    // pass that committed it anyway has taken a decision away from the operator.
    delivery = 'no-commit';
    seed(SEEDED);
    consolidate = dir => fs.writeFileSync(path.join(dir, 'Billing.md'), CONSOLIDATED);

    await runConsolidate();

    expect(checkpoints()).toHaveLength(1);
    expect(checkpoints()[0]).toContain('--delivery=no-commit');
    // Exactly one `--delivery`, so the mode cannot be "forwarded" by appending
    // the campaign's on top of a hardcoded default.
    expect(checkpoints()[0].filter(arg => arg.startsWith('--delivery='))).toEqual([
      '--delivery=no-commit',
    ]);
  });

  it('does not check anything in when the pass changed nothing', async () => {
    // The control for the case above. Without it, "the pass commits" would also
    // be satisfied by a pass that ran `ah spec checkpoint` unconditionally,
    // which under `--delivery branch` would open a branch per no-op pass.
    seed(CONSISTENT);
    consolidate = () => {};

    await runConsolidate();

    expect(checkpoints()).toEqual([]);
    expect(recorded[0].checkpointCommit).toBeUndefined();
  });

  it('charges a pass for the contradiction it introduced, whatever the pass says', async () => {
    // The mechanical-over-self-report rule, and the reason the pass reads the
    // documents itself instead of believing `consolidation.json`. The session
    // here leaves `Seat charge` assigned two values and reports a clean pass;
    // a pass that took the report at its word would record a regression as a
    // success and the operator would never hear about it.
    seed(CONSISTENT);
    consolidate = (dir, round) => {
      fs.appendFileSync(path.join(dir, 'Billing.md'), '\n- Seat charge: $20 per seat\n');
      selfReport(round, { contradictionsIntroduced: 0, notes: ['collapsed the Enterprise plans'] });
    };

    // A pass that introduced a contradiction is a regression, and the command
    // fails on it rather than reporting a successful consolidation.
    await expect(runConsolidate()).rejects.toThrow(
      /Consolidation introduced 1 contradiction\(s\) — that is a regression, not a pass\./,
    );

    // …and the round was recorded first, so the evidence outlives the failure.
    expect(recorded).toHaveLength(1);
    expect(recorded[0].contradictionsIntroduced).toBe(1);
  });

  it('believes the self-report when the self-report is the WORSE of the two', async () => {
    // The other half of `max(measured, reported)`. The mechanical reading only
    // sees `KEY: VALUE` assignments; a pass that contradicted itself in prose
    // knows something the reader cannot, and a pass that reported a regression
    // must not have it overwritten by a measurement of zero.
    seed(CONSISTENT);
    consolidate = (dir, round) => {
      fs.appendFileSync(path.join(dir, 'Billing.md'), '\n- Enterprise plans are billed yearly.\n');
      selfReport(round, { contradictionsIntroduced: 2, notes: ['cadence now stated twice'] });
    };

    await expect(runConsolidate()).rejects.toThrow(/Consolidation introduced 2 contradiction/);

    expect(recorded[0].contradictionsIntroduced).toBe(2);
  });

  it('refuses a pass that gutted the document it was rewriting', async () => {
    // The pass regenerates prose wholesale, which is exactly the step the
    // gutting floor exists for: `Spec-Writing.md`'s dogfood regression was 2
    // insertions against 2580 deletions. The refusal must land before the round
    // is recorded and before anything is committed, or the ledger would carry a
    // pass over a document that no longer exists.
    seed(`${SEEDED}${'\n- Refund window: 30 days\n'.repeat(40)}`);
    consolidate = dir => fs.writeFileSync(path.join(dir, 'Billing.md'), '# Billing\n');

    await expect(runConsolidate()).rejects.toThrow(/refusing to accept a gutted document/);

    expect(recorded).toEqual([]);
    expect(checkpoints()).toEqual([]);
  });

  it('fails on the FIRST voice slip — a consolidation pass gets no repair budget', async () => {
    // The apply path spends `MAX_VOICE_REPAIR_PASSES` repair sessions on a
    // history-voice slip, because one stray line must not discard an otherwise
    // complete round. The consolidation pass deliberately does not: it rewrites
    // prose wholesale, so a slip is a symptom of the pass narrating its own
    // edits rather than a stray line worth repairing.
    //
    // Both halves are asserted, because they fail differently. The MESSAGE is
    // the fatal lint's, not the repair loop's "persisted after 2 repair
    // pass(es)" — a pass handed a repair callback would still throw, with the
    // other text. And no `voice-repair` session was spawned at all.
    seed(SEEDED);
    consolidate = dir =>
      fs.appendFileSync(
        path.join(dir, 'Billing.md'),
        '\n- The Enterprise seat charge has been updated to match Plans.\n',
      );

    await expect(runConsolidate()).rejects.toThrow(
      /design-as-planned voice violation: found banned history marker "has been updated"/,
    );

    expect(phases).toEqual(['consolidate']);
    expect(recorded).toEqual([]);
    expect(checkpoints()).toEqual([]);
  });
});
