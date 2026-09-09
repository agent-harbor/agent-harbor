/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * M26: ONE refinement engine, three domains.
 *
 * `ah spec refine`, `ah research refine` and `ah plan refine` now run the same
 * loop script. What tells them apart is `--domain`, and the whole risk of
 * sharing an engine is that the token gets dropped somewhere: a research
 * campaign that reviewed against a spec's framing, or recorded into
 * `.spec-refinement/`, would look completely healthy from the outside — the
 * rounds would land, the gate would move, and the operator would be watching a
 * ledger that never changed.
 *
 * So these tests drive the REAL rigid loop, per domain, and assert the two
 * things a dropped domain gets wrong:
 *
 *   1. the ledger the round is recorded into — asserted on the `--ledger=` the
 *      loop hands the single durable writer, `ah spec record-round`;
 *   2. the framing the reviewer was given.
 *
 * Plus the M15 rule, proven separately in each domain rather than assumed to
 * transfer: an unreadable verdict does not reach `:reviewers:`, so it cannot
 * advance the streak. The durable half of that — what the writer does with a
 * one-reviewer round — is asserted on the real ledger file by
 * `spec::tests::an_unreadable_<domain>_verdict_never_advances_the_durable_gate`.
 */

import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  MIN_CLEAN_INDEPENDENT_REVIEWERS,
  parseRefinementLedger,
  subsystemHasConverged,
  type RefinementDomain,
} from '@agent-harbor/workflow-sdk';
import { readCompletedSession } from './session-double.js';

let tmp: string;

/** Every `ah …` invocation the loop made, in order. */
let ahCalls: string[][] = [];
/** Every review prompt the loop dispatched. */
let reviewPrompts: string[] = [];
/** Every triage prompt the loop dispatched. */
let triagePrompts: string[] = [];
/** Which reviewer lens the triage cannot be read for, this test. */
let unreadableFor: string[] = [];
/**
 * Whether the first round's triage accepts a finding.
 *
 * `Spec-Writing.md` clause 5 refuses to converge a campaign in which no round
 * ever found anything, so a convergence CONTROL has to drive a campaign that
 * found something and then stopped finding things — which is what convergence
 * means. Opt-in rather than always-on: the unreadable-verdict case below asserts
 * the exact `:reviewers:` list of every round, and a seeded finding would give
 * its first round a different one.
 */
let seedFindingInFirstRound = false;
/** How many rounds have been recorded, so the seed applies to the first only. */
let recordedRounds = 0;
/** The loop body's promise, so a `runLoop`-launched body can be awaited. */
let body: Promise<void> | undefined;

/**
 * The bundle a round is packed from, and the round the writer is handed.
 *
 * `runAh` stands in for the native sub-tools. `record-round` is the one that
 * matters: the real writer is exercised on the Rust side, and what this double
 * captures is the ARGUMENT LIST the loop hands it — which ledger, which
 * reviewers — because that is the pair a dropped `--domain` corrupts.
 */
