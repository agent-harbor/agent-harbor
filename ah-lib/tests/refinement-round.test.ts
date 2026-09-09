/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The properties of a refinement round that a loop must not be able to lose.
 *
 * The one asserted hardest here is that **the mechanical convergence gate has
 * the final say**. That is the whole difference between the fixed-loop modes and
 * `agentic`: in `agentic` the supervising agent ends its own turn, so the stop is
 * the agent's judgement; in `rigid`/`smart` the stop is deterministic, and no
 * loop — and no Manager inside one — may declare a victory the durable ledger
 * does not support. If `recordRound` ever started trusting the round object it
 * was handed instead of re-reading the ledger, these tests fail.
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
import { readCompletedSession } from './session-double.js';

/** Every `ah` invocation the module under test made. */
const ahCalls: string[][] = [];

/** The options every review/triage/frame-challenge dispatch was given, in order. */
const dispatchOptions: Array<{ label: string; modality?: string }> = [];

/** What the apply session does to the working copy, per test. */
let applyEdit: (projectDir: string) => void = () => {};

const projectDirOf = () => path.join(tmp, 'specs', 'demo');

vi.mock('../loops/ask.js', () => ({
  runAh: async (args: string[]) => {
    ahCalls.push(args);
    if (args[1] === 'checkpoint') return 'deadbee\n';
    if (args[1] === 'bundle') {
      const outDir = args.find(a => a.startsWith('--out-dir='))!.slice('--out-dir='.length);
      fs.mkdirSync(outDir, { recursive: true });
      fs.writeFileSync(
        path.join(outDir, 'full-spec.md'),
        '# File: Pricing.md\n\nThe `seat charge` is the per-seat price.\n',
      );
      return '["full-spec"]\n';
    }
    return '';
  },
  askOne: async (prompt: string, label: string, options: { modality?: string }) => {
    dispatchOptions.push({ label, modality: options?.modality });
    void prompt;
    return { provider: 'mock', content: 'Reviewed Pricing.md: the `seat charge` needs a value.\n' };
  },
  askStructured: async (
    prompt: string,
    label: string,
    _schema: unknown,
    options: { modality?: string },
  ) => {
    dispatchOptions.push({ label, modality: options?.modality });
    if (prompt.includes('Frame Challenge')) {
      return { kind: 'value', provider: 'mock', value: { openChallenges: [] } };
    }
    return {
      kind: 'value',
      provider: 'mock',
      value: {
        findings: [
          {
            status: 'ACCEPT',
            severity: 'high',
            location: 'Pricing.md',
            section: 'Pricing',
            summary: 'State the seat charge.',
            instruction: 'Give the seat charge a value.',
          },
        ],
      },
    };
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
    spawnSession: async (request: { metadata?: { phase?: string } }) => {
      if (request.metadata?.phase === 'apply') applyEdit(projectDirOf());
      return { id: 'session-1' };
    },
    subscribeEvents: async function* () {
      yield { type: 'turn_complete', final: true };
    },
  },
}));

const { recordRound, runRefinementRound } = await import('../loops/refinement.js');

let tmp: string;

/** A round block in the exact shape `ah spec record-round` writes. */
function round(n: number, mustFix: number, since: number): string {
  return `**** Round ${n}
     :PROPERTIES:
     :reviewers: mock:alpha, mock:beta
     :new_must_fix_count: ${mustFix}
     :contradictions_introduced: 0
     :frame_challenge_open_count: 0
     :rounds_since_new_must_fix: ${since}
     :consolidation_passes: 1
     :convergence_verdict: pending
     :checkpoint_commit: none
     :END:

     Accepted finding summaries:
     - none
`;
}

function writeLedger(rounds: string[]): string {
  const ledgerPath = path.join(tmp, 'demo.milestones.org');
  fs.writeFileSync(
    ledgerPath,
    `#+TITLE: Spec Refinement Ledger

* Milestones

** M1: full-spec
   :PROPERTIES:
   :status: in_progress
   :subsystem: full-spec
   :latest_round: ${rounds.length}
   :END:

${rounds.join('\n')}
*** Outstanding Tasks
    - [ ] Continue refinement rounds
`,
  );
  return ledgerPath;
}

function context(ledgerPath: string) {
  return {
    projectName: 'demo',
    projectDir: path.join(tmp, 'specs', 'demo'),
    ledgerPath,
    workDir: path.join(tmp, 'work'),
    domain: 'spec' as const,
    guidance: '',
    delivery: 'commit',
    ask: {},
  };
}

