/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The decisions `ah review`'s loop makes, held to what they were when the loop
 * was Rust.
 *
 * M2 of `milestones/2026-09-28-ah-review-as-an-ah-lib-workflow.milestones.org`
 * moved the reviewer-driving loop out of `crates/ah-cli/src/review.rs` into
 * `ah-lib/loops/review-fan-out.ts`. The Rust unit tests that pinned the loop's
 * decisions moved with it, and are here — each one naming the Rust test it
 * replaces, so the coverage can be audited across the move:
 *
 * - how `--working-copy` and `--jobs` resolve into a concurrency
 *   (`default_review_execution_runs_in_place_sequentially` and its four
 *   siblings, `jobs_zero_is_rejected`);
 * - the schema gate's nudge loop and its accounting
 *   (`reviewer_gate_*`, `test_a_nudge_attempted_and_not_delivered_is_still_budget_spent`,
 *   the ledger half of `test_attempt_counts_and_the_remaining_budget_are_carried_on_the_run_record`);
 * - the run manifest (`parallel_manifest_records_cleanup_and_archive_paths`,
 *   the manifest half of `test_the_resolved_loop_mode_is_recorded_in_the_manifest_and_report`
 *   and of `review_credential_projection_is_minimal_private_and_ephemeral`);
 * - the report archive (`archive_review_reports_*`);
 * - the multiplexer path's wait on status files
 *   (`parallel_reviewer_wait_collects_invalid_report_and_other_failures`,
 *   `parallel_reviewer_waits_for_delayed_status_file`);
 * - an interrupted concurrent phase (`parallel_review_phase_sigterm_returns_error_for_cleanup_path`).
 *
 * The steps are scripted (`review-steps-double.ts`); git, where an assertion
 * is about git, is real. What each step does is pinned on the Rust side and,
 * end to end, by `tests/e2e-tests/review-conformance`.
 */

import { spawnSync } from 'child_process';
import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  AttemptLedger,
  REVIEWER_NUDGE_BUDGET,
  manifestEntries,
  runReviewFanOut,
  runSchemaGate,
} from '../loops/review-fan-out.js';
import {
  archiveReviewReports,
  resolveReviewExecution,
  writeRunManifest,
} from '../loops/review-isolation.js';
import { scriptedPlan, world } from './review-steps-double.js';

// Hoisted above the imports by vitest, so the loop composes the scripted steps.
vi.mock('../loops/review-steps.js', () => import('./review-steps-double.js'));

let tmp: string;
let repo: string;
let runDir: string;
let printed: string[];

beforeEach(() => {
  tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'review-fan-out-'));
  repo = path.join(tmp, 'repo');
  runDir = path.join(tmp, 'run');
  fs.mkdirSync(repo, { recursive: true });
  world.reset({ repoRoot: repo, runDir });
  printed = [];
  const capture = (...parts: unknown[]) => {
    printed.push(parts.map(String).join(' '));
  };
  vi.spyOn(console, 'log').mockImplementation(capture);
  vi.spyOn(console, 'warn').mockImplementation(capture);
  vi.spyOn(console, 'error').mockImplementation(capture);
});

afterEach(() => {
  vi.restoreAllMocks();
  fs.rmSync(tmp, { recursive: true, force: true });
});

function git(cwd: string, args: string[]): string {
  const result = spawnSync('git', ['-C', cwd, ...args], { encoding: 'utf8' });
  if (result.status !== 0) throw new Error(`git ${args.join(' ')} failed: ${result.stderr}`);
  return (result.stdout ?? '').trim();
}

function initRepo(dir: string): string {
  fs.mkdirSync(dir, { recursive: true });
  git(dir, ['init', '-q', '-b', 'main']);
  git(dir, ['config', 'user.email', 'review@test.invalid']);
  git(dir, ['config', 'user.name', 'Review']);
  git(dir, ['config', 'commit.gpgsign', 'false']);
  fs.writeFileSync(path.join(dir, 'tracked.txt'), 'base\n');
  git(dir, ['add', '.']);
  git(dir, ['commit', '-qm', 'base']);
  return git(dir, ['rev-parse', 'HEAD']);
}