vi.mock('../loops/ask.js', () => ({
  runAh: async (args: string[]) => {
    ahCalls.push([...args]);
    if (args[1] === 'bundle') {
      const outDir = args.find(a => a.startsWith('--out-dir='))!.slice('--out-dir='.length);
      fs.mkdirSync(outDir, { recursive: true });
      fs.writeFileSync(
        path.join(outDir, 'full-spec.md'),
        '# File: Architecture.md\n\nThe `retry_budget_policy` bounds `attempt_ceiling`.\n',
      );
      return '["full-spec"]\n';
    }
    if (args[1] === 'record-round') {
      // Enough of the durable ledger for `recordRound` to read its subsystem
      // back. The FORMAT's single writer is native and is tested there; this
      // reflects the loop's own arguments so the assertions below can be made
      // against what the writer was actually told.
      const ledger = args.find(a => a.startsWith('--ledger='))!.slice('--ledger='.length);
      const reviewers = args.find(a => a.startsWith('--reviewers='))!.slice('--reviewers='.length);
      // Sliced by the FLAG's own length rather than a hand-counted offset:
      // `--new-must-fix=` is 15 characters, and the literal 16 that used to be
      // here dropped the first digit of every value. It went unnoticed because
      // every round this file drove recorded `0`, whose first digit is the
      // whole number — so the double silently reported "nothing found" for a
      // round that found something.
      const flagValue = (flag: string): string =>
        args.find(a => a.startsWith(`${flag}=`))!.slice(flag.length + 1);
      const newMustFix = flagValue('--new-must-fix');
      const frame = flagValue('--frame-challenges');
      fs.mkdirSync(path.dirname(ledger), { recursive: true });
      const existing = fs.existsSync(ledger) ? fs.readFileSync(ledger, 'utf8') : '';
      const roundNumber = (existing.match(/^\*\*\*\* Round /gm) ?? []).length + 1;
      const header =
        existing.length > 0
          ? existing
          : '* Milestones\n\n** M1: full-spec\n:PROPERTIES:\n:status: in_progress\n:subsystem: full-spec\n:END:\n\n';
      fs.writeFileSync(
        ledger,
        `${header}**** Round ${roundNumber}\n:PROPERTIES:\n` +
          `:reviewers: ${reviewers.length > 0 ? reviewers : 'none'}\n` +
          `:new_must_fix_count: ${newMustFix}\n` +
          `:contradictions_introduced: 0\n` +
          `:frame_challenge_open_count: ${frame}\n` +
          `:rounds_since_new_must_fix: ${roundNumber}\n` +
          `:consolidation_passes: 0\n:END:\n\n`,
      );
      recordedRounds += 1;
      return 'needs_changes\n';
    }
    return '';
  },
  askOne: async (prompt: string) => {
    reviewPrompts.push(prompt);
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
    triagePrompts.push(prompt);
    const lens = prompt.includes('security lens') ? 'security' : 'sre';
    if (unreadableFor.includes(lens)) {
      return {
        kind: 'unreadable',
        reason: 'no provider produced the triage in the declared shape',
      };
    }
    if (seedFindingInFirstRound && recordedRounds === 0) {
      return {
        kind: 'value',
        provider: 'mock',
        value: {
          findings: [
            {
              status: 'ACCEPT',
              severity: 'high',
              location: 'Architecture.md',
              section: 'Reliability',
              summary: 'Define retry budgets.',
              instruction: 'Specify bounded retries.',
            },
          ],
        },
      };
    }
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
    // The consolidation pass the cadence fires on a clean round runs as a
    // session; it edits nothing here, so the stream reports one clean turn.
    subscribeEvents: async function* () {
      yield { type: 'status', status: 'completed' };
    },
  },
}));

/** Run the REAL rigid loop for one domain, with the loop's real argv parsing. */
async function runRigidLoop(domain: RefinementDomain, rounds: number): Promise<void> {
  const previous = process.argv;
  process.argv = [
    'node',
    'spec-refine.js',
    `--domain=${domain}`,
    '--project-name=demo',
    `--output-dir=${path.join(tmp, 'specs')}`,
    `--project-dir=${path.join(tmp, 'specs', 'demo')}`,
    `--work-dir=${path.join(tmp, 'work')}`,
    '--bundles=full-spec',
    '--reviewers=alpha:security lens',
    '--reviewers=beta:sre lens',
    `--rounds=${rounds}`,
    '--until-converged',
    '--delivery=no-commit',
  ];
  try {
    vi.resetModules();
    await import('../loops/rigid/spec-refine.js');
    await body;
  } finally {
    process.argv = previous;
  }
}

/** The `ah spec record-round` invocations the loop made. */
function recordRoundCalls(): string[][] {
  return ahCalls.filter(call => call[1] === 'record-round');
}

function flagOf(call: string[], flag: string): string {
  return call.find(a => a.startsWith(`${flag}=`))!.slice(flag.length + 1);
}

beforeEach(() => {
  tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'ah-refine-domains-'));
  fs.mkdirSync(path.join(tmp, 'specs', 'demo'), { recursive: true });
  fs.writeFileSync(
    path.join(tmp, 'specs', 'demo', 'Architecture.md'),
    '# Architecture\n\nThe `retry_budget_policy` bounds `attempt_ceiling`.\n',
  );
  ahCalls = [];
  reviewPrompts = [];
  triagePrompts = [];
  unreadableFor = [];
  seedFindingInFirstRound = false;
  recordedRounds = 0;
  body = undefined;
});

afterEach(() => {
  vi.restoreAllMocks();
  fs.rmSync(tmp, { recursive: true, force: true });
});

// `runLoop` launches the body without awaiting it, so the loop's promise is
// captured here and awaited by the caller.
vi.mock('../loops/utils.js', async importOriginal => {
  const actual = await importOriginal<typeof import('../loops/utils.js')>();
  return {
    ...actual,
    runLoop: (_name: string, fn: () => Promise<void> | void) => {
      const result = fn();
      body = result instanceof Promise ? result : Promise.resolve();
    },
  };
});

