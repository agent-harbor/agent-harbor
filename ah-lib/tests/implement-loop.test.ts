/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The properties of an `ah implement` iteration that a loop mode must not be
 * able to lose.
 *
 * The one asserted hardest is that **only the closure gate closes a milestone**.
 * `ah-lib/specs/Milestones-Files.md` refuses a hand-edited `:status: completed`
 * because it is a claim nothing verified, and routes closure through
 * `ah review milestone`, which runs `ah lint` plus the milestone-check gates
 * first. If a loop ever started writing `completed` itself — or treated the
 * gate's refusal as a formality — these tests fail.
 *
 * The division of labour with the Rust suite is deliberate: what the GATE does
 * (lint, deliverable completeness, verification criteria) is tested against the
 * real binary in `tests/unified-e2e/tests/plan_implement_e2e.rs`. What is tested
 * here is that the loop drives the transition through it and never around it, so
 * the boundary gate is stubbed to apply exactly the transition the real
 * command applies on success — and to refuse, the way the real one does, when
 * the milestone is not ready.
 */

import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { setMilestoneStatusInFile } from '@agent-harbor/milestones-file';
import { readCompletedSession } from './session-double.js';

/** Every `ah` invocation the loop made. */
const ahCalls: string[][] = [];
/** Every session the loop spawned, in order. */
const sessions: Array<{ role: string; prompt: string }> = [];
/** Every typed entry the loop appended through the SDK. */
const entries: Array<{ type: string; milestoneId: string }> = [];

/** What the stubbed boundary gate does when it is called. */
let gateAccepts = true;
/** What each spawned session does when it runs, keyed by role. */
let onSession: (role: string, prompt: string) => void = () => {};

vi.mock('../loops/ask.js', () => ({
  runAh: async (args: string[]) => {
    ahCalls.push(args);
    // The boundary gate, spelled the way the loop must spell it. The stub is
    // deliberately NARROW: `ah milestone complete` is the OTHER spelling of the
    // same transition, and if the loop regressed to it this stub would return
    // `''` without touching `:status:` — so the closure tests would fail rather
    // than silently accept either command.
    if (args[0] === 'review' && args[1] === 'milestone') {
      if (!gateAccepts) {
        // The real command exits non-zero and leaves `:status:` untouched.
        throw new Error(`\`ah ${args.join(' ')}\` exited 1`);
      }
      await setMilestoneStatusInFile(args[3], args[2], 'completed');
    }
    return '';
  },
  askOne: async () => ({ provider: 'mock', content: '' }),
}));

vi.mock('@agent-harbor/sdk', () => ({
  sdk: {
    // The durable session read `waitForSession` performs on every exit;
    // `tests/session-double.ts` explains why it must report completion.
    // Called through a wrapper, not passed by reference: `vi.mock` is hoisted
    // above the imports, so touching the binding while the factory object is
    // being built can hit its temporal dead zone.
    readSession: () => readCompletedSession(),
    appendMilestoneEntry: async (request: { type: string; milestoneId: string }) => {
      entries.push({ type: request.type, milestoneId: request.milestoneId });
      return {};
    },
    spawnSession: async (request: { role: string; prompt: string }) => {
      sessions.push({ role: request.role, prompt: request.prompt });
      onSession(request.role, request.prompt);
      return { id: `session-${sessions.length}` };
    },
    // The loop waits on the event stream; this terminal status is the
    // durable lifecycle event, rather than a final-turn notification.
    subscribeEvents: async function* () {
      yield { type: 'status', status: 'completed' };
    },
  },
}));

const { implementContextFromArgs, rejectAgenticSessionTimeout, runFixedLoop, runMilestone } =
  await import('../loops/milestone-execution.js');
const { applyHeartbeatDecision, readHeartbeatDecision, readOutstandingWork, WIDEN_REVIEW_CEILING } =
  await import('../loops/smart/implement-decision.js');
const {
  campaignFingerprint,
  echoProgram,
  hasBeenEdited,
  readProvenance,
  reuseObjection,
  writeProvenance,
} = await import('../loops/program/artifact.js');

