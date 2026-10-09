/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * Where a milestone reviewer RUNS, and what it is asked to do with what it
 * finds.
 *
 * The two are ONE property, which is why they are in one file. M33's finding
 * was that `--working-copy` was read, printed and never consulted, so every
 * round fanned every reviewer into the campaign's single checkout at once; and
 * that milestone reviewers were handed a report-only prompt while `ah review`
 * reviewers on the same repository fix, test and commit. Either alone is a
 * defect. Together they are a trap: turning the reviewers into fixers without
 * first honouring the isolation is how two of them corrupt each other.
 *
 * M34's finding is the half M33 left advisory. M33 prepared a workspace and
 * then TOLD the reviewer where it was, so separation held only for a reviewer
 * that read its briefing and obeyed it. The discriminating case is
 * `a reviewer that never reads its briefing cannot reach a sibling's tree`,
 * and it is the reason the two session-creating endpoints are modelled
 * separately below.
 *
 * ## What is real here and what is scripted
 *
 * `git` is real. The campaign workspace is a real repository, each reviewer
 * workspace is a real independent COPY of it, the branch each reviewer's work
 * arrives on is a real `git fetch`, and the merge is a real `git merge --no-ff`
 * — so "two reviewers fixing different defects both land and neither loses the
 * other's change" is asserted by git rather than argued.
 *
 * `ah` is scripted, and the fake mirrors the commands the loop still shells out
 * to (`ah snapshot create`, `ah branch delete`, `ah review merge`,
 * `ah review cleanup`). What lives on the Rust side and is pinned there is the
 * merge ALGORITHM — `merge_review_branches_from_targets` in
 * `crates/ah-cli/src/review/merge.rs`, exercised by that crate's own tests.
 *
 * The SDK seam is scripted too, and it is scripted as TWO endpoints because
 * that is the distinction this milestone turns on:
 *
 * - `spawnSession` (`POST /tasks/{id}/sub-sessions`) records the session's
 *   workspace as the TASK's workspace. That is literally what
 *   `crates/ah-rest-server/src/handlers/sdk.rs` does — `workspace_path` comes
 *   from `task.workspace_path`, falling back to a template session's mount
 *   path — and it is why a sub-session cannot be placed anywhere else.
 * - `branchSession` (`POST /sessions/{id}/branch`) materialises the named
 *   snapshot into a DISTINCT child workspace and records THAT as the child
 *   session's workspace, mirroring `create_session_branch_from_request` in
 *   `handlers/sessions.rs`. The materialisation is modelled as a recursive
 *   directory copy because that is what `materialize_snapshot` performs — an
 *   independent tree with its own git object store, not a worktree sharing the
 *   campaign's.
 *
 * A "session" then runs with the CWD its own record names, so a reviewer that
 * ignores every word of its prompt still cannot write outside the tree the
 * server put it in.
 */

import { spawnSync } from 'child_process';
import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { readCompletedSession } from './session-double.js';

/** Everything the run did, in order, so ORDERING can be asserted. */
const trace: string[] = [];
/** Every `ah` invocation, argv by argv. */
const ahCalls: string[][] = [];

/** A session as the SERVER would hold it: who it is, and WHERE it runs. */
interface SessionRecord {
  id: string;
  role: string;
  prompt: string;
  /** The session's workspace, as its record names it. Never read from a prompt. */
  workspacePath: string;
  /** For a branched session, the snapshot the branch recorded. */
  snapshotId?: string;
  parentSessionId?: string;
  /**
   * The agent this session's record names.
   *
   * Recorded for a BRANCHED session because that is the whole of M35's second
   * half: pre-M35 the server ran `parent.session.agent` and the request had
   * nowhere to say otherwise, so a loop's `--agent` reached its spawned
   * reviewers and silently did not reach its branched ones.
   */
  agent?: string;
}

/** Every session the loop created, through either endpoint, in order. */
const sessions: SessionRecord[] = [];
/** Branched sessions that have run to completion, and how any of them failed. */
const finished = new Set<string>();
const failures = new Map<string, Error>();
/** Every `branchSession` request body, so the snapshot each branch named is visible. */
const branchRequests: Array<{
  parentSessionId: string;
  snapshotId?: string;
  name?: string;
  role?: string;
  agent?: string;
  metadata?: Record<string, unknown>;
}> = [];
/** Every reviewer `spawnSession` request body, for comparing its shaping with a branch's. */
const spawnRequests: Array<Record<string, unknown>> = [];
/** The high-water mark of simultaneously-active reviewer sessions. */
let activeReviewers = 0;
let peakReviewers = 0;
/** What each session does when it runs; `cwd` is the session record's workspace. */
let onSession: (role: string, prompt: string, cwd: string) => void = () => {};

/** The campaign's own git repository, and the task's workspace. */
let repo: string;
let tmp: string;
let planPath: string;
let snapshotCounter = 0;
/** `snapshotId` → the commit that snapshot stands for. */
const snapshots = new Map<string, string>();
/** The task's root session — the parent every reviewer branches from. */
const STARTUP_SESSION = 'startup-session';

