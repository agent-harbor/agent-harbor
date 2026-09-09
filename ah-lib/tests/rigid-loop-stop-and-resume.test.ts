/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The rigid refinement loop's three LOOP-level properties: where it stops, what
 * it does when it is started a second time, and what it refuses to dispatch.
 *
 * Everything else about a round — the guardrails, the isolation, the reviewer
 * floor — is asserted per-round elsewhere. These three are properties of the
 * loop AROUND the round, and each of them was previously guarded only by the
 * native Rust engine M26 retired from the shipped binary:
 *
 * 1. **The stop is the durable gate's, not the reviewer's.** A campaign whose
 *    stop condition drifted to "the reviewer had less to say this time" would
 *    look healthy from every round-level assertion in the tree, and would stamp
 *    a subsystem converged off one quiet review. `--rounds` here is set far
 *    above what the scenario needs, so a loop that ignored the gate would run
 *    on and the round count would say so.
 * 2. **A restart resumes off the ledger.** The external watchdog restarts a
 *    killed campaign, and the only thing that stops the restart from redoing
 *    work — or from losing it — is that the round number is re-derived from the
 *    durable ledger every iteration.
 * 3. **A converged subsystem gets no reviewer.** Re-reviewing a closed
 *    subsystem is not a harmless waste: the reviewer roster is the campaign's
 *    scarcest resource, and a round dispatched against a converged subsystem
 *    would record over a closed gate.
 *
 * ## What is doubled and what is not
 *
 * The MODEL is doubled (`askOne` / `askStructured`) and so are the native
 * sub-tools (`ah spec bundle`, `ah spec checkpoint`, `ah spec record-round`).
 * Everything between them is the shipped engine: `runRefinementRound`,
 * `recordRound`, `readSubsystem`, `selectSubsystems`, the real `--rounds`
 * arithmetic in `loops/rigid/spec-refine.ts`, the real ledger parser and the
 * real four-signal gate.
 *
 * The `record-round` double is the one that needs care. The FORMAT's single
 * writer is native and is pinned on the Rust side; what this double does is
 * reflect back, verbatim, the flags the loop handed it — including
 * `--contradictions-introduced` and `--checkpoint-commit`, which the older
 * domain-matrix double hardcoded. That matters here because the gate is read
 * back OFF this file: a double that supplied its own zeros would be asserting
 * its own arithmetic instead of the round's. `:rounds_since_new_must_fix:` is
 * the one field deliberately left out: the native writer DERIVES it rather than
 * being told it, no gate signal reads it, and writing a guess here would be
 * this file inventing ledger content instead of reflecting the loop's.
 */

import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  convergenceSignals,
  MIN_CLEAN_INDEPENDENT_REVIEWERS,
  MIN_SURVIVED_RE_REVIEWS,
  parseRefinementLedger,
  subsystemHasConverged,
  type LedgerSubsystem,
  type RefinementDomain,
} from '@agent-harbor/workflow-sdk';
import { getLedgerPath } from '../loops/utils.js';
import { readCompletedSession } from './session-double.js';

let tmp: string;

/** Every `ah …` invocation the loop made, in order. */
let ahCalls: string[][] = [];
/** Every review dispatch the loop made: its prompt and the label it carried. */
let reviewDispatches: { prompt: string; label: string }[] = [];
/** How many review dispatches the `security` lens has served so far. */
let securityReviews = 0;
/** How many of those the `security` lens answers with a real must-fix gap. */
let dirtyRounds = 0;
/** Monotonic checkpoint shas, so a resumed round's commit is distinguishable. */
let checkpoints = 0;
/** How many apply sessions have edited a document. */
let applyEdits = 0;
/** The loop body's promise, so a `runLoop`-launched body can be awaited. */
let body: Promise<void> | undefined;

/**
 * The phrase the `security` lens uses for a real gap, echoed into the triage
 * prompt by the shipped `unprimed-triage.md` template. The triage double keys
 * off it so an ACCEPT is downstream of a DIRTY review rather than scripted
 * independently — a round whose review went clean must not still be triaged
 * into a finding.
 */
const GAP_MARKER = 'the retry budget is unbounded';

const specsDir = (): string => path.join(tmp, 'specs');
const projectDir = (): string => path.join(specsDir(), 'demo');

/** The ledger path the loop derives, via the shipped derivation. */
function ledgerPath(domain: RefinementDomain = 'spec'): string {
  return path.resolve(getLedgerPath('demo', { projectsDir: specsDir(), domain }));
}

