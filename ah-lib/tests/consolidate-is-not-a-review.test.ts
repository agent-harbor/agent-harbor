/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * THE regression test for M25's live defect, on the route `ah spec consolidate`
 * actually takes in the Spec domain.
 *
 * A consolidation pass rewrites documents. It reviews nothing. It used to record
 * the resolved roster in the round's `reviewers` beside `newMustFixCount: 0`,
 * and that is precisely the shape `roundCountsAsSurvivedReReview` accepts — so
 * two consolidation passes over two providers stamped `:status: completed` into
 * the durable ledger with no review having happened at all.
 *
 * The assertion is on the GATE'S reading of the recorded rounds, not on the
 * argument list: a test that only checked `reviewers === []` would pass while
 * the thing that decides convergence stayed wrong.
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

let tmp: string;

/** Every round the loop handed to `recordRound`, in order. */
const recorded: (LedgerRound & { bundleFile: string })[] = [];

/** The loop body's promise, so the test can await a `runLoop`-launched body. */
let body: Promise<void> | undefined;

vi.mock('../loops/utils.js', () => ({
  parseArgs: () => ({
    positional: [],
    flags: {},
    'project-name': 'demo',
  }),
  flagList: () => ['full-spec'],
  goalOf: () => '',
  // The loop reads its domain rather than assuming one (M26). The property
  // under test is domain-agnostic — a consolidation pass reviews nothing in any
  // of the three — so the stub names the domain this test's route takes.
  refinementDomainFromArgs: () => 'spec' as const,
  runLoop: (_name: string, fn: () => Promise<void> | void) => {
    const result = fn();
    body = result instanceof Promise ? result : Promise.resolve();
  },
}));

vi.mock('../loops/refinement.js', () => ({
  campaignContextFromArgs: () => ({
    projectName: 'demo',
    projectDir: path.join(tmp, 'specs', 'demo'),
    ledgerPath: path.join(tmp, 'demo.milestones.org'),
    workDir: path.join(tmp, 'work'),
    domain: 'spec' as const,
    delivery: 'commit',
  }),
  resolveBundles: async () => ['full-spec'],
  bundleSubsystem: async () => {
    const bundlePath = path.join(tmp, 'work', 'full-spec.md');
    fs.mkdirSync(path.dirname(bundlePath), { recursive: true });
    fs.writeFileSync(bundlePath, '# File: Architecture.md\n\nBounded retries.\n');
    return bundlePath;
  },
  // A pass that collapsed something and introduced no contradiction: the most
  // favourable possible outcome, so nothing but the empty roster is standing
  // between these rounds and a convergence claim.
  runConsolidationPass: async () => ({
    contradictionsIntroduced: 0,
    checkpointCommit: 'abc1234',
    notes: [],
  }),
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
  body = undefined;
});

afterEach(() => {
  fs.rmSync(tmp, { recursive: true, force: true });
  vi.resetModules();
});

describe('ah spec consolidate', () => {
  it('records no reviewers, so no number of passes can converge a subsystem', async () => {
    await import('../loops/smart/spec-consolidate.js');
    await body;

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