let tmp: string;
let planPath: string;

const PLAN = `#+TITLE: Fixture

* Milestones

** M0: Bootstrap
   :PROPERTIES:
   :status: planned
   :END:

*** Deliverables
    - [ ] Initialize the repository

*** Verification
    - test_name: test_bootstrap
      description: it builds
      status: pending

** M1: Follow-up
   :PROPERTIES:
   :status: planned
   :END:

*** Deliverables
    - [ ] Do the next thing

*** Verification
    - test_name: test_follow_up
      description: it still builds
      status: pending
`;

/// Every case NAMES its agent, because `ah implement` no longer picks one.
///
/// It used to: `implementContextFromArgs` read
/// `flagString(args, 'agent', 'claude')`, so these nine cases each ran a
/// campaign as Claude without ever saying so — the same silent default M22
/// found in `ah spec new --deep`'s hand-off, in a sibling loop. `ctx.agent` is
/// spawned with every phase (implementation, coordination, both reviewer lenses
/// and the supervisor), so one unnamed flag decided the agent for a whole run.
/// The default is gone; a case that wants an agent says which.
function args(extra: Record<string, string | true> = {}) {
  return {
    flags: { file: planPath, 'work-dir': path.join(tmp, 'work'), agent: 'claude', ...extra },
    positional: [] as string[],
  };
}

/** The milestone's `:status:` as the file currently records it. */
function statusOf(id: string): string {
  const text = fs.readFileSync(planPath, 'utf8');
  const heading = text.indexOf(`** ${id}:`);
  const match = /:status:\s*(\S+)/.exec(text.slice(heading));
  return match ? match[1] : '(none)';
}