/** The document a named subsystem owns. */
const documentOf = (bundleName: string): string =>
  bundleName === 'beta' ? 'API.md' : 'Architecture.md';

/** Where the loop writes one round's artifacts (bundle, reviews, triage). */
const roundDirOf = (roundNumber: number, bundleName = 'full-spec'): string =>
  path.join(tmp, 'work', bundleName, `round-${roundNumber}`);

vi.mock('../loops/ask.js', () => ({
  runAh: async (args: string[]) => {
    ahCalls.push([...args]);
    if (args[1] === 'bundle') {
      const outDir = args.find(a => a.startsWith('--out-dir='))!.slice('--out-dir='.length);
      // `bundleSubsystem` passes the subsystem name as the sole positional.
      const positional = args.slice(2).filter(a => !a.startsWith('--'));
      const name = positional.at(-1) ?? 'full-spec';
      const doc = documentOf(name);
      fs.mkdirSync(outDir, { recursive: true });
      fs.writeFileSync(
        path.join(outDir, `${name}.md`),
        `# File: ${doc}\n\n${fs.readFileSync(path.join(projectDir(), doc), 'utf8')}`,
      );
      return `${JSON.stringify([name])}\n`;
    }
    if (args[1] === 'checkpoint') {
      checkpoints += 1;
      return `sha${checkpoints}\n`;
    }
    if (args[1] === 'record-round') {
      appendRound(args);
      return 'needs_changes\n';
    }
    return '';
  },
  askOne: async (prompt: string, label: string) => {
    reviewDispatches.push({ prompt, label });
    if (!prompt.includes('security lens')) {
      return {
        provider: 'mock',
        content: 'Reviewed Architecture.md and API.md from the sre lens: nothing new to raise.\n',
      };
    }
    securityReviews += 1;
    const clean = securityReviews > dirtyRounds;
    return {
      provider: 'mock',
      content: clean
        ? 'Reviewed Architecture.md and API.md from the security lens: nothing new to raise.\n'
        : `SEVERITY: HIGH — in Architecture.md and API.md, ${GAP_MARKER}.\n`,
    };
  },
  askStructured: async (prompt: string) => {
    if (prompt.includes('Frame Challenge')) {
      return { kind: 'value', provider: 'mock', value: { openChallenges: [] } };
    }
    if (!prompt.includes(GAP_MARKER)) {
      return { kind: 'value', provider: 'mock', value: { findings: [] } };
    }
    return {
      kind: 'value',
      provider: 'mock',
      value: {
        findings: [
          {
            status: 'ACCEPT',
            severity: 'high',
            // The triage prompt carries the bundle path, which is what says
            // WHICH subsystem is being triaged.
            location: documentOf(/[/\\]beta[/\\]/.test(prompt) ? 'beta' : 'full-spec'),
            section: 'Reliability',
            summary: 'Bound the retry budget.',
            instruction: 'State a bounded retry budget with exponential backoff.',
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
    spawnSession: async (request: { metadata?: { phase?: string; subsystem?: string } }) => {
      // The apply session is the only one that edits: a real diff is what gives
      // the round a real checkpoint, which is what a resume has to keep intact.
      if (request.metadata?.phase === 'apply') {
        applyEdits += 1;
        fs.appendFileSync(
          path.join(projectDir(), documentOf(request.metadata.subsystem ?? 'full-spec')),
          `- Bound retries with exponential backoff (revision ${applyEdits}).\n`,
        );
      }
      return { id: 'session-1' };
    },
    subscribeEvents: async function* () {
      yield { type: 'turn_complete', final: true };
    },
  },
}));

// `runLoop` launches the body without awaiting it, so the loop's promise is
// captured here and awaited by the caller.
vi.mock('../loops/utils.js', async importOriginal => {
  const actual = await importOriginal<typeof import('../loops/utils.js')>();
  return {
    ...actual,
    runLoop: (_name: string, fn: () => Promise<void> | void) => {
      const result = fn();
      body = result instanceof Promise ? result : Promise.resolve();
      void body.catch(() => {});
    },
  };
});

/**
 * Reflect one `ah spec record-round` invocation into the durable ledger.
 *
 * Every signal the gate reads comes from the loop's own flags; nothing is
 * supplied by this double. The round heading number is derived from what the
 * FILE already holds for that subsystem, which is what makes an appended round
 * a second round rather than a rewrite of the first.
 */
function appendRound(args: string[]): void {
  const flag = (name: string): string => {
    const found = args.find(a => a.startsWith(`${name}=`));
    return found === undefined ? '' : found.slice(name.length + 1);
  };
  const ledger = flag('--ledger');
  const bundle = flag('--bundle');
  const reviewers = flag('--reviewers');
  const commit = args.some(a => a.startsWith('--checkpoint-commit='))
    ? flag('--checkpoint-commit')
    : 'none';

  fs.mkdirSync(path.dirname(ledger), { recursive: true });
  const existing = fs.existsSync(ledger) ? fs.readFileSync(ledger, 'utf8') : '* Milestones\n\n';
  // One chunk per `** <id>: <bundle>` heading, plus the prelude at index 0.
  const chunks = existing.split(/^(?=\*\* )/m);
  const heading = `** M-${bundle}: ${bundle}\n`;
  let index = chunks.findIndex(chunk => chunk.startsWith(heading));
  if (index === -1) {
    chunks.push(`${heading}:PROPERTIES:\n:status: in_progress\n:subsystem: ${bundle}\n:END:\n\n`);
    index = chunks.length - 1;
  }
  const roundNumber = (chunks[index]!.match(/^\*\*\*\* Round /gm) ?? []).length + 1;
  chunks[index] =
    `${chunks[index]!.trimEnd()}\n\n**** Round ${roundNumber}\n:PROPERTIES:\n` +
    `:reviewers: ${reviewers.length > 0 ? reviewers : 'none'}\n` +
    `:new_must_fix_count: ${flag('--new-must-fix')}\n` +
    `:contradictions_introduced: ${flag('--contradictions-introduced')}\n` +
    `:frame_challenge_open_count: ${flag('--frame-challenges')}\n` +
    `:consolidation_passes: ${flag('--consolidation-passes')}\n` +
    `:checkpoint_commit: ${commit}\n:END:\n\n`;
  fs.writeFileSync(ledger, chunks.join(''));
}

/** Run the REAL rigid loop once, with the loop's real argv parsing. */
async function runRigidLoop(options: {
  rounds: number;
  bundles: string[];
  domain?: RefinementDomain;
}): Promise<void> {
  const previous = process.argv;
  process.argv = [
    'node',
    'spec-refine.js',
    `--domain=${options.domain ?? 'spec'}`,
    '--project-name=demo',
    `--output-dir=${specsDir()}`,
    `--project-dir=${projectDir()}`,
    `--work-dir=${path.join(tmp, 'work')}`,
    `--bundles=${options.bundles.join(',')}`,
    // Provider names deliberately unlike the subsystem names below, so an
    // assertion about WHICH subsystem was reviewed cannot be satisfied by the
    // reviewer's own key.
    '--reviewers=chatgpt:security lens',
    '--reviewers=gemini:sre lens',
    `--rounds=${options.rounds}`,
    '--until-converged',
    '--delivery=commit',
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
const recordRoundCalls = (): string[][] => ahCalls.filter(call => call[1] === 'record-round');

function subsystemOf(domain: RefinementDomain, bundleName: string): LedgerSubsystem {
  const parsed = parseRefinementLedger(fs.readFileSync(ledgerPath(domain), 'utf8'));
  const found = parsed.subsystems.find(entry => entry.bundleName === bundleName);
  if (!found) throw new Error(`no ${bundleName} subsystem in ${ledgerPath(domain)}`);
  return found;
}

beforeEach(() => {
  tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'ah-rigid-loop-'));
  fs.mkdirSync(projectDir(), { recursive: true });
  fs.writeFileSync(
    path.join(projectDir(), 'Architecture.md'),
    '# Architecture\n\n## Reliability\n\n- Keep the first release simple.\n',
  );
  fs.writeFileSync(
    path.join(projectDir(), 'API.md'),
    '# API\n\n## Reliability\n\n- Keep the first release simple.\n',
  );
  ahCalls = [];
  reviewDispatches = [];
  securityReviews = 0;
  dirtyRounds = 0;
  checkpoints = 0;
  applyEdits = 0;
  body = undefined;
  vi.spyOn(console, 'log').mockImplementation(() => {});
});

afterEach(() => {
  vi.restoreAllMocks();
  fs.rmSync(tmp, { recursive: true, force: true });
});

describe('the rigid loop stops at the durable gate', () => {
  it('runs exactly the rounds the four-signal gate needs, and no more', async () => {
    // Two dirty rounds, then the lens goes clean. The gate needs two SURVIVED
    // re-reviews on top of that, so the campaign is done after four rounds —
    // and the cap is twenty, so a loop that stopped on "the reviewer had less
    // to say" would stop at three and a loop that ignored the gate entirely
    // would run to twenty. Both are the failure this asserts against.
    dirtyRounds = 2;

    await runRigidLoop({ rounds: 20, bundles: ['full-spec'] });

    const subsystem = subsystemOf('spec', 'full-spec');
    expect(
      subsystem.rounds.map(entry => entry.newMustFixCount),
      `the ledger was:\n${fs.readFileSync(ledgerPath(), 'utf8')}`,
    ).toEqual([1, 1, 0, 0]);

    // Each of the four signals, read off the durable ledger rather than off the
    // round objects the loop happened to hold in memory.
    const signals = convergenceSignals(subsystem)!;
    expect(signals.cleanIndependentReviewers).toBeGreaterThanOrEqual(
      MIN_CLEAN_INDEPENDENT_REVIEWERS,
    );
    expect(signals.contradictionsIntroduced).toBe(0);
    expect(signals.frameChallengeOpenCount).toBe(0);
    expect(signals.survivedReReviews).toBeGreaterThanOrEqual(MIN_SURVIVED_RE_REVIEWS);
    expect(subsystemHasConverged(subsystem)).toBe(true);

    // The two dirty rounds each produced a real edit and therefore a real
    // checkpoint; the two clean ones applied nothing and checkpointed nothing.
    // `none` is what the ledger records for a round that committed nothing.
    expect(subsystem.rounds.map(entry => entry.checkpointCommit)).toEqual([
      'sha1',
      'sha2',
      'none',
      'none',
    ]);
  });

  it('reaches the same gate through the same engine in the research domain', async () => {
    // M7's claim, at LOOP level: completeness is the analogue of soundness, and
    // the engine is the same one. The stop shape must therefore be identical,
    // and the coverage ledger must be the research one.
    dirtyRounds = 2;

    await runRigidLoop({ rounds: 20, bundles: ['full-spec'], domain: 'research' });

    expect(ledgerPath('research')).toContain('.feature-discovery');
    expect(
      fs.existsSync(ledgerPath('spec')),
      'a research campaign must not write into the spec ledger',
    ).toBe(false);
    const subsystem = subsystemOf('research', 'full-spec');
    expect(subsystem.rounds.map(entry => entry.newMustFixCount)).toEqual([1, 1, 0, 0]);
    expect(subsystemHasConverged(subsystem)).toBe(true);
  });
});

describe('the rigid loop resumes off the durable ledger', () => {
  it('keeps every committed round across a restart, losing and duplicating none', async () => {
    // The kill: the campaign is capped at two rounds and stops with the gate
    // still open, exactly where an external watchdog would find it.
    dirtyRounds = 2;
    await runRigidLoop({ rounds: 2, bundles: ['full-spec'] });

    const killed = subsystemOf('spec', 'full-spec');
    expect(killed.rounds).toHaveLength(2);
    expect(subsystemHasConverged(killed)).toBe(false);
    const commitsBefore = killed.rounds.map(entry => entry.checkpointCommit);
    expect(commitsBefore).toEqual(['sha1', 'sha2']);
    // The first launch's evidence, on disk under its own round number.
    const firstReview = path.join(roundDirOf(1), 'review-chatgpt-security-lens.md');
    expect(fs.readFileSync(firstReview, 'utf8')).toContain(GAP_MARKER);

    // The relaunch. The reviewer's own counter is deliberately NOT reset: a
    // durable campaign's history is on disk, and the relaunched process must
    // pick up where the killed one left off rather than replaying it.
    const callsBeforeRelaunch = recordRoundCalls().length;
    await runRigidLoop({ rounds: 20, bundles: ['full-spec'] });

    const resumed = subsystemOf('spec', 'full-spec');
    // 2 pre-kill + 2 post-relaunch = 4, and no round is redone: the relaunch
    // recorded exactly the two the gate still needed.
    expect(recordRoundCalls().length - callsBeforeRelaunch).toBe(2);
    expect(resumed.rounds).toHaveLength(4);
    expect(resumed.rounds.map(entry => entry.newMustFixCount)).toEqual([1, 1, 0, 0]);
    expect(subsystemHasConverged(resumed)).toBe(true);

    // THE property: the pre-kill rounds' commits are still there, unchanged. A
    // loop that restarted its numbering would have overwritten Round 1 and 2
    // with the relaunch's clean rounds, and the two commits would be gone.
    expect(resumed.rounds.slice(0, 2).map(entry => entry.checkpointCommit)).toEqual(commitsBefore);

    // And the relaunch's own rounds are the clean ones, so the restart did not
    // re-apply an edit that was already committed.
    expect(resumed.rounds.slice(2).map(entry => entry.checkpointCommit)).toEqual(['none', 'none']);
    expect(applyEdits, 'only the two dirty rounds may edit a document').toBe(2);

    // …and the relaunch NUMBERED its rounds 3 and 4, because the round number
    // is re-derived from the durable ledger and not from this process's own
    // iteration count. This is the half a ledger assertion alone cannot see:
    // `ah spec record-round` derives the round number itself, so a loop that
    // restarted counting at 1 would still produce a well-formed four-round
    // ledger — while writing round 3's reviews over round 1's artifacts and
    // telling the operator it was checkpointing round 1 for the second time.
    expect(fs.readdirSync(path.join(tmp, 'work', 'full-spec')).sort()).toEqual([
      'round-1',
      'round-2',
      'round-3',
      'round-4',
    ]);
    expect(
      ahCalls
        .filter(call => call[1] === 'checkpoint')
        .map(call => call.find(arg => arg.startsWith('--message='))),
    ).toEqual([
      '--message=spec(refine): checkpoint round 1 for full-spec',
      '--message=spec(refine): checkpoint round 2 for full-spec',
    ]);
    // The first launch's review is still where it was written, unread by the
    // relaunch and unoverwritten by it.
    expect(fs.readFileSync(firstReview, 'utf8')).toContain(GAP_MARKER);
  });

  it('dispatches no reviewer for a subsystem the ledger already shows converged', async () => {
    // The reviewer roster is the campaign's scarcest resource and the round is
    // what spends it, so "already converged" has to be decided BEFORE the
    // dispatch. Asserting on `selectSubsystems`' return value would restate the
    // filter; this asserts that nobody was ASKED.
    dirtyRounds = 0;
    // alpha arrives converged: a round that found something, then two clean
    // rounds from two distinct reviewers, no contradictions, no open frame
    // challenge. The productive round is `Spec-Writing.md` clause 5 — a
    // history of clean rounds alone is an inert campaign, which never
    // converges, so seeding one here would silently make this fixture a
    // subsystem that DOES get re-reviewed and the test would stop asserting
    // what it names.
    const ledgerRound = (n: number, mustFix: number): string =>
      `**** Round ${n}\n:PROPERTIES:\n:reviewers: chatgpt:security lens, gemini:sre lens\n` +
      `:new_must_fix_count: ${mustFix}\n:contradictions_introduced: 0\n` +
      ':frame_challenge_open_count: 0\n:consolidation_passes: 1\n' +
      ':checkpoint_commit: none\n:END:\n\n';
    fs.mkdirSync(path.dirname(ledgerPath()), { recursive: true });
    fs.writeFileSync(
      ledgerPath(),
      '* Milestones\n\n' +
        '** M-alpha: alpha\n:PROPERTIES:\n:status: in_progress\n:subsystem: alpha\n:END:\n\n' +
        ledgerRound(1, 2) +
        ledgerRound(2, 0) +
        ledgerRound(3, 0),
    );
    expect(subsystemHasConverged(subsystemOf('spec', 'alpha'))).toBe(true);

    await runRigidLoop({ rounds: 4, bundles: ['alpha', 'beta'] });

    // The dispatch LABEL names the subsystem the reviewer was asked about, and
    // the prompt carries that round's bundle path. Both must be beta's.
    expect(reviewDispatches.length).toBeGreaterThan(0);
    for (const { prompt, label } of reviewDispatches) {
      expect(label, 'a converged subsystem must not be re-reviewed').not.toContain('alpha');
      expect(prompt, 'no round may be packed for a converged subsystem').not.toMatch(
        /[/\\]alpha[/\\]/,
      );
    }
    expect(reviewDispatches.some(entry => entry.label.includes('beta'))).toBe(true);

    // Nor is a round recorded against it: the closed gate stays closed, and
    // alpha's history is exactly the three rounds it arrived with.
    expect(recordRoundCalls().length).toBeGreaterThan(0);
    for (const call of recordRoundCalls()) {
      expect(call).toContain('--bundle=beta');
    }
    expect(subsystemOf('spec', 'alpha').rounds).toHaveLength(3);
  });
});