function modeBits(file: string): number {
  return fs.statSync(file).mode & 0o777;
}

/** The invocation the dispatcher hands the loop. */
function invocation(extra: string[] = []): string[] {
  return [
    'codebase',
    `--repo-root=${repo}`,
    '--agent=claude',
    '--merge-policy=manual',
    '--push-policy=never',
    '--loop=smart',
    ...extra,
  ];
}

// ---------------------------------------------------------------------------
// Execution
// ---------------------------------------------------------------------------

describe('resolveReviewExecution', () => {
  it('reviews in place one reviewer at a time by default', () => {
    // was: default_review_execution_runs_in_place_sequentially
    expect(resolveReviewExecution('in-place', 6)).toEqual({
      workingCopy: 'in-place',
      concurrency: 1,
      isolated: false,
      sharedCheckout: false,
    });
  });

  it('runs an explicit job count in place, flagged as a shared checkout', () => {
    // was: jobs_override_can_run_in_place_concurrently
    expect(resolveReviewExecution('in-place', 4, 4)).toEqual({
      workingCopy: 'in-place',
      concurrency: 4,
      isolated: false,
      sharedCheckout: true,
    });
  });

  it('runs every isolated reviewer at once for an agent with no cap', () => {
    // was: isolated_review_defaults_to_all_reviewers_for_unrestricted_agent
    expect(resolveReviewExecution('isolated', 6, undefined, null).concurrency).toBe(6);
    expect(resolveReviewExecution('worktree', 3).concurrency).toBe(3);
    expect(resolveReviewExecution('cow-overlay', 3).isolated).toBe(true);
  });

  it("caps an isolated review's default concurrency at the agent's limit", () => {
    // was: isolated_review_caps_default_concurrency_for_claude_agent
    const execution = resolveReviewExecution('isolated', 6, undefined, 2);
    expect(execution.concurrency).toBe(2);
    expect(execution.isolated).toBe(true);
  });

  it('lets an explicit job count past the agent cap, and caps it to the reviewers', () => {
    // was: isolated_review_claude_jobs_override_bypasses_cap
    expect(resolveReviewExecution('isolated', 6, 5, 2).concurrency).toBe(5);
    expect(resolveReviewExecution('isolated', 3, 8, 2).concurrency).toBe(3);
  });

  it('refuses a job count below one', () => {
    // was: jobs_zero_is_rejected (the CLI refuses `--jobs 0` before the loop
    // runs; this is the loop's own guard for a policy that computes one)
    expect(() => resolveReviewExecution('isolated', 2, 0)).toThrow(/at least 1/);
  });
});

// ---------------------------------------------------------------------------
// The schema gate
// ---------------------------------------------------------------------------

