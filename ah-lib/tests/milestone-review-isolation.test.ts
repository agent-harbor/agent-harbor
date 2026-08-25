/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * What `ah implement`'s review round is allowed to do to the working copy, and
 * what its reviewers are asked to do with what they find.
 *
 * The two are ONE property, which is why they are in one file. M33's finding
 * was that `--working-copy` was read, printed and never consulted, so every
 * round fanned every reviewer into the campaign's single checkout at once; and
 * that milestone reviewers were handed a report-only prompt while `ah review`
 * reviewers on the same repository fix, test and commit. Either alone is a
 * defect. Together they are a trap: turning the reviewers into fixers without
 * first honouring the isolation is how two of them corrupt each other.
 *
 * ## What is real here and what is scripted
 *
 * `git` is real. The campaign workspace is a real repository, reviewer
 * workspaces are real worktrees on real branches, and the merge is a real
 * `git merge --no-ff` — so "two reviewers fixing different defects both land
 * and neither loses the other's change" is asserted by git rather than argued.
 *
 * `ah` is scripted, and the fake mirrors the commands it stands in for
 * (`ah snapshot create`, `ah branch create`, `ah review merge`,
 * `ah review cleanup`). What lives on the Rust side and is pinned there is the
 * merge ALGORITHM — `merge_review_branches_from_manifest` in
 * `crates/ah-cli/src/review.rs`, exercised by that crate's own tests. What is
 * pinned here is the loop's half: one snapshot taken before any reviewer, one
 * branch per reviewer off it, and a `parallel-reviewers.json` manifest that
 * names every reviewer branch and the single base commit they share — because
 * a manifest the merge cannot read is a round whose fixes are silently lost.
 *
 * The agent seam is scripted too: `spawnSession` records the role and the
 * prompt and hands control back, so a reviewer "session" is a callback that
 * really does edit and commit in the workspace its prompt named.
 */

import { spawnSync } from 'child_process';
import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

/** Everything the run did, in order, so ORDERING can be asserted. */
const trace: string[] = [];
/** Every `ah` invocation, argv by argv. */
const ahCalls: string[][] = [];
/** Every session the loop spawned. */
const sessions: Array<{ role: string; prompt: string }> = [];
/** The high-water mark of simultaneously-active reviewer sessions. */
let activeReviewers = 0;
let peakReviewers = 0;
/** What each spawned session does when it runs. */
let onSession: (role: string, prompt: string) => void = () => {};

/** The campaign's own git repository. */
let repo: string;
let tmp: string;
let planPath: string;
let snapshotCounter = 0;
/** `--from-snapshot <id>` → the commit that snapshot stands for. */
const snapshots = new Map<string, string>();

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
 * The `ah` commands this loop composes, standing in for the real ones.
 *
 * Deliberately NARROW: an argv the loop should not be sending falls through to
 * an empty string rather than being quietly accepted, and the ordering trace
 * records exactly what was sent.
 */