/** A round that claims, on its own authority, to have converged. */
function claimedConvergedRound() {
  return {
    bundleFile: path.join(tmp, 'full-spec.md'),
    roundNumber: 2,
    reviewers: ['mock:alpha', 'mock:beta'],
    newMustFixCount: 0,
    contradictionsIntroduced: 0,
    frameChallengeOpenCount: 0,
    roundsSinceNewMustFix: 99,
    consolidationPasses: 1,
    convergenceVerdict: 'converged',
  };
}

beforeEach(() => {
  ahCalls.length = 0;
  dispatchOptions.length = 0;
  applyEdit = () => {};
  tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'ah-refine-round-'));
  fs.mkdirSync(path.join(tmp, 'specs', 'demo'), { recursive: true });
  fs.writeFileSync(path.join(tmp, 'full-spec.md'), '# File: Architecture.md\n\ncontent\n');
});

afterEach(() => {
  vi.restoreAllMocks();
  fs.rmSync(tmp, { recursive: true, force: true });
});

describe('recordRound', () => {
  it('writes the round through the single native ledger writer', async () => {
    const ledgerPath = writeLedger([round(1, 0, 1), round(2, 0, 2)]);
    await recordRound(context(ledgerPath), 'full-spec', claimedConvergedRound());

    const recordCall = ahCalls.find(call => call[0] === 'spec' && call[1] === 'record-round');
    expect(recordCall, `ah calls were: ${JSON.stringify(ahCalls)}`).toBeDefined();
    expect(recordCall).toContain(`--ledger=${ledgerPath}`);
    expect(recordCall).toContain('--bundle=full-spec');
    expect(recordCall).toContain('--new-must-fix=0');
  });

  it('refuses a convergence the ledger does not support, whatever the round claims', async () => {
    // One clean round is not two, so the four-signal gate is not satisfied. The
    // round object says `converged`; the ledger says otherwise, and the ledger
    // wins. A loop (or a Manager inside one) cannot talk its way past the gate.
    const ledgerPath = writeLedger([round(1, 3, 0), round(2, 0, 1)]);
    const claim = claimedConvergedRound();

    const subsystem = await recordRound(context(ledgerPath), 'full-spec', claim);

    expect(subsystem.bundleName).toBe('full-spec');
    expect(claim.convergenceVerdict).toBe('pending');
  });

  it('reports convergence when — and only when — the ledger itself carries it', async () => {
    // A round that found something, then two consecutive clean rounds from two
    // distinct reviewers, no contradictions introduced, no open frame
    // challenge: the gate is satisfied. The productive first round is what
    // `Spec-Writing.md` clause 5 asks for — clean rounds alone are an inert
    // campaign, which the gate refuses.
    const ledgerPath = writeLedger([round(1, 3, 0), round(2, 0, 1), round(3, 0, 2)]);
    const claim = { ...claimedConvergedRound(), convergenceVerdict: 'pending' };

    await recordRound(context(ledgerPath), 'full-spec', claim);

    expect(claim.convergenceVerdict).toBe('converged');
  });

  it('re-derives the clean streak from the ledger rather than trusting the caller', async () => {
    const ledgerPath = writeLedger([round(1, 3, 0), round(2, 0, 1)]);
    const claim = claimedConvergedRound();

    await recordRound(context(ledgerPath), 'full-spec', claim);

    // The caller said 99; the ledger's last round says 1.
    expect(claim.roundsSinceNewMustFix).toBe(1);
  });

  it('fails loudly when the ledger write left no subsystem behind', async () => {
    const ledgerPath = writeLedger([round(1, 0, 1)]);
    await expect(
      recordRound(context(ledgerPath), 'never-bundled', claimedConvergedRound()),
    ).rejects.toThrow(/did not leave a never-bundled subsystem/);
  });
});

/**
 * Contradiction accounting, asserted where it is WIRED rather than where it is
 * implemented.
 *
 * `newlyIntroducedContradictions` is unit-tested in
 * `packages/workflow-sdk/tests/guardrails.test.ts` ("charges a round only for the
 * contradictions it introduced"). Nothing drove it through a round and onto the
 * signal the durable gate reads, so a round that stopped snapshotting — or that
 * snapshotted AFTER its own apply, which is the easy mistake — would leave the
 * helper's tests green and the campaign converging over a spec that assigns one
 * key two values.
 *
 * The reviewer roster recorded here carries a second property: these reviewers
 * were READ and DIRTY, which is the one combination no other test in the tree
 * exercises. `:reviewers:` is M21's read-reviewers-only signal, and filtering it
 * by the CLEAN reviewers instead of the READ ones is a one-word change that no
 * assertion anywhere would have caught.
 */