function git(cwd: string, args: string[]): string {
  const result = spawnSync('git', ['-C', cwd, ...args], { encoding: 'utf8' });
  if (result.status !== 0) {
    throw new Error(`git ${args.join(' ')} in ${cwd} failed: ${result.stderr}`);
  }
  return (result.stdout ?? '').trim();
}

/** The value of `--flag` in an argv, or undefined. */
function flagOf(args: string[], name: string): string | undefined {
  const index = args.indexOf(name);
  return index >= 0 ? args[index + 1] : undefined;
}

/**
 * The `ah` commands this loop still composes, standing in for the real ones.
 *
 * Deliberately NARROW: an argv the loop should not be sending falls through to
 * an empty string rather than being quietly accepted, and the ordering trace
 * records exactly what was sent. `ah branch create` is deliberately absent —
 * M34 retired it from this loop, and a fake that still answered it would let
 * the retired path pass unnoticed.
 */
vi.mock('../loops/ask.js', () => ({
  runAh: async (args: string[]) => {
    ahCalls.push(args);
    trace.push(`ah ${args.join(' ')}`);

    // `ah --json snapshot create --workspace-path <ws> --session <id> --name <label>`
    if (args.includes('snapshot') && args.includes('create')) {
      const workspace = flagOf(args, '--workspace-path')!;
      const id = `snap-${++snapshotCounter}`;
      snapshots.set(id, git(workspace, ['rev-parse', 'HEAD']));
      return JSON.stringify({ id, contentId: `ah1s:${id}`, sessionId: flagOf(args, '--session') });
    }

    if (args.includes('branch') && args.includes('delete')) {
      return JSON.stringify({ id: args[args.length - 1], deleted: true });
    }

    // `ah review merge <run-dir>` — the coordinator merge, mirroring
    // `merge_review_branches_from_targets`: one worktree at the shared base,
    // then `git merge --no-ff` per reviewer branch, in manifest order.
    if (args[0] === 'review' && args[1] === 'merge') {
      const runDir = args[2];
      const manifest = JSON.parse(
        fs.readFileSync(path.join(runDir, 'parallel-reviewers.json'), 'utf8'),
      ) as Array<{ reviewer: string; taskBranch: string; baseCommit: string }>;
      const branch = `ah-review/${path.basename(runDir)}`;
      const coordinator = path.join(tmp, 'coordinator', path.basename(runDir));
      fs.mkdirSync(path.dirname(coordinator), { recursive: true });
      git(repo, ['worktree', 'add', '--force', '-B', branch, coordinator, manifest[0].baseCommit]);
      for (const target of manifest) {
        git(coordinator, [
          'merge',
          '--no-ff',
          '-m',
          `review: merge ${target.reviewer} into coordinator`,
          target.taskBranch,
        ]);
      }
      git(repo, ['worktree', 'remove', '--force', coordinator]);
      return `merged ${manifest.length} reviewer branch(es) into ${branch}\n`;
    }

    if (args[0] === 'review' && args[1] === 'cleanup') {
      const runDir = args[2];
      const manifest = JSON.parse(
        fs.readFileSync(path.join(runDir, 'parallel-reviewers.json'), 'utf8'),
      ) as Array<{ workspace: string; cleanupToken: string | null }>;
      // Mirrors `cleanup_review_workspaces`: an entry with no cleanup token is
      // skipped, because nothing local owns that workspace.
      for (const entry of manifest) {
        if (entry.cleanupToken) fs.rmSync(entry.workspace, { recursive: true, force: true });
      }
      return '';
    }

    // The boundary gate. Narrow on purpose: `ah milestone complete` is the
    // other spelling and would return '' without closing anything.
    if (args[0] === 'review' && args[1] === 'milestone') {
      const { setMilestoneStatusInFile } = await import('@agent-harbor/milestones-file');
      await setMilestoneStatusInFile(args[3], args[2], 'completed');
      return '';
    }
    return '';
  },
  askOne: async () => ({ provider: 'mock', content: '' }),
}));

/** Run one recorded session: yield, then let the case's callback act in its CWD. */
async function runRecordedSession(record: SessionRecord): Promise<void> {
  if (record.role === 'reviewer') {
    activeReviewers += 1;
    peakReviewers = Math.max(peakReviewers, activeReviewers);
  }
  trace.push(`spawn ${record.role} ${record.id}`);
  // A real spawn yields to the event loop, and it has to yield here too:
  // without a suspension point nothing could ever overlap and "at most one at
  // a time" would pass for a fan-out that never actually fanned out.
  await new Promise(resolve => setTimeout(resolve, 1));
  onSession(record.role, record.prompt, record.workspacePath);
}

