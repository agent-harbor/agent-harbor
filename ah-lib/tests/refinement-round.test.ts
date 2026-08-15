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

/** Every `ah` invocation the module under test made. */
const ahCalls: string[][] = [];

vi.mock('../loops/ask.js', () => ({
  runAh: async (args: string[]) => {
    ahCalls.push(args);
    return '';
  },
  askOne: async () => ({ provider: 'mock', content: '' }),
}));

vi.mock('@agent-harbor/sdk', () => ({
  sdk: {
    appendMilestoneEntry: async () => ({}),
  },
}));

const { recordRound } = await import('../loops/refinement.js');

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
  tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'ah-refine-round-'));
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
    // Two consecutive clean rounds from two distinct reviewers, no contradictions
    // introduced, no open frame challenge: the gate is satisfied.
    const ledgerPath = writeLedger([round(1, 0, 1), round(2, 0, 2)]);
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