describe('the schema gate', () => {
  /** Steps whose `check` answers from a script and whose `nudge` is recorded. */
  function gateSteps(checks: Array<string | true>, nudgeFails = false) {
    const nudges: Array<{ attempt: number; errors: string }> = [];
    let checked = 0;
    return {
      nudges,
      checked: () => checked,
      steps: {
        async run(op: string, _flags: string[] = [], input?: unknown) {
          if (op === 'check') {
            const answer = checks[checked++];
            if (answer === undefined) throw new Error('the gate checked more often than scripted');
            return answer === true
              ? { ok: true, valid: true }
              : { ok: true, valid: false, error: answer };
          }
          if (op === 'nudge') {
            const request = input as { attempt: number; errors: string };
            nudges.push({ attempt: request.attempt, errors: request.errors });
            if (nudgeFails) throw new Error('the reviewer session is gone');
            return { ok: true };
          }
          throw new Error(`unexpected step ${op}`);
        },
        async try() {
          throw new Error('the gate uses run()');
        },
      },
    };
  }
  const plan = scriptedPlan('security', '/run');

  it('passes immediately when the first report is valid', async () => {
    // was: reviewer_gate_passes_immediately_when_first_output_is_valid
    const gate = gateSteps([true]);
    const ledger = new AttemptLedger();
    expect(await runSchemaGate(gate.steps, plan, REVIEWER_NUDGE_BUDGET, ledger)).toBeUndefined();
    expect(gate.nudges).toHaveLength(0);
    expect(ledger.snapshot()).toEqual([
      { child: 'security', attempts: 1, nudgesSent: 0, budget: REVIEWER_NUDGE_BUDGET },
    ]);
  });

  it('nudges with the validation errors until the reviewer produces a valid report', async () => {
    // was: reviewer_gate_nudges_until_reviewer_produces_valid_output
    const gate = gateSteps(['missing verdict', 'blocking_issues is not an array', true]);
    const ledger = new AttemptLedger();
    expect(await runSchemaGate(gate.steps, plan, REVIEWER_NUDGE_BUDGET, ledger)).toBeUndefined();
    expect(gate.nudges).toEqual([
      { attempt: 1, errors: 'missing verdict' },
      { attempt: 2, errors: 'blocking_issues is not an array' },
    ]);
    expect(ledger.snapshot()[0]).toMatchObject({ attempts: 3, nudgesSent: 2 });
  });

  it('passes a hallucinated fix path to the reviewer verbatim', async () => {
    // was: reviewer_gate_nudges_then_passes_when_reviewer_corrects_hallucination
    const missing = 'platform/crates/ah-platform-api/src/invitation_handlers.rs';
    const halluc =
      `security-lifecycle reviewer report lists 1 fix path(s) that are not present in the ` +
      `workspace's actual git diff against base abc at /tmp/ws: [${missing}].`;
    const gate = gateSteps([halluc, true]);
    expect(
      await runSchemaGate(gate.steps, plan, REVIEWER_NUDGE_BUDGET, new AttemptLedger()),
    ).toBeUndefined();
    expect(gate.nudges).toHaveLength(1);
    expect(gate.nudges[0].errors).toContain(missing);
    expect(gate.nudges[0].errors).toContain("not present in the workspace's actual git diff");
  });

  it('reports an infrastructure failure once the budget is spent', async () => {
    // was: reviewer_gate_marks_infrastructure_failure_after_three_failed_retries
    const gate = gateSteps(['bad 1', 'bad 2', 'bad 3', 'bad 4']);
    const ledger = new AttemptLedger();
    expect(await runSchemaGate(gate.steps, plan, REVIEWER_NUDGE_BUDGET, ledger)).toBe('bad 4');
    expect(gate.checked()).toBe(REVIEWER_NUDGE_BUDGET + 1);
    expect(gate.nudges).toHaveLength(REVIEWER_NUDGE_BUDGET);
    expect(ledger.snapshot()[0]).toMatchObject({
      attempts: REVIEWER_NUDGE_BUDGET + 1,
      nudgesSent: REVIEWER_NUDGE_BUDGET,
    });
  });

  it('counts a nudge that could not be delivered as budget spent', async () => {
    // was: test_a_nudge_attempted_and_not_delivered_is_still_budget_spent
    const gate = gateSteps(['bad report'], true);
    const ledger = new AttemptLedger();
    await expect(runSchemaGate(gate.steps, plan, REVIEWER_NUDGE_BUDGET, ledger)).rejects.toThrow(
      /failed to deliver schema-validation nudge to reviewer session \(attempt 1\): the reviewer session is gone/,
    );
    expect(ledger.snapshot()).toEqual([
      { child: 'security', attempts: 1, nudgesSent: 1, budget: REVIEWER_NUDGE_BUDGET },
    ]);
  });

  it('keeps one entry per reviewer, replaced when the reviewer is gated again', () => {
    // was: the ledger half of
    // test_attempt_counts_and_the_remaining_budget_are_carried_on_the_run_record
    const ledger = new AttemptLedger();
    expect(ledger.snapshot()).toEqual([]);
    ledger.record('security-injection', 4, 3, 3);
    ledger.record('idioms', 2, 1, 3);
    ledger.record('goal-adherence', 1, 0, 3);
    ledger.record('idioms', 3, 2, 3);
    const entries = ledger.snapshot();
    expect(entries.map(entry => entry.child)).toEqual([
      'security-injection',
      'idioms',
      'goal-adherence',
    ]);
    expect(entries[1]).toEqual({ child: 'idioms', attempts: 3, nudgesSent: 2, budget: 3 });
  });
});