vi.mock('@agent-harbor/sdk', () => ({
  sdk: {
    // The durable session read `waitForSession` performs on every exit;
    // `tests/session-double.ts` explains why it must report completion.
    // Called through a wrapper, not passed by reference: `vi.mock` is hoisted
    // above the imports, so touching the binding while the factory object is
    // being built can hit its temporal dead zone.
    readSession: () => readCompletedSession(),
    appendMilestoneEntry: async () => ({}),

    // `GET /tasks/{id}/sessions`. The task's root session carries role
    // `startup` (`task_session_response_role`), and it is the session whose
    // workspace IS the task's — so it is the parent a reviewer branches from.
    readTaskSessions: async () => ({
      taskId: 'task-1',
      sessions: [{ id: STARTUP_SESSION, role: 'startup', status: 'running' }],
      total: 1,
    }),

    // `POST /tasks/{id}/sub-sessions`. The workspace is the TASK's, always —
    // there is no per-session workspace field on this request, and that is the
    // limit M33 hit.
    spawnSession: async (request: { role: string; prompt: string }) => {
      spawnRequests.push(request as unknown as Record<string, unknown>);
      const record: SessionRecord = {
        id: `session-${sessions.length + 1}`,
        role: request.role,
        prompt: request.prompt,
        workspacePath: repo,
      };
      sessions.push(record);
      await runRecordedSession(record);
      return { id: record.id, role: record.role };
    },

    // `POST /sessions/{id}/branch`. The snapshot is materialised into a
    // DISTINCT child workspace and that path is what the child session's
    // record names, so the process starts there.
    branchSession: async (
      parentSessionId: string,
      request: {
        snapshotId?: string;
        name?: string;
        injectedMessage?: string;
        role?: string;
        agent?: string;
        metadata?: Record<string, unknown>;
      },
    ) => {
      branchRequests.push({
        parentSessionId,
        ...(request.snapshotId !== undefined ? { snapshotId: request.snapshotId } : {}),
        ...(request.name !== undefined ? { name: request.name } : {}),
        ...(request.role !== undefined ? { role: request.role } : {}),
        ...(request.agent !== undefined ? { agent: request.agent } : {}),
        ...(request.metadata !== undefined ? { metadata: request.metadata } : {}),
      });
      if (!request.snapshotId || !snapshots.has(request.snapshotId)) {
        throw new Error('snapshotId or momentId is required');
      }
      // M35: a caller holding a task-scoped SDK token is admitting WORK into
      // the task's envelope, and owes what `spawnSession` owes. Scripted as the
      // server's two refusals rather than as tolerance, because tolerance here
      // is what let the pre-M35 loop branch reviewers that named neither and
      // have every assertion in this file still pass.
      if (!request.role) {
        throw new Error('a branch that admits work into a task must name its `role`');
      }
      if (!request.agent) {
        throw new Error(
          'this branched session names no agent: refusing rather than resolving it to the ' +
            "parent session's",
        );
      }
      const id = `branch-session-${sessions.length + 1}`;
      // `materialize_snapshot` is a recursive copy into a fresh directory, so
      // the child gets its OWN git object store. Modelled as such rather than
      // as a worktree: a worktree would share the campaign's objects and would
      // hide the step that brings a reviewer's commits back.
      const workspacePath = path.join(tmp, '.ah-session-branches', id);
      fs.mkdirSync(path.dirname(workspacePath), { recursive: true });
      fs.cpSync(repo, workspacePath, { recursive: true });
      git(workspacePath, ['reset', '--hard', snapshots.get(request.snapshotId)!]);
      const record: SessionRecord = {
        id,
        role: request.role,
        prompt: request.injectedMessage ?? '',
        workspacePath,
        snapshotId: request.snapshotId,
        parentSessionId,
        // The agent the REQUEST named — never the parent session's.
        agent: request.agent,
      };
      sessions.push(record);
      // The child session is created ALREADY RUNNING — the executor picks a
      // queued session up on its own — so the fake starts it here and the loop
      // only waits. Not awaited: `branchSession` returns as soon as the record
      // exists, which is what lets N reviewers overlap.
      void runRecordedSession(record)
        .catch((err: Error) => {
          failures.set(id, err);
        })
        .finally(() => {
          finished.add(id);
        });
      return {
        id,
        name: request.name ?? null,
        parentSessionId,
        snapshotId: request.snapshotId,
        branchId: `br_${id}`,
        baseSnapshot: request.snapshotId,
        headSnapshot: request.snapshotId,
        workspaceMount: workspacePath,
        status: 'queued',
      };
    },

    subscribeEvents: async function* (sessionId: string) {
      for (;;) {
        await new Promise(resolve => setTimeout(resolve, 1));
        const record = sessions.find(session => session.id === sessionId);
        if (!record) break;
        // A spawned session has already finished by the time the loop
        // subscribes; a branched one is still running, so wait for it.
        if (!record.id.startsWith('branch-session-') || finished.has(sessionId)) break;
      }
      const record = sessions.find(session => session.id === sessionId);
      if (record?.role === 'reviewer') activeReviewers -= 1;
      const failure = failures.get(sessionId);
      if (failure) throw failure;
      yield { type: 'status', status: 'completed' };
    },
  },
}));