describe('a round charges itself for the contradictions IT introduced', () => {
  const reviewers = [
    { provider: 'alpha', persona: 'security', key: 'alpha:security' },
    { provider: 'beta', persona: 'sre', key: 'beta:sre' },
  ];

  function roundContext(delivery = 'commit') {
    return {
      projectName: 'demo',
      projectDir: projectDirOf(),
      ledgerPath: path.join(tmp, 'demo.milestones.org'),
      workDir: path.join(tmp, 'work'),
      domain: 'spec' as const,
      guidance: '',
      delivery,
      ask: { modality: 'deep-think' as const },
    };
  }

  function seedPricing(text: string): string {
    const doc = path.join(projectDirOf(), 'Pricing.md');
    fs.writeFileSync(doc, text);
    return doc;
  }

  function runOneRound(delivery?: string) {
    return runRefinementRound(roundContext(delivery), {
      bundleName: 'full-spec',
      roundNumber: 1,
      reviewers,
      consolidate: false,
    });
  }

  /** The round's signals as the DURABLE ledger would hold them. */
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
    const text =
      `* Milestones\n\n** M1: full-spec\n:PROPERTIES:\n:status: in_progress\n` +
      `:subsystem: full-spec\n:END:\n\n${body}`;
    const parsed = parseRefinementLedger(text).subsystems[0];
    if (!parsed) throw new Error('the rendered ledger did not parse');
    return parsed;
  }

  it('records the contradiction its apply introduced, and the gate stays shut', async () => {
    // A single source of truth going in…
    const doc = seedPricing('# Pricing\n\n## Pricing\n\nSeat charge: $12\n');
    // …and an apply that assigns the same key a second value.
    applyEdit = () => {
      fs.appendFileSync(doc, '\nSeat charge: $18\n');
    };

    const result = await runOneRound();

    expect(result.contradictionsIntroduced).toBeGreaterThanOrEqual(1);

    // THE assertion: the gate the ledger drives refuses to converge a subsystem
    // whose latest round left a key with two values. Asserting only the count
    // would restate the round's arithmetic; asserting the gate is the property.
    const subsystem = ledgerSubsystem([
      // Round 1 keeps this round's real must-fix count, so clause 5 is
      // satisfied and the ONLY thing holding the gate shut below is the
      // contradiction. Zeroing it would refuse this subsystem for inertness
      // instead, and the assertion would stop being about contradictions.
      { ...result, roundNumber: 1, roundsSinceNewMustFix: 0 },
      { ...result, roundNumber: 2, newMustFixCount: 0, roundsSinceNewMustFix: 1 },
      { ...result, roundNumber: 3, newMustFixCount: 0, roundsSinceNewMustFix: 2 },
    ]);
    expect(convergenceSignals(subsystem)?.contradictionsIntroduced).toBeGreaterThanOrEqual(1);
    expect(convergenceSignals(subsystem)?.roundsWithFindings).toBeGreaterThan(0);
    expect(subsystemHasConverged(subsystem)).toBe(false);
  });

  it('does NOT charge the round for a contradiction it inherited', async () => {
    // The attribution half, and the reason the round snapshots BEFORE its apply
    // rather than simply counting what it can see afterwards. Without this the
    // case above would pass against a round that charged itself for every
    // contradiction in the document, which would stall every campaign that
    // inherited one.
    const doc = seedPricing('# Pricing\n\n## Pricing\n\nSeat charge: $12\n\nSeat charge: $18\n');
    applyEdit = () => {
      fs.appendFileSync(doc, '\nRetries are bounded.\n');
    };

    const result = await runOneRound();

    expect(result.contradictionsIntroduced).toBe(0);
    // Round 1 keeps this round's REAL must-fix count — both reviewers were read
    // and both were dirty — so the history satisfies clause 5 and the two clean
    // re-reviews behind it are what the gate is left deciding on. Overriding it
    // to zero would make this a campaign that never found anything, which the
    // gate refuses for a reason that has nothing to do with contradictions.
    const subsystem = ledgerSubsystem([
      { ...result, roundNumber: 1, roundsSinceNewMustFix: 0 },
      { ...result, roundNumber: 2, newMustFixCount: 0, roundsSinceNewMustFix: 1 },
      { ...result, roundNumber: 3, newMustFixCount: 0, roundsSinceNewMustFix: 2 },
    ]);
    expect(subsystemHasConverged(subsystem)).toBe(true);
  });

  it('names every reviewer whose verdict was READ, including the dirty ones', async () => {
    // M21's rule is read-reviewers-only, NOT clean-reviewers-only. Every other
    // test of `:reviewers:` in the tree has a round whose read reviewers are also
    // its clean ones, so `readReviewers` and `cleanReviewers` produce the same
    // list and the two rules are indistinguishable. Here both reviewers returned
    // findings: they are read and DIRTY, and a round that filtered on
    // cleanliness would record an empty roster for a round two reviewers plainly
    // spoke in.
    seedPricing('# Pricing\n\n## Pricing\n\nSeat charge: $12\n');

    const result = await runOneRound();

    expect(result.newMustFixCount).toBeGreaterThan(0);
    expect(result.reviewers).toEqual(['alpha:security', 'beta:sre']);

    // …and on the ARGUMENT that carries the list to the durable writer. This
    // engine never renders `:reviewers:` itself — `ah spec record-round` does,
    // and the native writer's rendering is pinned by the parity fixture — so
    // `--reviewers=` is the last point on the TypeScript side at which the list
    // is still this round's to get wrong. Re-parsing a ledger this test rendered
    // from `result` would only restate the assertion above.
    writeLedger([round(1, 0, 1)]); // `recordRound` re-reads the ledger the native writer keeps.
    await recordRound(roundContext(), 'full-spec', result);
    const recordCall = ahCalls.find(call => call[0] === 'spec' && call[1] === 'record-round');
    expect(recordCall, `ah calls were: ${JSON.stringify(ahCalls)}`).toContain(
      '--reviewers=alpha:security,beta:sre',
    );
  });

  /**
   * The delivery mode the round hands its checkpoint.
   *
   * The POLICY behind `--delivery` is native and stays native: `no-commit`
   * records a sentinel instead of a sha, `branch` commits on a branch the
   * campaign front end already switched to, and both live in
   * `SpecCheckpointArgs::run` (`crates/ah-cli/src/spec.rs`), which is what this
   * engine shells out to. So the only thing the ROUND can get wrong is which
   * mode it names — and it is asserted over more than one mode deliberately.
   * With a single `commit` fixture the assertion is satisfied by a `checkpoint`
   * that hardcodes `--delivery=commit`, and a campaign run under
   * `--delivery no-commit` would then commit work the operator asked to review
   * first, silently, with a ledger that looks perfectly healthy.
   */
  it.each(['no-commit', 'branch'])(
    'forwards the campaign delivery mode `%s` to the native checkpoint seam',
    async delivery => {
      const doc = seedPricing('# Pricing\n\n## Pricing\n\nSeat charge: $12\n');
      applyEdit = () => {
        fs.appendFileSync(doc, '\nRetries are bounded.\n');
      };

      await runOneRound(delivery);

      const checkpoint = ahCalls.find(call => call[0] === 'spec' && call[1] === 'checkpoint');
      expect(checkpoint, `ah calls were: ${JSON.stringify(ahCalls)}`).toBeDefined();
      // Exactly one `--delivery`, so a hardcoded default cannot be "corrected"
      // by appending the campaign's mode after it — the last one would win at
      // the CLI and the first would still be wrong for anything that reads the
      // argument list.
      expect(checkpoint!.filter(arg => arg.startsWith('--delivery='))).toEqual([
        `--delivery=${delivery}`,
      ]);
      // …and the document the round touched is what is being checkpointed.
      expect(checkpoint).toContain(doc);
    },
  );

  it('gives every dispatch the campaign context ONE resolved modality', async () => {
    // The modality is decided once, in `campaignContextFromArgs`, and spread into
    // every dispatch. A dispatch that re-decided it — or that dropped the spread
    // and let the server pick — would send some of a round's lenses to a
    // different thinking budget than the others, and the round's evidence would
    // no longer be comparable across reviewers.
    seedPricing('# Pricing\n\n## Pricing\n\nSeat charge: $12\n');

    await runOneRound();

    // Two reviews, two triages and the frame-challenge lens.
    expect(dispatchOptions.length).toBeGreaterThanOrEqual(5);
    expect(dispatchOptions.map(entry => entry.modality)).toEqual(
      dispatchOptions.map(() => 'deep-think'),
    );
  });
});