// ---------------------------------------------------------------------------
// The manifest and the archive
// ---------------------------------------------------------------------------

describe('the run manifest', () => {
  it('records every path cleanup and merge read, and the loop mode, but no credential', () => {
    // was: parallel_manifest_records_cleanup_and_archive_paths, and the
    // manifest halves of the loop-mode and credential-projection tests
    const plan = {
      ...scriptedPlan('security', runDir),
      credentialProjection: '/tmp/ah-review-credentials-secret',
      remotePatchFile: `${runDir}/ah-review-security.patch`,
    };
    plan.workspace.taskBranch = 'ah-review-security-1234';
    plan.workspace.baseCommit = 'abc123';
    const manifestPath = writeRunManifest(runDir, manifestEntries([plan], 'rigid'));
    const text = fs.readFileSync(manifestPath, 'utf8');
    const [entry] = JSON.parse(text) as Array<Record<string, unknown>>;
    expect(entry).toEqual({
      reviewer: 'security',
      workspace: plan.workspace.execPath,
      cleanupToken: 'token-security',
      workingCopy: 'worktree',
      provider: 'git',
      taskBranch: 'ah-review-security-1234',
      baseCommit: 'abc123',
      promptFile: plan.promptFile,
      promptArchiveFile: plan.archivedPromptFile,
      reportFile: plan.outputFile,
      reportArchiveFile: plan.archivedOutputFile,
      remotePatchFile: plan.remotePatchFile,
      statusFile: plan.statusFile,
      loopMode: 'rigid',
    });
    expect(text).not.toContain('ah-review-credentials-secret');
    if (process.platform !== 'win32') expect(modeBits(manifestPath)).toBe(0o600);
  });
});