const {
  implementContextFromArgs,
  runMilestone,
  summarizeReviewRound,
  readReviewReport,
  REVIEW_LENSES,
} = await import('../loops/milestone-execution.js');
const { resolveReviewExecution, launchReviewerSession } = await import(
  '../loops/review-isolation.js'
);
const { sdk } = await import('@agent-harbor/sdk');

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
`;

function args(extra: Record<string, string | true> = {}) {
  return {
    flags: {
      file: planPath,
      'work-dir': path.join(tmp, 'work'),
      agent: 'claude',
      workspace: repo,
      ...extra,
    },
    positional: [] as string[],
  };
}

/** Every reviewer session of the run, in the order they were created. */
function reviewers(): SessionRecord[] {
  return sessions.filter(session => session.role === 'reviewer');
}

/**
 * Where this reviewer was told to write its report.
 *
 * Two spellings are accepted on purpose, and NOT because either is acceptable:
 * the harness names the file as `${output_file}` ("the prompt variable `…`")
 * and the report-only prompt M33 replaced named it as "Write `…`". A scripted
 * reviewer that could only read the new spelling would make every case in this
 * file fail for the same reason — "the prompt changed" — and hide the failures
 * that are actually about isolation, snapshots and merges.
 */
function reportPathIn(prompt: string): string {
  const match = /prompt variable `([^`]+)`/.exec(prompt) ?? /Write `([^`]+)`/.exec(prompt);
  if (!match) throw new Error(`the reviewer prompt names no report file:\n${prompt}`);
  return match[1];
}

/**
 * A reviewer that finds a defect, fixes it, commits it, and reports.
 *
 * It works in `cwd` — the workspace its SESSION RECORD names — and never looks
 * for a path in its prompt. That is the point: under enforced isolation the
 * prompt is orientation, not the mechanism.
 */
function fixingReviewer(prompt: string, cwd: string, file: string, description: string): void {
  const report = reportPathIn(prompt);
  fs.writeFileSync(path.join(cwd, file), `${description}\n`);
  git(cwd, ['add', file]);
  git(cwd, [
    '-c',
    'user.email=r@example.com',
    '-c',
    'user.name=Reviewer',
    'commit',
    '-m',
    `review(${path.basename(cwd)}): ${description}`,
  ]);
  fs.mkdirSync(path.dirname(report), { recursive: true });
  fs.writeFileSync(
    report,
    JSON.stringify({
      summary: description,
      fixes_applied: [{ path: file, description, verification: 'ran the scoped test' }],
      blocking_issues: [],
      warnings: [],
      verdict: 'pass',
    }),
  );
}

/** A reviewer that finds nothing. */
function cleanReviewer(prompt: string): void {
  const report = reportPathIn(prompt);
  fs.mkdirSync(path.dirname(report), { recursive: true });
  fs.writeFileSync(
    report,
    JSON.stringify({
      summary: 'nothing to fix',
      fixes_applied: [],
      blocking_issues: [],
      warnings: [],
      verdict: 'pass',
    }),
  );
}

/** The supervisor closes on its first turn unless a case says otherwise. */
function completingSupervisor(prompt: string): void {
  const output = /Write `([^`]+)`/.exec(prompt);
  if (!output) return;
  fs.mkdirSync(path.dirname(output[1]), { recursive: true });
  fs.writeFileSync(output[1], JSON.stringify({ action: 'COMPLETE', rationale: 'done' }));
}

beforeEach(() => {
  tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'ah-review-iso-'));
  repo = path.join(tmp, 'repo');
  fs.mkdirSync(repo);
  git(repo, ['init', '--initial-branch=main']);
  git(repo, ['config', 'user.email', 'campaign@example.com']);
  git(repo, ['config', 'user.name', 'Campaign']);
  fs.writeFileSync(path.join(repo, 'README.md'), 'the milestone work lives here\n');
  git(repo, ['add', 'README.md']);
  git(repo, ['commit', '-m', 'initial']);

  // The plan lives BESIDE the repository, not in it. `runMilestone` writes
  // `:status: in_progress` before the implementer runs, and a plan inside the
  // checkout would leave it dirty — which is a property of the status writer,
  // not of the reviewer merge these cases are about.
  planPath = path.join(tmp, 'plan.milestones.org');
  fs.writeFileSync(planPath, PLAN);

  trace.length = 0;
  ahCalls.length = 0;
  sessions.length = 0;
  branchRequests.length = 0;
  spawnRequests.length = 0;
  finished.clear();
  failures.clear();
  activeReviewers = 0;
  peakReviewers = 0;
  snapshotCounter = 0;
  snapshots.clear();
  onSession = (role, prompt) => {
    if (role === 'reviewer') cleanReviewer(prompt);
    if (role === 'supervisor') completingSupervisor(prompt);
  };
});