beforeEach(() => {
  tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'ah-implement-loop-'));
  planPath = path.join(tmp, 'plan.milestones.org');
  fs.writeFileSync(planPath, PLAN);
  ahCalls.length = 0;
  sessions.length = 0;
  entries.length = 0;
  gateAccepts = true;
  // The supervisor decides COMPLETE on its first turn unless a test says
  // otherwise; every other role is a no-op.
  onSession = (role, prompt) => {
    if (role !== 'supervisor') return;
    const output = /Write `([^`]+)`/.exec(prompt);
    if (!output) return;
    fs.mkdirSync(path.dirname(output[1]), { recursive: true });
    fs.writeFileSync(output[1], JSON.stringify({ action: 'COMPLETE', rationale: 'done' }));
  };
});

afterEach(() => {
  fs.rmSync(tmp, { recursive: true, force: true });
});

describe('a milestone iteration', () => {
  it('advances planned -> in_progress -> completed, and only the gate writes completed', async () => {
    const ctx = await implementContextFromArgs(args());
    expect(statusOf('M0')).toBe('planned');

    // The status has to be `in_progress` by the time the implementer runs — a
    // campaign that only marks progress after the fact reports nothing while it
    // is doing the work.
    onSession = (role, prompt) => {
      if (role === 'implementation') {
        expect(statusOf('M0')).toBe('in_progress');
      }
      if (role === 'supervisor') {
        const output = /Write `([^`]+)`/.exec(prompt);
        if (output) {
          fs.mkdirSync(path.dirname(output[1]), { recursive: true });
          fs.writeFileSync(output[1], JSON.stringify({ action: 'COMPLETE' }));
        }
      }
    };

    const closed = await runMilestone(ctx, ctx.selected[0]);

    expect(closed).toBe(true);
    expect(statusOf('M0')).toBe('completed');
    expect(ahCalls).toContainEqual(['review', 'milestone', 'M0', planPath]);
  });

  // M32. M5 promised "integrates with `ah review` … at milestone boundaries"
  // and the fixed loops did not: they closed with `ah milestone complete` while
  // the AGENTIC mode's own prompt
  // (`ah-lib/workflows/subagent-milestone-execution.md`) closed with
  // `ah review milestone`. One transition with two spellings is the
  // duplicated-rule defect, and the failure mode is not cosmetic — the campaign
  // cannot state what its boundary command IS, so a change to one spelling
  // silently does not reach the other.
  //
  // The `not.toContainEqual` half is the load-bearing one: without it the loop
  // could satisfy this test by calling BOTH, which is a milestone closed twice.
  it('closes the boundary through `ah review milestone`, and only through it', async () => {
    const ctx = await implementContextFromArgs(args());
    await runMilestone(ctx, ctx.selected[0]);

    const closures = ahCalls.filter(
      call =>
        (call[0] === 'review' && call[1] === 'milestone') ||
        (call[0] === 'milestone' && call[1] === 'complete'),
    );
    expect(closures).toEqual([['review', 'milestone', 'M0', planPath]]);
    expect(ahCalls).not.toContainEqual(['milestone', 'complete', 'M0', planPath]);
  });

  // `specs/CLI/ai-workflow.md` § "ah implement": the boundary command is
  // `ah review milestone <ID> <FILE> --run-tests`, so a milestone closes on its
  // verification tests as run at the boundary, not on the statuses an agent
  // recorded earlier. Expected to fail until the loop passes the flag
  // (agent-harbor issue
  // `2026-11-29-milestone-complete-run-tests-runs-no-test-so-closure-trusts-whatever-verification-status-the-file-records`);
  // the fix turns this into a plain `it`, and updates the exact-argument
  // expectations above.
  it.fails('asks the boundary gate to run the verification tests', async () => {
    const ctx = await implementContextFromArgs(args());
    await runMilestone(ctx, ctx.selected[0]);

    const closures = ahCalls.filter(call => call[0] === 'review' && call[1] === 'milestone');
    expect(closures).toHaveLength(1);
    expect(closures[0]).toContain('--run-tests');
  });

  it('records the transition through the SDK, not by editing org text', async () => {
    const ctx = await implementContextFromArgs(args());
    await runMilestone(ctx, ctx.selected[0]);

    const types = entries.map(entry => entry.type);
    expect(types).toContain('milestone_started');
    expect(types).toContain('supervisor_decision');
    expect(types).toContain('milestone_completed');
    // `milestone_completed` is appended only AFTER the gate accepted, so the
    // audit log cannot claim a closure the gate refused.
    expect(types.indexOf('milestone_started')).toBeLessThan(types.indexOf('milestone_completed'));
    expect(entries.every(entry => entry.milestoneId === 'M0')).toBe(true);
  });

  it('keeps working when the closure gate refuses, and never forces the status', async () => {
    gateAccepts = false;
    const ctx = await implementContextFromArgs(args({ 'max-retries': '2' }));

    const closed = await runMilestone(ctx, ctx.selected[0]);

    expect(closed).toBe(false);
    // Refused means refused: the milestone is still open, and no entry claims
    // otherwise.
    expect(statusOf('M0')).toBe('in_progress');
    expect(entries.map(entry => entry.type)).not.toContain('milestone_completed');
    // ... and the refusal sent it back to the implementer for the remaining
    // iteration rather than ending the run on the first no.
    expect(sessions.filter(session => session.role === 'implementation')).toHaveLength(2);
  });

  it('runs the fixed phases in order, with a reviewer per lens', async () => {
    const ctx = await implementContextFromArgs(args({ reviewers: '3' }));
    await runMilestone(ctx, ctx.selected[0]);

    expect(sessions.map(session => session.role)).toEqual([
      'implementation',
      'coordinator',
      'reviewer',
      'reviewer',
      'reviewer',
      'supervisor',
    ]);
    // Distinct lenses and distinct output paths, or three reviewers are one
    // reviewer run three times — and the third would overwrite the first's file.
    //
    // HOW MANY of them overlap is not asserted here: that is `--working-copy`'s
    // decision and it has its own file
    // (`tests/milestone-review-isolation.test.ts`). This case is about the fan
    // being three distinct reviews, which is true in either mode.
    const reviewers = sessions.filter(session => session.role === 'reviewer');
    const lenses = new Set(reviewers.map(s => /\*\*Your lens:\*\* (.+?)\./s.exec(s.prompt)?.[1]));
    expect(lenses.size).toBeGreaterThan(1);
    const outputs = new Set(reviewers.map(s => /prompt variable `([^`]+)`/.exec(s.prompt)?.[1]));
    expect(outputs.size).toBe(3);
  });

  it('fails the run when a milestone never closes, without starting the next one', async () => {
    gateAccepts = false;
    const ctx = await implementContextFromArgs(args({ 'max-retries': '1', milestones: 'M0-M1' }));
    expect(ctx.selected).toHaveLength(2);

    await expect(runFixedLoop(ctx)).rejects.toThrow(/M0 did not close/);

    // Marching on to M1 over an unclosed M0 would build the next milestone on
    // work nothing accepted, and would report a run that failed as one that ran.
    expect(entries.filter(entry => entry.milestoneId === 'M1')).toHaveLength(0);
    expect(statusOf('M1')).toBe('planned');
  });
});

describe('the milestone selector', () => {
  it('is resolved by the workflow SDK, including its refusal of an unknown id', async () => {
    await expect(implementContextFromArgs(args({ milestones: 'M9' }))).rejects.toThrow(
      /No such milestone/,
    );
  });

  it('expands a range and honours an explicit id even when the milestone is closed', async () => {
    expect((await implementContextFromArgs(args({ milestones: 'M0-M1' }))).selected).toHaveLength(
      2,
    );

    await setMilestoneStatusInFile(planPath, 'M0', 'completed');
    // Naming a milestone is a request to work on it; only a BARE run filters to
    // the incomplete ones.
    expect((await implementContextFromArgs(args({ milestones: 'M0' }))).selected).toHaveLength(1);
    expect(
      (await implementContextFromArgs(args())).selected.map(milestone => milestone.id),
    ).toEqual(['M1']);
  });
});

describe('session deadline configuration', () => {
  it('is unbounded by default and preserves an explicit operator deadline', async () => {
    expect((await implementContextFromArgs(args())).sessionTimeoutMs).toBeUndefined();
    expect((await implementContextFromArgs(args({ timeout: '600001' }))).sessionTimeoutMs).toBe(
      600_001,
    );
  });

  it('rejects deadlines that cannot be represented by the platform timer', async () => {
    await expect(implementContextFromArgs(args({ timeout: '0' }))).rejects.toThrow(
      /positive integer/,
    );
    await expect(implementContextFromArgs(args({ timeout: '2147483648' }))).rejects.toThrow(
      /positive integer/,
    );
  });

  it('rejects an explicit deadline in agentic mode instead of ignoring it', () => {
    expect(() => rejectAgenticSessionTimeout(args({ timeout: '600000' }))).toThrow(
      /not supported by `--loop agentic`/,
    );
    expect(() => rejectAgenticSessionTimeout(args())).not.toThrow();
  });
});

describe('operator guidance', () => {
  it('reaches the implementer for a single milestone and is dropped for a range', async () => {
    const single = await implementContextFromArgs(args({ milestones: 'M0', guidance: 'go left' }));
    expect(single.guidance).toBe('go left');
    await runMilestone(single, single.selected[0]);
    expect(sessions[0].prompt).toContain('go left');

    // A brief written for one milestone is not a brief for two: it would be sent
    // to work it was not written for.
    const ranged = await implementContextFromArgs(
      args({ milestones: 'M0-M1', guidance: 'go left' }),
    );
    expect(ranged.selected).toHaveLength(2);
    expect(ranged.guidance).toBe('');
  });
});

describe("the smart loop's Manager", () => {
  it('is asked only when the iteration did not close the milestone', async () => {
    const ctx = await implementContextFromArgs(args());
    const asked: number[] = [];

    // A closing iteration must not pay for a heartbeat: there is nothing left
    // for the Manager to judge, and the milestone is already through the gate.
    await runMilestone(ctx, ctx.selected[0], {
      afterIteration: async (_ctx, _milestone, iteration) => {
        asked.push(iteration);
        return 'continue';
      },
    });
    expect(asked).toEqual([]);

    gateAccepts = false;
    const open = await implementContextFromArgs(args({ 'max-retries': '2' }));
    await runMilestone(open, open.selected[0], {
      afterIteration: async (_ctx, _milestone, iteration) => {
        asked.push(iteration);
        return 'continue';
      },
    });
    expect(asked).toEqual([1, 2]);
  });

  it('stops the milestone without closing it', async () => {
    gateAccepts = false;
    const ctx = await implementContextFromArgs(args({ 'max-retries': '5' }));

    const closed = await runMilestone(ctx, ctx.selected[0], {
      afterIteration: async () => 'stop',
    });

    expect(closed).toBe(false);
    // A `stop` ends the work; it never certifies it. The milestone stays open
    // and no entry claims a closure.
    expect(statusOf('M0')).toBe('in_progress');
    expect(entries.map(entry => entry.type)).not.toContain('milestone_completed');
    // It stopped after the FIRST iteration rather than burning the budget.
    expect(sessions.filter(session => session.role === 'implementation')).toHaveLength(1);
  });
});

describe('a Manager heartbeat decision', () => {
  function ctxWith(reviewers: number, guidance = '') {
    return { reviewerCount: reviewers, guidance } as ImplementContextForTest;
  }
  type ImplementContextForTest = { reviewerCount: number; guidance: string };

  it('defaults to continue when the Manager wrote nothing usable', () => {
    const missing = path.join(tmp, 'absent.json');
    expect(readHeartbeatDecision(missing).action).toBe('continue');

    const malformed = path.join(tmp, 'bad.json');
    fs.writeFileSync(malformed, 'not json at all');
    expect(readHeartbeatDecision(malformed).action).toBe('continue');

    // An action nobody implements is not a licence to invent behaviour.
    const unknown = path.join(tmp, 'unknown.json');
    fs.writeFileSync(unknown, JSON.stringify({ action: 'close-the-milestone' }));
    expect(readHeartbeatDecision(unknown).action).toBe('continue');
  });

  it('steers the next implementer turn, and ignores an empty steer', () => {
    const ctx = ctxWith(2);
    expect(applyHeartbeatDecision(ctx as never, { action: 'steer', guidance: '  go left  ' })).toBe(
      'continue',
    );
    expect(ctx.guidance).toBe('go left');

    applyHeartbeatDecision(ctx as never, { action: 'steer', guidance: '   ' });
    expect(ctx.guidance).toBe('go left');
  });

  it('widens the review upward only, and never past the ceiling', () => {
    const ctx = ctxWith(2);

    // No number at all still means "more" — that is what the action says.
    applyHeartbeatDecision(ctx as never, { action: 'widen-review' });
    expect(ctx.reviewerCount).toBe(3);

    // A Manager may not walk a milestone past review by asking for less of it.
    applyHeartbeatDecision(ctx as never, { action: 'widen-review', reviewers: 1 });
    expect(ctx.reviewerCount).toBe(4);

    // ... nor turn every remaining iteration into a fan-out of agent sessions.
    applyHeartbeatDecision(ctx as never, { action: 'widen-review', reviewers: 50 });
    expect(ctx.reviewerCount).toBe(WIDEN_REVIEW_CEILING);
  });

  it('leaves the loop untouched on continue', () => {
    const ctx = ctxWith(2, 'original');
    expect(applyHeartbeatDecision(ctx as never, { action: 'continue' })).toBe('continue');
    expect(ctx).toEqual({ reviewerCount: 2, guidance: 'original' });
  });
});

describe("the program mode's authored artifact", () => {
  // `--loop program` persists the Manager-authored program to `.ah/task-loop.mjs`
  // and runs it with this run's task-scoped SDK credential. Because it is an
  // ordinary path in the workspace, "reuse whatever is there" would run a program
  // committed to the repository, or left by another campaign, with that
  // credential. These are the rules that stop it.

  let artifact: string;
  let provenance: string;

  beforeEach(() => {
    artifact = path.join(tmp, 'task-loop.mjs');
    provenance = path.join(tmp, 'task-loop.provenance.json');
  });

  const CAMPAIGN = () => campaignFingerprint(planPath, ['M0']);

  it('refuses an artifact nothing here authored', () => {
    // The case that matters: a program that arrived with the repository, or from
    // any other writer of the workspace. There is no record beside it, so the
    // loop cannot vouch for it and must not run it unasked.
    fs.writeFileSync(artifact, 'console.log(1)');
    expect(readProvenance(provenance)).toBeNull();
    expect(reuseObjection(null, CAMPAIGN())).toMatch(/no provenance record/);
  });

  it('refuses an artifact authored for a different campaign', () => {
    // A previous run's program outliving into this one. The path is the same;
    // the campaign is not.
    fs.writeFileSync(artifact, 'console.log(1)');
    writeProvenance(provenance, campaignFingerprint(planPath, ['M1']), 'console.log(1)');
    expect(reuseObjection(readProvenance(provenance), CAMPAIGN())).toMatch(/different campaign/);
  });

  it('reuses an artifact it authored for this campaign', () => {
    const source = 'console.log(1)';
    fs.writeFileSync(artifact, source);
    writeProvenance(provenance, CAMPAIGN(), source);

    const record = readProvenance(provenance);
    expect(reuseObjection(record, CAMPAIGN())).toBeNull();
    expect(hasBeenEdited(record, source)).toBe(false);
  });

  it('still reuses a hand-edited program, and says that it was edited', () => {
    // Surviving an operator's edits is the reason the artifact is persisted at
    // all, so drift must NOT become a refusal — only a report.
    const source = 'console.log(1)';
    fs.writeFileSync(artifact, source);
    writeProvenance(provenance, CAMPAIGN(), source);

    const record = readProvenance(provenance);
    expect(reuseObjection(record, CAMPAIGN())).toBeNull();
    expect(hasBeenEdited(record, 'console.log(2)')).toBe(true);
  });

  it('treats an unreadable record as no record', () => {
    // A permissive default here would let anyone who can write the workspace
    // clear the check by corrupting the very file that performs it.
    fs.writeFileSync(provenance, 'not json');
    expect(readProvenance(provenance)).toBeNull();

    fs.writeFileSync(provenance, JSON.stringify({ campaign: CAMPAIGN() }));
    expect(readProvenance(provenance)).toBeNull();
  });

  it('echoes the program indented, so its text cannot issue engine directives', () => {
    // `crates/ah-cli/src/exec_cmd.rs` reads a loop's stdout for `@run-script` /
    // `@launch-supervisor`. Printing a program at column zero would let the
    // program's SOURCE launch things before the program ran.
    const lines: string[] = [];
    echoProgram('@launch-supervisor /tmp/evil.json\nconsole.log(1)', line => lines.push(line));

    expect(lines.some(line => line.startsWith('@'))).toBe(false);
    expect(lines).toContain('  @launch-supervisor /tmp/evil.json');
  });
});

describe("the smart loop's mid-campaign re-read of the plan", () => {
  it('parses the plan exactly as the campaign entry point did', async () => {
    // `implementContextFromArgs` accepts a plan with no `* Document` /
    // `* Introduction` — `ah lint` owns document structure, and
    // `ah milestone complete` runs it before anything closes. The Manager
    // heartbeat re-reads the SAME file, and a stricter re-read there would let a
    // campaign start, spend a full implement→review iteration, and only then die
    // on a missing prose heading. This fixture has neither section.
    expect(PLAN).not.toContain('* Introduction');

    const outstanding = await readOutstandingWork(planPath, 'M0');
    expect(outstanding.deliverables).toEqual(['Initialize the repository']);
    expect(outstanding.verification).toEqual(['test_bootstrap (pending)']);
  });

  it('reports nothing outstanding for a milestone the plan does not name', async () => {
    // A selector the plan no longer matches must not crash the heartbeat; the
    // Manager is simply told there is nothing recorded as open.
    const outstanding = await readOutstandingWork(planPath, 'M99');
    expect(outstanding).toEqual({ deliverables: [], verification: [] });
  });
});