describe('archiveReviewReports', () => {
  function archivable(execPath: string, reviewer: string, extra: Record<string, unknown> = {}) {
    return {
      outputFile: path.join(execPath, 'target/ah-review/run', `ah-review-${reviewer}.json`),
      archivedOutputFile: path.join(runDir, 'reports', `ah-review-${reviewer}.json`),
      execPath,
      taskBranch: null as string | null,
      baseCommit: null as string | null,
      ...extra,
    };
  }

  it('copies every report that exists out of its workspace, and only those', () => {
    // was: archive_review_reports_copies_every_existing_workspace_report
    const reports = [
      archivable(path.join(tmp, 'ws-a'), 'security-access-control'),
      archivable(path.join(tmp, 'ws-b'), 'security-secrets'),
      archivable(path.join(tmp, 'ws-c'), 'security-injection'),
    ];
    const bodies = ['{"verdict":"pass"}', '{"verdict":"fail"}'];
    for (const [index, body] of bodies.entries()) {
      fs.mkdirSync(path.dirname(reports[index].outputFile), { recursive: true });
      fs.writeFileSync(reports[index].outputFile, body);
    }
    archiveReviewReports(reports);
    // Not git checkouts, so nothing to enrich: byte for byte.
    expect(fs.readFileSync(reports[0].archivedOutputFile, 'utf8')).toBe(bodies[0]);
    expect(fs.readFileSync(reports[1].archivedOutputFile, 'utf8')).toBe(bodies[1]);
    expect(
      fs.existsSync(reports[2].archivedOutputFile),
      'a reviewer that wrote nothing has nothing archived',
    ).toBe(false);
  });

  it("fills in the branch, commit and base a reviewer left null, from its workspace's HEAD", () => {
    // was: archive_review_reports_enriches_null_metadata_from_task_branch_head
    const workspace = path.join(tmp, 'workspace');
    const base = initRepo(workspace);
    const taskBranch = 'ah-review-security-secrets-805744fe';
    git(workspace, ['checkout', '-qb', taskBranch]);
    fs.writeFileSync(path.join(workspace, 'tracked.txt'), 'review fix\n');
    git(workspace, ['commit', '-qam', 'review(security-secrets): fix']);
    const head = git(workspace, ['rev-parse', 'HEAD']);
    const report = archivable(workspace, 'security-secrets', { taskBranch, baseCommit: base });
    fs.mkdirSync(path.dirname(report.outputFile), { recursive: true });
    fs.writeFileSync(
      report.outputFile,
      JSON.stringify({
        summary: 'ok',
        branch: null,
        commit: null,
        blocking_issues: [],
        customReviewerField: { nested: true },
        verdict: 'pass',
      }),
      { mode: 0o644 },
    );
    archiveReviewReports([report]);
    const archived = JSON.parse(fs.readFileSync(report.archivedOutputFile, 'utf8'));
    expect(archived.branch).toBe(taskBranch);
    expect(archived.commit).toBe(head);
    expect(archived.baseCommit).toBe(base);
    expect(archived.customReviewerField).toEqual({ nested: true });
    if (process.platform !== 'win32') expect(modeBits(report.archivedOutputFile)).toBe(0o600);
  });

  it('fills in the commit for a reviewer with no task branch', () => {
    // was: archive_review_reports_enriches_commit_without_task_branch
    const workspace = path.join(tmp, 'workspace');
    initRepo(workspace);
    fs.writeFileSync(path.join(workspace, 'tracked.txt'), 'in-place review fix\n');
    git(workspace, ['commit', '-qam', 'review(security-auth): fix']);
    const head = git(workspace, ['rev-parse', 'HEAD']);
    const report = archivable(workspace, 'security-auth');
    fs.mkdirSync(path.dirname(report.outputFile), { recursive: true });
    fs.writeFileSync(report.outputFile, JSON.stringify({ verdict: 'pass', commit: null }));
    archiveReviewReports([report]);
    const archived = JSON.parse(fs.readFileSync(report.archivedOutputFile, 'utf8'));
    expect(archived.commit).toBe(head);
    expect(archived.branch).toBeUndefined();
    expect(archived.baseCommit).toBeUndefined();
  });

  it('never overwrites what the reviewer stated', () => {
    // was: archive_review_reports_preserves_existing_non_null_metadata
    const workspace = path.join(tmp, 'workspace');
    initRepo(workspace);
    const report = archivable(workspace, 'idioms', {
      taskBranch: 'ah-review-idioms-1',
      baseCommit: 'base-from-plan',
    });
    fs.mkdirSync(path.dirname(report.outputFile), { recursive: true });
    const stated = {
      verdict: 'pass',
      branch: 'stated',
      commit: 'stated-commit',
      baseCommit: 'stated-base',
    };
    fs.writeFileSync(report.outputFile, JSON.stringify(stated));
    archiveReviewReports([report]);
    expect(JSON.parse(fs.readFileSync(report.archivedOutputFile, 'utf8'))).toEqual(stated);
  });

  it('writes archives readable by their owner only, even over a wider existing file', () => {
    // was: archive_review_reports_writes_owner_only_report_archives
    if (process.platform === 'win32') return;
    const report = archivable(path.join(tmp, 'ws'), 'security');
    fs.mkdirSync(path.dirname(report.outputFile), { recursive: true });
    fs.writeFileSync(report.outputFile, '{"verdict":"pass"}', { mode: 0o644 });
    fs.mkdirSync(path.dirname(report.archivedOutputFile), { recursive: true });
    fs.writeFileSync(report.archivedOutputFile, 'stale', { mode: 0o644 });
    archiveReviewReports([report]);
    expect(modeBits(report.archivedOutputFile)).toBe(0o600);
    expect(fs.readFileSync(report.archivedOutputFile, 'utf8')).toBe('{"verdict":"pass"}');
  });
});

// ---------------------------------------------------------------------------
// The loop, end to end against scripted steps
// ---------------------------------------------------------------------------