afterEach(() => {
  vi.restoreAllMocks();
  fs.rmSync(tmp, { recursive: true, force: true });
});

describe('`--working-copy` decides how many reviewers may touch the tree', () => {
  // The flag used to be read, printed and never consulted, so this is the
  // discriminating case: before M33's fix `runSessionsConcurrently` started all
  // three at once and the peak was 3.
  it('runs one reviewer at a time in place, because they now fix what they find', async () => {
    const ctx = await implementContextFromArgs(args({ reviewers: '3' }));
    expect(ctx.workingCopy).toBe('in-place');

    await runMilestone(ctx, ctx.selected[0]);

    expect(reviewers()).toHaveLength(3);
    expect(peakReviewers).toBe(1);
    // ... and no snapshot or branch was taken for a mode that does not use one.
    expect(ahCalls.some(call => call.includes('snapshot'))).toBe(false);
    expect(branchRequests).toHaveLength(0);
  });

  it('fans them out when each has its own workspace', async () => {
    const ctx = await implementContextFromArgs(
      args({ reviewers: '3', 'working-copy': 'worktree' }),
    );

    await runMilestone(ctx, ctx.selected[0]);

    expect(peakReviewers).toBe(3);
  });

  // The spec allows concurrent in-place review, but only as something the
  // operator asked for by name. Without `--review-jobs` the resolver must never
  // produce it.
  it('treats concurrent in-place review as a named opt-in, never a default', () => {
    expect(resolveReviewExecution('in-place', 4)).toMatchObject({
      concurrency: 1,
      isolated: false,
      sharedCheckout: false,
    });
    expect(resolveReviewExecution('in-place', 4, 3)).toMatchObject({
      concurrency: 3,
      isolated: false,
      sharedCheckout: true,
    });
    // Isolated modes need no opt-in: nothing is shared.
    for (const mode of ['worktree', 'cow-overlay', 'auto', 'isolated']) {
      expect(resolveReviewExecution(mode, 4)).toMatchObject({
        concurrency: 4,
        isolated: true,
        sharedCheckout: false,
      });
    }
    // An explicit request can only ever narrow, and 0 is not a request.
    expect(resolveReviewExecution('worktree', 2, 9).concurrency).toBe(2);
    expect(() => resolveReviewExecution('worktree', 2, 0)).toThrow(/at least 1/);
  });
});