vi.mock('../loops/ask.js', () => ({
  runAh: async (args: string[]) => {
    ahCalls.push(args);
    trace.push(`ah ${args.join(' ')}`);

    // `ah --json snapshot create --workspace-path <ws> --name <label>`
    if (args.includes('snapshot') && args.includes('create')) {
      const workspace = flagOf(args, '--workspace-path')!;
      const id = `snap-${++snapshotCounter}`;
      snapshots.set(id, git(workspace, ['rev-parse', 'HEAD']));
      return JSON.stringify({ id, contentId: `ah1s:${id}` });
    }

    // `ah --json branch create --cwd <ws> --working-copy <m> --task-id <b>
    //  [--from-snapshot <id>]` — a real worktree on a real branch, which is what
    // the git snapshot provider's `worktree` mode prepares.
    if (args.includes('branch') && args.includes('create')) {
      const workspace = flagOf(args, '--cwd')!;
      const taskBranch = flagOf(args, '--task-id')!;
      const from = flagOf(args, '--from-snapshot');
      const base = from ? snapshots.get(from)! : git(workspace, ['rev-parse', 'HEAD']);
      const execPath = path.join(tmp, 'branches', taskBranch);
      fs.mkdirSync(path.dirname(execPath), { recursive: true });
      git(workspace, ['worktree', 'add', '-b', taskBranch, execPath, base]);
      return JSON.stringify({
        branch_id: `br_${taskBranch}`,
        exec_path: execPath,
        working_copy: flagOf(args, '--working-copy') ?? 'worktree',
        provider: 'git',
        cleanup_token: `git:${execPath}`,
        task_branch: taskBranch,
      });
    }

    // `ah review merge <run-dir>` — the coordinator merge, mirroring
    // `merge_review_branches_from_manifest`: one worktree at the shared base,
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
      ) as Array<{ workspace: string }>;
      for (const entry of manifest) {
        git(repo, ['worktree', 'remove', '--force', entry.workspace]);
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

vi.mock('@agent-harbor/sdk', () => ({
  sdk: {
    appendMilestoneEntry: async () => ({}),
    spawnSession: async (request: { role: string; prompt: string }) => {
      sessions.push({ role: request.role, prompt: request.prompt });
      const id = `session-${sessions.length}`;
      if (request.role === 'reviewer') {
        activeReviewers += 1;
        peakReviewers = Math.max(peakReviewers, activeReviewers);
      }
      trace.push(`spawn ${request.role} ${id}`);
      // A real spawn yields to the event loop, and it has to yield here too:
      // without a suspension point nothing could ever overlap and "at most one
      // at a time" would pass for a fan-out that never actually fanned out.
      await new Promise(resolve => setTimeout(resolve, 1));
      onSession(request.role, request.prompt);
      return { id, role: request.role };
    },
    subscribeEvents: async function* (sessionId: string) {
      await new Promise(resolve => setTimeout(resolve, 1));
      const index = Number(String(sessionId).replace('session-', '')) - 1;
      if (sessions[index]?.role === 'reviewer') activeReviewers -= 1;
      yield { type: 'turn_complete', final: true };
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
const { resolveReviewExecution } = await import('../loops/review-isolation.js');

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

/** The workspace and branch a reviewer's prompt told it to work in. */
function briefingIn(prompt: string): { execPath: string; branch: string } | null {
  const workspace = /Your isolated workspace for this review is `([^`]+)`/.exec(prompt);
  const branch = /branch `([^`]+)`/.exec(prompt);
  return workspace && branch ? { execPath: workspace[1], branch: branch[1] } : null;
}

/**
 * Where this reviewer was told to write its report.
 *
 * Two spellings are accepted on purpose, and NOT because either is acceptable:
 * the harness names the file as `${output_file}` ("the prompt variable `…`")
 * and the report-only prompt this milestone replaced named it as "Write `…`".
 * A scripted reviewer that could only read the new spelling would make every
 * case in this file fail for the same reason — "the prompt changed" — and hide
 * the failures that are actually about concurrency, snapshots and merges.
 */
function reportPathIn(prompt: string): string {
  const match = /prompt variable `([^`]+)`/.exec(prompt) ?? /Write `([^`]+)`/.exec(prompt);
  if (!match) throw new Error(`the reviewer prompt names no report file:\n${prompt}`);
  return match[1];
}

/** A reviewer that finds a defect, fixes it, commits it, and reports. */
function fixingReviewer(prompt: string, file: string, description: string): void {
  const briefing = briefingIn(prompt);
  const report = reportPathIn(prompt);
  const fixes: Array<Record<string, string>> = [];
  if (briefing) {
    fs.writeFileSync(path.join(briefing.execPath, file), `${description}\n`);
    git(briefing.execPath, ['add', file]);
    git(briefing.execPath, [
      '-c',
      'user.email=r@example.com',
      '-c',
      'user.name=Reviewer',
      'commit',
      '-m',
      `review(${briefing.branch}): ${description}`,
    ]);
    fixes.push({ path: file, description, verification: 'ran the scoped test' });
  }
  fs.mkdirSync(path.dirname(report), { recursive: true });
  fs.writeFileSync(
    report,
    JSON.stringify({
      summary: description,
      fixes_applied: fixes,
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
  fs.rmSync(tmp, { recursive: true, force: true });
});

describe('`--working-copy` decides how many reviewers may touch the tree', () => {
  // The flag used to be read, printed and never consulted, so this is the
  // discriminating case: before the fix `runSessionsConcurrently` started all
  // three at once and the peak was 3.
  it('runs one reviewer at a time in place, because they now fix what they find', async () => {
    const ctx = await implementContextFromArgs(args({ reviewers: '3' }));
    expect(ctx.workingCopy).toBe('in-place');

    await runMilestone(ctx, ctx.selected[0]);

    expect(sessions.filter(session => session.role === 'reviewer')).toHaveLength(3);
    expect(peakReviewers).toBe(1);
    // ... and no snapshot or branch was taken for a mode that does not use one.
    expect(ahCalls.some(call => call.includes('snapshot'))).toBe(false);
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

describe('the isolated path', () => {
  it('takes ONE snapshot, before any reviewer starts, and branches each off it', async () => {
    const ctx = await implementContextFromArgs(
      args({ reviewers: '3', 'working-copy': 'worktree' }),
    );

    await runMilestone(ctx, ctx.selected[0]);

    const snapshotCalls = ahCalls.filter(
      call => call.includes('snapshot') && call.includes('create'),
    );
    expect(snapshotCalls).toHaveLength(1);

    // Three branches, all off the SAME snapshot. Three snapshots would be three
    // different trees, and three reviews of three trees are not three reviews
    // of one milestone.
    const branchCalls = ahCalls.filter(call => call.includes('branch') && call.includes('create'));
    expect(branchCalls).toHaveLength(3);
    const sources = new Set(branchCalls.map(call => flagOf(call, '--from-snapshot')));
    expect(sources.size).toBe(1);
    expect([...sources][0]).toBeTruthy();

    // ORDER: the snapshot precedes every branch, and every branch precedes the
    // first reviewer session. A snapshot taken later is a snapshot of another
    // reviewer's fixes.
    const snapshotAt = trace.findIndex(line => line.includes('snapshot create'));
    const lastBranchAt = trace.map(l => l.includes('branch create')).lastIndexOf(true);
    const firstReviewerAt = trace.findIndex(line => line.startsWith('spawn reviewer'));
    expect(snapshotAt).toBeGreaterThanOrEqual(0);
    expect(snapshotAt).toBeLessThan(lastBranchAt);
    expect(lastBranchAt).toBeLessThan(firstReviewerAt);

    // The branches really exist, one per reviewer.
    const branches = git(repo, ['branch', '--list', 'review-M0-*', '--format=%(refname:short)']);
    expect(branches.split('\n').filter(Boolean)).toHaveLength(3);
  });

  it("puts a reviewer's fix on its own branch as a commit", async () => {
    const ctx = await implementContextFromArgs(
      args({ reviewers: '1', 'working-copy': 'worktree' }),
    );
    onSession = (role, prompt) => {
      if (role === 'reviewer') fixingReviewer(prompt, 'fix-one.txt', 'null check on the parser');
      if (role === 'supervisor') completingSupervisor(prompt);
    };

    await runMilestone(ctx, ctx.selected[0]);

    const reviewer = sessions.find(session => session.role === 'reviewer')!;
    const briefing = briefingIn(reviewer.prompt);
    expect(briefing).not.toBeNull();

    // The fix is a COMMIT on the reviewer's branch, not a dirty file in a
    // workspace that cleanup then threw away.
    const log = git(repo, ['log', '--format=%s', briefing!.branch]);
    expect(log).toContain('null check on the parser');
    expect(git(repo, ['show', `${briefing!.branch}:fix-one.txt`])).toContain(
      'null check on the parser',
    );
  });

  // The interference case, asserted rather than argued: two reviewers fixing
  // different defects at the same time, in different workspaces, and BOTH
  // changes present afterwards.
  it('lands both reviewers‘ fixes, and neither loses the other’s change', async () => {
    const ctx = await implementContextFromArgs(
      args({ reviewers: '2', 'working-copy': 'worktree' }),
    );
    onSession = (role, prompt) => {
      if (role === 'reviewer') {
        const lens = /\*\*Your lens:\*\* (.+?)\./.exec(prompt)?.[1] ?? '';
        if (lens === REVIEW_LENSES[0]) {
          fixingReviewer(prompt, 'correctness.txt', 'fixed the off-by-one');
        } else {
          fixingReviewer(prompt, 'design.txt', 'removed the duplicated rule');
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

describe('what a reviewer is asked to do with what it finds', () => {
  it('is the Shared Review Harness contract, not a second one', async () => {
    const ctx = await implementContextFromArgs(args({ reviewers: '1' }));
    await runMilestone(ctx, ctx.selected[0]);

    const prompt = sessions.find(session => session.role === 'reviewer')!.prompt;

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

  // A round that repaired everything it found must not read as a round full of
  // blocking work. Under the old report-only prompt there was no channel to say
  // otherwise: a reviewer's only list was `blocking`.
  it('counts a fixed finding as fixed, not as blocking', async () => {
    const ctx = await implementContextFromArgs(
      args({ reviewers: '2', 'working-copy': 'worktree' }),
    );
    onSession = (role, prompt) => {
      if (role === 'reviewer') {
        const lens = /\*\*Your lens:\*\* (.+?)\./.exec(prompt)?.[1] ?? '';
        fixingReviewer(
          prompt,
          lens === REVIEW_LENSES[0] ? 'a.txt' : 'b.txt',
          `fixed what ${lens} found`,
        );
      }
      if (role === 'supervisor') completingSupervisor(prompt);
    };

    await runMilestone(ctx, ctx.selected[0]);

    const reports = sessions
      .filter(session => session.role === 'reviewer')
      .map(session => reportPathIn(session.prompt));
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