describe('the review loop', () => {
  it('runs the default shape one reviewer at a time in the checkout, and cancels the rest on a failure', async () => {
    world.config!.handlers.accept = call => {
      const plan = (call.input as { plan: { reviewer: string } }).plan;
      return plan.reviewer === 'security'
        ? { ok: true, passing: false, verdict: 'fail', blockingIssues: 2 }
        : undefined;
    };
    world.config!.reviewers = ['security', 'architecture', 'idioms'];
    const status = await runReviewFanOut(invocation(['--working-copy=in-place']));
    expect(status).toBe(1);
    expect(world.callsOf('prepare')[0].flags).toContain('--shape=direct');
    expect(world.callsOf('launch')).toHaveLength(1);
    const sessions = world.callsOf('session').map(call => call.input);
    expect(sessions).toEqual([
      { event: 'finished', reviewers: ['security'], outcome: 'failed' },
      { event: 'finished', reviewers: ['architecture', 'idioms'], outcome: 'cancelled' },
    ]);
    // Nothing was prepared, so nothing is collected, merged or torn down; the
    // run is settled rather than finished.
    expect(world.ops()).not.toContain('merge');
    expect(world.ops()).not.toContain('teardown');
    const settle = world.callsOf('settle')[0];
    expect(settle.input).toMatchObject({
      failed: true,
      reviewers: ['security', 'architecture', 'idioms'],
    });
    expect(printed.join('\n')).toContain('security reviewer failed: 2 blocking issue(s)');
    // The daemon is stopped before the run is settled.
    expect(world.ops().indexOf('daemon-stop')).toBeLessThan(world.ops().indexOf('settle'));
  });

  it('tells a dry run the shape it decided, rather than letting the step re-derive it', async () => {
    // The plan a dry run prints is the plan the run would take, so the shape
    // comes from the loop's (overridable) execution, not from the flags again.
    await runReviewFanOut(invocation(['--working-copy=in-place', '--dry-run']));
    await runReviewFanOut(invocation(['--working-copy=in-place', '--jobs=2', '--dry-run']));
    await runReviewFanOut(invocation(['--working-copy=worktree', '--dry-run']));
    expect(
      world.callsOf('dry-run').map(call => call.flags.find(f => f.startsWith('--shape='))),
    ).toEqual(['--shape=direct', '--shape=prepared', '--shape=prepared']);
    // A dry run launches, prepares and registers nothing.
    for (const op of ['prepare', 'launch', 'settle', 'finish']) {
      expect(world.ops(), op).not.toContain(op);
    }
  });

  it('runs every phase of a prepared run in order, and reports it finished', async () => {
    const status = await runReviewFanOut(invocation(['--working-copy=worktree']));
    expect(status).toBe(0);
    const ops = world.ops();
    const order = [
      'begin',
      'start',
      'prepare',
      'setup',
      'launch',
      'merge',
      'complete',
      'harvest',
      'teardown',
      'finish',
      'daemon-stop',
    ];
    for (let i = 1; i < order.length; i++) {
      expect(ops.indexOf(order[i - 1]), `${order[i - 1]} before ${order[i]}`).toBeLessThan(
        ops.indexOf(order[i]),
      );
    }
    expect(ops).not.toContain('settle');
    const finish = world.callsOf('finish')[0].input as Record<string, unknown>;
    expect(finish.phases).toEqual({
      reviewers: 'succeeded',
      collection: 'succeeded',
      merge: 'succeeded',
      'post-completion': 'succeeded',
      archive: 'succeeded',
    });
    expect(finish.childrenReleased).toBe(true);
    expect(world.callsOf('setup')[0].flags).toContain(`--owner-pid=${process.pid}`);
    expect(world.callsOf('prepare')[0].flags).toContain(`--owner-pid=${process.pid}`);
    expect(printed.join('\n')).toContain(
      'All prepared review agents completed with pass verdicts.',
    );
  });

  it('fails a run whose merge conflicted, keeps its workspaces, and says so', async () => {
    world.config!.handlers.merge = () => ({
      ok: true,
      outcome: { kind: 'conflict', branch: 'ah-review/scripted-run', conflicts: ['tracked.txt'] },
      failureMessage:
        'coordinator merge into ah-review/scripted-run stopped on conflict (1 file(s)).',
      originalHead: null,
    });
    const status = await runReviewFanOut(invocation(['--working-copy=worktree', '--loop=rigid']));
    expect(status).toBe(1);
    expect(world.callsOf('teardown')[0].flags).toContain('--keep');
    const finish = world.callsOf('finish')[0];
    expect(finish.flags).toContain('--keep');
    expect((finish.input as { phases: Record<string, string> }).phases.merge).toBe('failed');
    expect(printed.join('\n')).toContain('stopped on conflict');
  });

  it('waits on the panes, gates each reviewer as its status file appears, and collects every failure', async () => {
    // was: parallel_reviewer_waits_for_delayed_status_file and
    // parallel_reviewer_wait_collects_invalid_report_and_other_failures
    world.config!.usesMultiplexer = true;
    world.config!.reviewers = ['security', 'architecture', 'idioms'];
    const statuses: Record<string, string> = {
      security: '0\n',
      architecture: '0\n',
      idioms: '7\n',
    };
    world.config!.handlers.panes = call => {
      const plans = (call.input as { plans: Array<{ reviewer: string; statusFile: string }> })
        .plans;
      fs.mkdirSync(runDir, { recursive: true });
      // Status files arrive late, one after the other, the way panes finish.
      plans.forEach((plan, index) => {
        setTimeout(
          () => fs.writeFileSync(plan.statusFile, statuses[plan.reviewer]),
          50 + index * 50,
        );
      });
      return { ok: true };
    };
    world.config!.handlers.accept = call => {
      const plan = (call.input as { plan: { reviewer: string } }).plan;
      return plan.reviewer === 'architecture'
        ? { ok: false, error: 'architecture reviewer did not produce a valid report at /x.json' }
        : undefined;
    };
    const status = await runReviewFanOut(invocation(['--working-copy=worktree', '--jobs=3']));
    expect(status).toBe(1);
    expect(world.callsOf('panes')).toHaveLength(1);
    expect(world.callsOf('launch'), 'panes launch the reviewers, not the loop').toHaveLength(0);
    const workEnded = world
      .callsOf('session')
      .map(call => (call.input as { reviewers: string[] }).reviewers[0]);
    expect(new Set(workEnded)).toEqual(new Set(['security', 'architecture', 'idioms']));
    const output = printed.join('\n');
    expect(output).toContain('architecture reviewer did not produce a valid report');
    expect(output).toMatch(/idioms reviewer exited with status 7/);
    // The reviewer whose pane failed is not gated at all.
    const gated = world
      .callsOf('check')
      .map(call => (call.input as { plan: { reviewer: string } }).plan.reviewer);
    expect(gated).not.toContain('idioms');
  }, 20000);

  it('goes on to collect, archive and tear down after an interrupt, without merging', async () => {
    // was: parallel_review_phase_sigterm_returns_error_for_cleanup_path
    world.config!.handlers.launch = () => new Promise(() => undefined);
    const running = runReviewFanOut(invocation(['--working-copy=worktree', '--jobs=2']));
    await new Promise(resolve => setTimeout(resolve, 50));
    process.emit('SIGTERM');
    expect(await running).toBe(1);
    expect(world.ops()).not.toContain('merge');
    expect(world.ops()).not.toContain('complete');
    expect(world.ops()).toContain('teardown');
    const finish = world.callsOf('finish')[0].input as {
      phases: Record<string, string>;
      unexplainedReviewerFailure: boolean;
    };
    expect(finish.phases.reviewers).toBe('failed');
    expect(finish.unexplainedReviewerFailure).toBe(true);
    expect(printed.join('\n')).toContain('parallel reviewers interrupted by SIGTERM');
  });

  it('keeps the workspace of a reviewer whose commits could not be collected, and fails the run', async () => {
    const callerRepo = path.join(tmp, 'caller');
    initRepo(callerRepo);
    world.reset({ repoRoot: callerRepo, runDir, reviewers: ['security'] });
    world.config!.handlers.prepare = () => {
      const plan = scriptedPlan('security', runDir, path.join(tmp, 'destroyed-clone'));
      plan.workspace.taskBranch = 'ah-review-security-1';
      return { ok: true, plans: [plan] };
    };
    const status = await runReviewFanOut([
      ...invocation(['--working-copy=cow-overlay']).map(arg =>
        arg.startsWith('--repo-root=') ? `--repo-root=${callerRepo}` : arg,
      ),
    ]);
    expect(status).toBe(1);
    expect(world.callsOf('teardown')[0].flags).toContain('--keep');
    expect(
      (world.callsOf('finish')[0].input as { phases: Record<string, string> }).phases.collection,
    ).toBe('failed');
    expect(printed.join('\n')).toContain('reviewer work was not collected');
  });
});