describe('a reviewer is branched, not briefed', () => {
  // M34's first verification bullet. The workspace is read from the SESSION
  // RECORD the endpoint returned, never from the prompt — under M33 every
  // reviewer's record named `task.workspace_path`, because `spawnSession` is
  // the only endpoint that had been reached for.
  it('gives each reviewer session a workspace of its own, in its record', async () => {
    const ctx = await implementContextFromArgs(
      args({ reviewers: '2', 'working-copy': 'worktree' }),
    );

    await runMilestone(ctx, ctx.selected[0]);

    const reviewerSessions = reviewers();
    expect(reviewerSessions).toHaveLength(2);
    for (const session of reviewerSessions) {
      expect(session.workspacePath).not.toBe(repo);
      expect(fs.existsSync(session.workspacePath)).toBe(true);
    }
    // Two reviewers, two DIFFERENT trees.
    expect(new Set(reviewerSessions.map(session => session.workspacePath)).size).toBe(2);
    // And the implementer, which is not isolated, is still in the task's own
    // workspace — so the assertion above is about the reviewers rather than
    // about every session being moved somewhere.
    const implementer = sessions.find(session => session.role === 'implementation')!;
    expect(implementer.workspacePath).toBe(repo);
  });

  // THE discriminating case. A reviewer that reads nothing of its prompt and
  // simply writes where it was started must not be able to reach a sibling.
  // Under M33 every reviewer was started in the campaign's checkout, so this
  // reviewer's file landed in the tree its sibling was also working in.
  it('keeps a reviewer that ignores its briefing out of a sibling’s workspace', async () => {
    const ctx = await implementContextFromArgs(
      args({ reviewers: '2', 'working-copy': 'worktree' }),
    );
    let n = 0;
    onSession = (role, prompt, cwd) => {
      if (role === 'reviewer') {
        // Reads NOTHING from the prompt except where to report. Writes where
        // the process was started.
        const mark = `trespass-${++n}.txt`;
        fs.writeFileSync(path.join(cwd, mark), `${mark}\n`);
        cleanReviewer(prompt);
      }
      if (role === 'supervisor') completingSupervisor(prompt);
    };

    await runMilestone(ctx, ctx.selected[0]);

    const [first, second] = reviewers();
    expect(first.workspacePath).not.toBe(second.workspacePath);
    // Each reviewer's mark is in ITS tree and in no other. Two marks in one
    // tree is the shared-checkout failure this milestone removes.
    const marksIn = (dir: string) =>
      fs.readdirSync(dir).filter(entry => entry.startsWith('trespass-'));
    expect(marksIn(first.workspacePath)).toHaveLength(1);
    expect(marksIn(second.workspacePath)).toHaveLength(1);
    expect(marksIn(first.workspacePath)).not.toEqual(marksIn(second.workspacePath));
    // ... and neither reached the campaign's own checkout.
    expect(marksIn(repo)).toHaveLength(0);
  });

  it('branches every reviewer from the ONE snapshot, and each branch records it', async () => {
    const ctx = await implementContextFromArgs(
      args({ reviewers: '3', 'working-copy': 'worktree' }),
    );

    await runMilestone(ctx, ctx.selected[0]);

    const snapshotCalls = ahCalls.filter(
      call => call.includes('snapshot') && call.includes('create'),
    );
    expect(snapshotCalls).toHaveLength(1);

    // Three branches, all naming the SAME snapshot, and all three child
    // sessions recording it. Three snapshots would be three different trees,
    // and three reviews of three trees are not three reviews of one milestone.
    expect(branchRequests).toHaveLength(3);
    const asked = new Set(branchRequests.map(request => request.snapshotId));
    expect(asked.size).toBe(1);
    expect([...asked][0]).toBeTruthy();
    const recorded = new Set(reviewers().map(session => session.snapshotId));
    expect(recorded).toEqual(asked);

    // Every branch names the task's root session as its parent — the session
    // whose workspace the snapshot was taken from.
    expect(new Set(branchRequests.map(request => request.parentSessionId))).toEqual(
      new Set([STARTUP_SESSION]),
    );

    // ORDER: the snapshot precedes every branch, and every branch precedes the
    // first reviewer session. A snapshot taken later is a snapshot of another
    // reviewer's fixes.
    const snapshotAt = trace.findIndex(line => line.includes('snapshot create'));
    const firstReviewerAt = trace.findIndex(line => line.startsWith('spawn reviewer'));
    expect(snapshotAt).toBeGreaterThanOrEqual(0);
    expect(snapshotAt).toBeLessThan(firstReviewerAt);
  });

  // M35. The round is run with `--agent codex` while the fixture's default
  // (and, in a real deployment, the TASK's) is `claude`, so "ran what the loop
  // named" and "ran what the parent session was running" are different
  // observations. Pre-M35 `branchSession` had no `agent` field at all and the
  // server ran `parent.session.agent`, so this case could not even be
  // expressed — which is exactly why the defect survived M14's and M22's
  // sweeps: on `ah implement` the two agents coincided.
  it('runs branched reviewers as the agent the loop NAMED, not the parent session’s', async () => {
    const ctx = await implementContextFromArgs(
      args({ reviewers: '2', 'working-copy': 'worktree', agent: 'codex' }),
    );

    await runMilestone(ctx, ctx.selected[0]);

    expect(branchRequests).toHaveLength(2);
    for (const request of branchRequests) {
      expect(request.role).toBe('reviewer');
      expect(request.agent).toBe('codex');
    }
    // And the SESSION RECORDS say so, which is the only reading that could not
    // have come from the prompt.
    expect(new Set(reviewers().map(session => session.agent))).toEqual(new Set(['codex']));
  });

  it("puts a reviewer's fix on its own branch as a commit", async () => {
    const ctx = await implementContextFromArgs(
      args({ reviewers: '1', 'working-copy': 'worktree' }),
    );
    onSession = (role, prompt, cwd) => {
      if (role === 'reviewer') {
        fixingReviewer(prompt, cwd, 'fix-one.txt', 'null check on the parser');
      }
      if (role === 'supervisor') completingSupervisor(prompt);
    };

    await runMilestone(ctx, ctx.selected[0]);

    // The fix is a COMMIT on the reviewer's branch in the CAMPAIGN repository —
    // collected out of a workspace with its own object store, which is the step
    // that makes `ah review merge` able to see it at all.
    const branches = git(repo, ['branch', '--list', 'review-M0-*', '--format=%(refname:short)'])
      .split('\n')
      .filter(Boolean);
    expect(branches).toHaveLength(1);
    const log = git(repo, ['log', '--format=%s', branches[0]]);
    expect(log).toContain('null check on the parser');
    expect(git(repo, ['show', `${branches[0]}:fix-one.txt`])).toContain('null check on the parser');
  });

  // The interference case, asserted rather than argued: two reviewers fixing
  // different defects at the same time, in different workspaces, and BOTH
  // changes present afterwards.
  it('lands both reviewers‘ fixes, and neither loses the other’s change', async () => {
    const ctx = await implementContextFromArgs(
      args({ reviewers: '2', 'working-copy': 'worktree' }),
    );
    onSession = (role, prompt, cwd) => {
      if (role === 'reviewer') {
        const lens = /\*\*Your lens:\*\* (.+?)\./.exec(prompt)?.[1] ?? '';
        if (lens === REVIEW_LENSES[0]) {
          fixingReviewer(prompt, cwd, 'correctness.txt', 'fixed the off-by-one');
        } else {
          fixingReviewer(prompt, cwd, 'design.txt', 'removed the duplicated rule');
        }
      }
      if (role === 'supervisor') completingSupervisor(prompt);
    };

    await runMilestone(ctx, ctx.selected[0]);

    expect(peakReviewers).toBe(2);

    // Both fixes are on the coordinator branch the merge produced...
    const [merge] = ahCalls.filter(call => call[0] === 'review' && call[1] === 'merge');
    expect(merge).toBeDefined();
    const coordinator = `ah-review/${path.basename(merge[2])}`;
    expect(git(repo, ['show', `${coordinator}:correctness.txt`])).toContain('off-by-one');
    expect(git(repo, ['show', `${coordinator}:design.txt`])).toContain('duplicated rule');

    // ... and in the campaign's own checkout, because a fix that stays on a
    // branch nobody merges is the same defect as a finding nobody applies.
    expect(fs.existsSync(path.join(repo, 'correctness.txt'))).toBe(true);
    expect(fs.existsSync(path.join(repo, 'design.txt'))).toBe(true);
  });
});