describe('one refinement engine, three domains', () => {
  // The ledger directory and the review framing are the two things a dropped
  // `--domain` gets wrong, and each is asserted per domain rather than once for
  // spec and assumed to transfer.
  const cases: Array<{
    domain: RefinementDomain;
    ledgerDir: string;
    framingMarker: string;
    foreignMarkers: string[];
  }> = [
    {
      domain: 'spec',
      ledgerDir: '.spec-refinement',
      framingMarker: 'must-fix design gap',
      foreignMarkers: ['feature gap', 'coherence gap'],
    },
    {
      domain: 'research',
      ledgerDir: '.feature-discovery',
      framingMarker: 'feature gap',
      foreignMarkers: ['must-fix design gap', 'coherence gap'],
    },
    {
      domain: 'plan',
      ledgerDir: '.plan-refinement',
      framingMarker: 'coherence gap',
      foreignMarkers: ['must-fix design gap', 'feature gap'],
    },
  ];

  for (const { domain, ledgerDir, framingMarker, foreignMarkers } of cases) {
    it(`records a ${domain} round into the ${domain} ledger, framed for ${domain}`, async () => {
      await runRigidLoop(domain, 1);

      const calls = recordRoundCalls();
      expect(calls, 'the round reached the durable writer').toHaveLength(1);

      // 1. The ledger. Every domain shares one writer, so the ONLY thing
      //    keeping three campaigns apart on disk is the path handed to it.
      const ledger = flagOf(calls[0]!, '--ledger');
      expect(ledger).toContain(ledgerDir);
      for (const other of cases) {
        if (other.domain === domain) continue;
        expect(
          ledger,
          `a ${domain} round must not land in the ${other.domain} ledger`,
        ).not.toContain(other.ledgerDir);
      }

      // 2. The framing. The shared template carries the round's contract; the
      //    domain fragment carries what the reviewer is looking FOR.
      expect(reviewPrompts.length).toBeGreaterThan(0);
      for (const prompt of reviewPrompts) {
        expect(prompt).toContain(framingMarker);
        for (const foreign of foreignMarkers) {
          expect(
            prompt,
            `a ${domain} review must not carry another domain's framing`,
          ).not.toContain(foreign);
        }
        // No template variable may reach a provider unsubstituted.
        expect(prompt).not.toContain('{{');
      }
      // The triage is framed too, and it is a DIFFERENT fragment: a domain that
      // framed only the review would accept the wrong things as new.
      expect(triagePrompts.length).toBeGreaterThan(0);
      for (const prompt of triagePrompts) {
        expect(prompt).not.toContain('{{');
      }
    });

    it(`refuses to advance the ${domain} streak on an unreadable verdict`, async () => {
      unreadableFor = ['security'];
      await runRigidLoop(domain, 2);

      const calls = recordRoundCalls();
      expect(calls.length).toBeGreaterThan(0);
      for (const call of calls) {
        // THE M15 rule, in this domain. A reviewer nobody could read certified
        // nothing, so it must not reach `:reviewers:` — which is the field the
        // durable gate counts as the round's independent reviewers.
        const reviewers = flagOf(call, '--reviewers').split(',').filter(Boolean);
        expect(reviewers).toEqual(['beta:sre lens']);
        expect(reviewers.length).toBeLessThan(MIN_CLEAN_INDEPENDENT_REVIEWERS);
      }

      // And the gate, read back off the ledger the loop wrote through.
      const ledger = flagOf(calls[0]!, '--ledger');
      const parsed = parseRefinementLedger(fs.readFileSync(ledger, 'utf8'));
      expect(parsed.subsystems).toHaveLength(1);
      expect(subsystemHasConverged(parsed.subsystems[0]!)).toBe(false);
    });

    it(`converges the same ${domain} campaign once both verdicts are readable`, async () => {
      // The control. Without it the case above would also pass against an
      // engine that simply never converges anything, which is not the property.
      //
      // Three rounds, the first of which finds something: that is what a
      // converging campaign LOOKS like under the full gate — a finding, then
      // two independent re-reviews that surface nothing new. A campaign of
      // clean rounds alone is refused by clause 5 in every domain, and using
      // one here would make this control assert a convergence the gate does
      // not grant.
      unreadableFor = [];
      seedFindingInFirstRound = true;
      await runRigidLoop(domain, 3);

      const calls = recordRoundCalls();
      expect(calls.length).toBeGreaterThanOrEqual(3);
      for (const call of calls) {
        expect(flagOf(call, '--reviewers').split(',').filter(Boolean)).toHaveLength(2);
      }
      const ledger = flagOf(calls[0]!, '--ledger');
      const parsed = parseRefinementLedger(fs.readFileSync(ledger, 'utf8'));
      // The productive round reached the ledger, in this domain's own ledger
      // file: clause 5 is a property of the recorded history, so a loop that
      // found something and failed to record it would converge nothing.
      expect(parsed.subsystems[0]!.rounds.filter(round => round.newMustFixCount > 0)).toHaveLength(
        1,
      );
      expect(subsystemHasConverged(parsed.subsystems[0]!)).toBe(true);
    });
  }
});