describe('one reviewer launch, three isolations', () => {
  // A branched reviewer is launched by the same `launchReviewerSession` an
  // in-place reviewer (and every `ah review` reviewer) is — so its request is
  // shaped by the same code: the same role, the same agent, the same session
  // metadata, plus the round's label.
  it('shapes a branched reviewer’s request exactly as an in-place reviewer’s', async () => {
    const inPlace = await implementContextFromArgs(args({ reviewers: '2', agent: 'codex' }));
    await runMilestone(inPlace, inPlace.selected[0]);
    const spawned = spawnRequests.filter(request => request.role === 'reviewer');
    expect(spawned).toHaveLength(2);
    expect(branchRequests).toHaveLength(0);

    // The same milestone again, from the top, isolated this time.
    fs.writeFileSync(planPath, PLAN);
    const isolated = await implementContextFromArgs(
      args({
        reviewers: '2',
        'working-copy': 'worktree',
        agent: 'codex',
        'work-dir': path.join(tmp, 'work-isolated'),
      }),
    );
    await runMilestone(isolated, isolated.selected[0]);
    expect(branchRequests).toHaveLength(2);
    for (const [i, branch] of branchRequests.entries()) {
      expect(branch.role).toBe(spawned[i].role);
      expect(branch.agent).toBe(spawned[i].agent);
      expect(branch.metadata).toEqual({
        ...(spawned[i].metadata as Record<string, unknown>),
        label: 'review-M0-i1-r1',
      });
      expect(branch.name).toBe(`review-M0-i1-r1-reviewer-${i + 1}`);
    }
  });

  it('checks what the server recorded for a branched reviewer, and refuses what it cannot send', async () => {
    const launch = {
      reviewer: 'reviewer-1',
      prompt: 'review it',
      agent: 'claude',
      branch: 'review-M0-i1-r1-reviewer-1',
      metadata: { reviewer: 1 },
    };
    const isolation = {
      kind: 'branch' as const,
      parentSessionId: STARTUP_SESSION,
      snapshotId: 'snap-round',
      workingCopy: 'worktree',
    };
    const answer = (extra: Record<string, unknown>) =>
      vi.spyOn(sdk, 'branchSession').mockResolvedValueOnce({
        id: 'branch-session-x',
        snapshotId: 'snap-round',
        workspaceMount: '/ws/x',
        branchId: 'br_x',
        ...extra,
      });

    answer({});
    expect(await launchReviewerSession(launch, isolation, repo)).toEqual({
      reviewer: 'reviewer-1',
      sessionId: 'branch-session-x',
      execPath: '/ws/x',
      workingCopy: 'worktree',
      provider: 'agentharborfs',
      taskBranch: 'review-M0-i1-r1-reviewer-1',
      baseCommit: null,
      cleanupToken: null,
      snapshotId: 'snap-round',
      branchId: 'br_x',
    });
    expect(vi.mocked(sdk.branchSession)).toHaveBeenLastCalledWith(STARTUP_SESSION, {
      snapshotId: 'snap-round',
      name: 'review-M0-i1-r1-reviewer-1',
      injectedMessage: 'review it',
      role: 'reviewer',
      agent: 'claude',
      metadata: { reviewer: 1 },
    });

    answer({ snapshotId: 'snap-other' });
    await expect(launchReviewerSession(launch, isolation, repo)).rejects.toThrow(
      /was branched from snap-other, not from the round's snapshot snap-round/,
    );
    answer({ workspaceMount: undefined });
    await expect(launchReviewerSession(launch, isolation, repo)).rejects.toThrow(
      /returned no workspaceMount/,
    );
    answer({ id: undefined });
    await expect(launchReviewerSession(launch, isolation, repo)).rejects.toThrow(
      /returned no session id/,
    );

    // Refused before any request: a branch that names no agent, and a launch
    // slot the branch endpoint has nowhere to carry.
    const calls = vi.mocked(sdk.branchSession).mock.calls.length;
    await expect(launchReviewerSession({ ...launch, agent: ' ' }, isolation, repo)).rejects.toThrow(
      /must name the agent it runs/,
    );
    await expect(
      launchReviewerSession({ ...launch, launchSlot: 'acct' }, isolation, repo),
    ).rejects.toThrow(/cannot take a launch slot/);
    expect(vi.mocked(sdk.branchSession).mock.calls.length).toBe(calls);
  });
});

describe('what a reviewer is asked to do with what it finds', () => {
  it('is the Shared Review Harness contract, not a second one', async () => {
    const ctx = await implementContextFromArgs(args({ reviewers: '1' }));
    await runMilestone(ctx, ctx.selected[0]);

    const prompt = reviewers()[0].prompt;

    // The harness itself, verbatim — the same prompt every `ah review` reviewer
    // gets. Two prompts describing one job differently is the duplicated-rule
    // defect this campaign keeps closing.
    const harness = fs.readFileSync(
      path.join(process.cwd(), 'review-agents', 'Shared-Review-Harness.md'),
      'utf8',
    );
    for (const clause of [
      'OPERATIONAL PROTOCOL (The "Fix-First" Loop)',
      '**use your tools to fix it**',
      'you MUST persist every change you made into a git commit',
      '"fixes_applied"',
      '"blocking_issues"',
    ]) {
      expect(harness).toContain(clause);
      expect(prompt).toContain(clause);
    }

    // ... and the milestone half is its ROLE section, so the lens and the plan
    // still reach the reviewer.
    expect(prompt).toContain('**Review target:** milestone M0');
    expect(prompt).toContain(REVIEW_LENSES[0]);
    // The report-only schema the milestone loop used to invent is gone.
    expect(prompt).not.toContain('"blocking": [');
  });

  // The briefing is no longer the mechanism, so it must not read like one. It
  // orients a reviewer that is ALREADY in its own tree; it never hands out a
  // path for the reviewer to go to, because a path in a prompt is a path a
  // reviewer can ignore.
  it('orients an isolated reviewer without asking it to go anywhere', async () => {
    const ctx = await implementContextFromArgs(
      args({ reviewers: '1', 'working-copy': 'worktree' }),
    );
    await runMilestone(ctx, ctx.selected[0]);

    const reviewer = reviewers()[0];
    expect(reviewer.prompt).toContain('You are ALREADY in your own workspace');
    // The workspace path is NOT in the prompt: it is in the session record.
    expect(reviewer.prompt).not.toContain(reviewer.workspacePath);
    expect(reviewer.prompt).not.toContain(repo);
  });

  // A round that repaired everything it found must not read as a round full of
  // blocking work. Under the old report-only prompt there was no channel to say
  // otherwise: a reviewer's only list was `blocking`.
  it('counts a fixed finding as fixed, not as blocking', async () => {
    const ctx = await implementContextFromArgs(
      args({ reviewers: '2', 'working-copy': 'worktree' }),
    );
    onSession = (role, prompt, cwd) => {
      if (role === 'reviewer') {
        const lens = /\*\*Your lens:\*\* (.+?)\./.exec(prompt)?.[1] ?? '';
        fixingReviewer(
          prompt,
          cwd,
          lens === REVIEW_LENSES[0] ? 'a.txt' : 'b.txt',
          `fixed what ${lens} found`,
        );
      }
      if (role === 'supervisor') completingSupervisor(prompt);
    };

    await runMilestone(ctx, ctx.selected[0]);

    const reports = reviewers().map(session => reportPathIn(session.prompt));
    const summary = summarizeReviewRound(reports);
    expect(summary.fixes).toBe(2);
    expect(summary.blocking).toBe(0);
    expect(summary.unreadable).toBe(0);

    // And the supervisor is told not to spend an implementation cycle on them.
    const supervisor = sessions.find(session => session.role === 'supervisor')!.prompt;
    expect(supervisor).toContain('is **not** a reason to say `CONTINUE`');
  });

  it('never turns an unreadable report into a clean one', () => {
    const missing = path.join(tmp, 'absent.json');
    expect(readReviewReport(missing)).toBeNull();

    const malformed = path.join(tmp, 'bad.json');
    fs.writeFileSync(malformed, 'not json at all');
    expect(readReviewReport(malformed)).toBeNull();

    // A round of unreadable reports has zero blocking findings and that is
    // exactly why the count is reported separately: zero-because-clean and
    // zero-because-unreadable are different facts.
    expect(summarizeReviewRound([missing, malformed])).toEqual({
      fixes: 0,
      blocking: 0,
      warnings: 0,
      unreadable: 2,
    });
  });
});
