/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The decisions `ah review`'s loop makes, held to what they were when the loop
 * was Rust — and what it asks of the SDK now that its reviewers are daemon
 * sessions.
 *
 * M2 of `milestones/2026-09-28-ah-review-as-an-ah-lib-workflow.milestones.org`
 * moved the reviewer-driving loop out of Rust into
 * `ah-lib/loops/review-fan-out.ts`, and made it an SDK consumer: every reviewer
 * is a session the daemon launches (`launchReviewerSession`, shared with the
 * milestone review round). The Rust unit tests that pinned the loop's decisions
 * moved with it, and are here — each one naming the Rust test it replaces, so
 * the coverage can be audited across the move:
 *
 * - how `--working-copy` and `--jobs` resolve into a concurrency
 *   (`default_review_execution_runs_in_place_sequentially` and its four
 *   siblings, `jobs_zero_is_rejected`);
 * - the schema gate's nudge loop and its accounting
 *   (`reviewer_gate_*`, `test_a_nudge_attempted_and_not_delivered_is_still_budget_spent`,
 *   the ledger half of `test_attempt_counts_and_the_remaining_budget_are_carried_on_the_run_record`);
 * - the run manifest (`parallel_manifest_records_cleanup_and_archive_paths`,
 *   the manifest half of `test_the_resolved_loop_mode_is_recorded_in_the_manifest_and_report`);
 * - the report archive (`archive_review_reports_*`);
 * - the concurrent phase's failures (`parallel_reviewer_wait_collects_invalid_report_and_other_failures`);
 * - an interrupted concurrent phase (`parallel_review_phase_sigterm_returns_error_for_cleanup_path`).
 *
 * The daemon is scripted (`review-sdk-double.ts`); git, where an assertion is
 * about git, is real. What the daemon does is pinned on the Rust side and, end
 * to end, by `tests/e2e-tests/review-conformance`.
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
  planShape,
  reviewerBranch,
  runReviewFanOut,
  runSchemaGate,
  useHandedOverOverlay,
  type ReviewerPlan,
} from '../loops/review-fan-out.js';
import {
  archiveReviewReports,
  resolveReviewExecution,
  writeRunManifest,
} from '../loops/review-isolation.js';
import { ahCalls, fakeAh, world } from './review-sdk-double.js';

// Hoisted above the imports by vitest, so the loop launches scripted sessions.
vi.mock('@agent-harbor/sdk', () => import('./review-sdk-double.js'));

const AH_LIB_DIR = path.resolve(__dirname, '..');

let tmp: string;
let repo: string;
let runDir: string;
let ahLog: string;
let printed: string[];
const savedEnv: Record<string, string | undefined> = {};

function setEnv(name: string, value: string | undefined): void {
  if (!(name in savedEnv)) savedEnv[name] = process.env[name];
  if (value === undefined) Reflect.deleteProperty(process.env, name);
  else process.env[name] = value;
}

beforeEach(() => {
  tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'review-fan-out-'));
  repo = path.join(tmp, 'repo');
  runDir = path.join(tmp, 'run', 'scripted-run');
  fs.mkdirSync(runDir, { recursive: true });
  initRepo(repo);
  world.reset({ repoRoot: repo, runDir });
  ahLog = path.join(tmp, 'ah-calls.jsonl');
  setEnv('AH_BIN', fakeAh(tmp, ahLog, mergeAnswer()));
  setEnv('AH_LIB_DIR', AH_LIB_DIR);
  setEnv('AH_LIB_OVERLAY_DIR', undefined);
  setEnv('AH_SESSION_ID', undefined);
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
  for (const [name, value] of Object.entries(savedEnv)) {
    if (value === undefined) Reflect.deleteProperty(process.env, name);
    else process.env[name] = value;
  }
  for (const name of Object.keys(savedEnv)) Reflect.deleteProperty(savedEnv, name);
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
  fs.writeFileSync(path.join(dir, '.gitignore'), 'target/\n');
  git(dir, ['add', '.']);
  git(dir, ['commit', '-qm', 'base']);
  return git(dir, ['rev-parse', 'HEAD']);
}

function modeBits(file: string): number {
  return fs.statSync(file).mode & 0o777;
}

/** What the scripted `ah review merge --json` answers. */
function mergeAnswer(answer: Record<string, unknown> = {}): Record<string, unknown> {
  return { ok: true, outcome: { kind: 'success', resolutions: [] }, ...answer };
}

/** Re-script the `ah review merge` answer. */
function scriptMerge(answer: Record<string, unknown>): void {
  setEnv('AH_BIN', fakeAh(tmp, ahLog, mergeAnswer(answer)));
}

/** The run plan the dispatcher writes, for `reviewers`. */
function writePlan(
  reviewers: string[],
  overrides: Record<string, unknown> = {},
): { planFile: string; eventsFile: string } {
  const eventsFile = path.join(tmp, 'events.jsonl');
  const plan = {
    runId: 'scripted-run',
    runDir,
    repoRoot: repo,
    reviewers,
    subject: {
      kind: 'codebase',
      summary: 'Codebase review over all tracked files',
      fileList: ['tracked.txt'],
      diff: null,
    },
    agent: 'claude',
    launcher: { subcommand: 'claude', maxDefaultConcurrent: null },
    launchDisplay: Object.fromEntries(
      reviewers.map(reviewer => [reviewer, `ah claude --non-interactive --account a-${reviewer}`]),
    ),
    remoteSandbox: false,
    usesMultiplexer: false,
    promptDir: path.join(runDir, 'prompts'),
    reviewerSessions: Object.fromEntries(
      reviewers.map(reviewer => [reviewer, `scripted-run.${reviewer}`]),
    ),
    eventsFile,
    ...overrides,
  };
  const planFile = path.join(tmp, 'plan.json');
  fs.writeFileSync(planFile, JSON.stringify(plan));
  return { planFile, eventsFile };
}

/** The invocation the dispatcher hands the loop. */
function invocation(planFile: string, extra: string[] = []): string[] {
  return [
    'codebase',
    `--repo-root=${repo}`,
    `--run-plan=${planFile}`,
    '--agent=claude',
    '--merge-policy=manual',
    '--push-policy=never',
    '--loop=smart',
    ...extra,
  ];
}

/** Every event the loop told the dispatcher, in order. */
function events(file: string): Array<Record<string, unknown>> {
  if (!fs.existsSync(file)) return [];
  return fs
    .readFileSync(file, 'utf8')
    .split('\n')
    .filter(line => line.trim())
    .map(line => JSON.parse(line) as Record<string, unknown>);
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
  /** A check answering from a script, and a nudge that is recorded. */
  function gate(checks: Array<string | true>, nudgeFails = false) {
    const nudges: Array<{ attempt: number; errors: string }> = [];
    let checked = 0;
    return {
      nudges,
      checked: () => checked,
      check: () => {
        const answer = checks[checked++];
        if (answer === undefined) throw new Error('the gate checked more often than scripted');
        return answer === true
          ? ({ valid: true } as const)
          : ({ valid: false, error: answer } as const);
      },
      nudge: async (attempt: number, errors: string) => {
        nudges.push({ attempt, errors });
        if (nudgeFails) throw new Error('the reviewer session is gone');
      },
    };
  }

  it('passes immediately when the first report is valid', async () => {
    // was: reviewer_gate_passes_immediately_when_first_output_is_valid
    const scripted = gate([true]);
    const ledger = new AttemptLedger();
    expect(
      await runSchemaGate(
        'security',
        REVIEWER_NUDGE_BUDGET,
        ledger,
        scripted.check,
        scripted.nudge,
      ),
    ).toBeUndefined();
    expect(scripted.nudges).toHaveLength(0);
    expect(ledger.snapshot()).toEqual([
      { child: 'security', attempts: 1, nudgesSent: 0, budget: REVIEWER_NUDGE_BUDGET },
    ]);
  });

  it('nudges with the validation errors until the reviewer produces a valid report', async () => {
    // was: reviewer_gate_nudges_until_reviewer_produces_valid_output
    const scripted = gate(['missing verdict', 'blocking_issues is not an array', true]);
    const ledger = new AttemptLedger();
    expect(
      await runSchemaGate(
        'security',
        REVIEWER_NUDGE_BUDGET,
        ledger,
        scripted.check,
        scripted.nudge,
      ),
    ).toBeUndefined();
    expect(scripted.nudges).toEqual([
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
    const scripted = gate([halluc, true]);
    expect(
      await runSchemaGate(
        'security',
        REVIEWER_NUDGE_BUDGET,
        new AttemptLedger(),
        scripted.check,
        scripted.nudge,
      ),
    ).toBeUndefined();
    expect(scripted.nudges).toHaveLength(1);
    expect(scripted.nudges[0].errors).toContain(missing);
    expect(scripted.nudges[0].errors).toContain("not present in the workspace's actual git diff");
  });

  it('reports an infrastructure failure once the budget is spent', async () => {
    // was: reviewer_gate_marks_infrastructure_failure_after_three_failed_retries
    const scripted = gate(['bad 1', 'bad 2', 'bad 3', 'bad 4']);
    const ledger = new AttemptLedger();
    expect(
      await runSchemaGate(
        'security',
        REVIEWER_NUDGE_BUDGET,
        ledger,
        scripted.check,
        scripted.nudge,
      ),
    ).toBe('bad 4');
    expect(scripted.checked()).toBe(REVIEWER_NUDGE_BUDGET + 1);
    expect(scripted.nudges).toHaveLength(REVIEWER_NUDGE_BUDGET);
    expect(ledger.snapshot()[0]).toMatchObject({
      attempts: REVIEWER_NUDGE_BUDGET + 1,
      nudgesSent: REVIEWER_NUDGE_BUDGET,
    });
  });

  it('counts a nudge that could not be delivered as budget spent', async () => {
    // was: test_a_nudge_attempted_and_not_delivered_is_still_budget_spent
    const scripted = gate(['bad report'], true);
    const ledger = new AttemptLedger();
    await expect(
      runSchemaGate('security', REVIEWER_NUDGE_BUDGET, ledger, scripted.check, scripted.nudge),
    ).rejects.toThrow(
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
  it('records every path cleanup and merge read, the session, the verdict and the loop mode', () => {
    // was: parallel_manifest_records_cleanup_and_archive_paths, and the
    // manifest half of the loop-mode test
    const plan: ReviewerPlan = {
      reviewer: 'security',
      prompt: 'p',
      promptFile: path.join(runDir, 'prompts', 'security.prompt.md'),
      reportPath: 'target/ah-review/scripted-run/ah-review-security.json',
      archivedOutputFile: path.join(runDir, 'reports', 'ah-review-security.json'),
      remotePatchPath: 'target/ah-review/scripted-run/ah-review-security.patch',
      statusFile: path.join(runDir, 'ah-review-security.status'),
      consoleLog: path.join(runDir, 'ah-review-security.log'),
      baseCommit: 'abc123',
      verdict: 'succeeded',
      session: {
        reviewer: 'security',
        sessionId: 'session-7',
        execPath: '/ws/security',
        workingCopy: 'worktree',
        provider: 'git',
        taskBranch: 'ah-review-security-1234',
        baseCommit: 'abc123',
        cleanupToken: 'token-security',
      },
    };
    const unlaunched: ReviewerPlan = { ...plan, reviewer: 'idioms', session: undefined };
    const manifestPath = writeRunManifest(runDir, manifestEntries([plan, unlaunched], 'rigid'));
    const text = fs.readFileSync(manifestPath, 'utf8');
    const entries = JSON.parse(text) as Array<Record<string, unknown>>;
    expect(entries, 'a reviewer that never got a tree has nothing to clean up').toHaveLength(1);
    expect(entries[0]).toEqual({
      reviewer: 'security',
      sessionId: 'session-7',
      workspace: '/ws/security',
      cleanupToken: 'token-security',
      workingCopy: 'worktree',
      provider: 'git',
      taskBranch: 'ah-review-security-1234',
      baseCommit: 'abc123',
      promptFile: plan.promptFile,
      promptArchiveFile: plan.promptFile,
      reportFile: '/ws/security/target/ah-review/scripted-run/ah-review-security.json',
      reportArchiveFile: plan.archivedOutputFile,
      remotePatchFile: '/ws/security/target/ah-review/scripted-run/ah-review-security.patch',
      statusFile: plan.statusFile,
      verdict: 'succeeded',
      loopMode: 'rigid',
    });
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
// The loop, end to end against a scripted daemon
// ---------------------------------------------------------------------------

describe('the review loop', () => {
  it('settles a run whose execution cannot be resolved with the reason', async () => {
    const { planFile, eventsFile } = writePlan(['security']);
    const status = await runReviewFanOut(invocation(planFile), {
      policy: {
        resolveExecution: () => {
          throw new Error('no launch slot for claude');
        },
      },
    });
    expect(status).toBe(1);
    expect(world.launches()).toHaveLength(0);
    expect(events(eventsFile).at(-1)).toMatchObject({
      event: 'settled',
      failed: true,
      failure: 'no launch slot for claude',
    });
  });

  it('runs the default shape one reviewer at a time in the checkout, and cancels the rest on a failure', async () => {
    const reviewers = ['security', 'architecture', 'idioms'];
    const { planFile, eventsFile } = writePlan(reviewers);
    world.scripts.security = { report: 'fail' };
    const status = await runReviewFanOut(invocation(planFile, ['--working-copy=in-place']));
    expect(status).toBe(1);
    expect(world.launches()).toHaveLength(1);
    // In the caller's own checkout: the spawn names no workspace, so the
    // daemon starts it in the task's.
    expect(world.launches()[0].request.workspace).toBeUndefined();
    expect(world.launches()[0].execPath).toBe(repo);
    const reviewerEvents = events(eventsFile).filter(event => event.event === 'reviewer');
    expect(
      reviewerEvents
        .filter(event => event.state === 'finished')
        .map(event => [event.reviewer, event.outcome]),
    ).toEqual([
      ['security', 'failed'],
      ['architecture', 'cancelled'],
      ['idioms', 'cancelled'],
    ]);
    // Nothing was prepared, so nothing is collected, merged or torn down; the
    // run is settled rather than finished.
    expect(ahCalls(ahLog).some(call => call[0] === 'review')).toBe(false);
    expect(events(eventsFile).at(-1)).toMatchObject({ event: 'settled', failed: true });
    expect(printed.join('\n')).toContain('security reviewer failed: 1 blocking issue(s)');
  });

  it("launches each reviewer as the operator's agent, in its own slot, under its own row", async () => {
    const { planFile } = writePlan(['security'], {
      agent: { agent: 'codex', model: 'o5' },
    });
    expect(await runReviewFanOut(invocation(planFile, ['--working-copy=in-place']))).toBe(0);
    const request = world.launches()[0].request;
    expect(request).toMatchObject({
      role: 'reviewer',
      agent: { agent: 'codex', model: 'o5' },
      launchSlot: 'security',
      parentSessionIds: ['scripted-run.security'],
      metadata: { reviewer: 'security', reviewRun: 'scripted-run' },
    });
    // The prompt is the Shared Review Harness, told where to write.
    expect(String(request.prompt)).toContain(path.join(runDir, 'ah-review-security.json'));
  });

  it('prints the plan a dry run would take, in the shape the loop decided, launching and recording nothing', async () => {
    // The plan a dry run prints is the plan the run would take, so its shape
    // comes from the loop's (overridable) execution. The shapes differ in where
    // a prompt is archived: the direct shape writes it to the operator's
    // `--prompt-dir`, a prepared run to the run directory.
    const promptDir = path.join(tmp, 'operator-prompts');
    const preparedPrompts = path.join(runDir, 'prompts');
    const { planFile, eventsFile } = writePlan(['security', 'architecture'], { promptDir });

    // 1. In place, one at a time: direct.
    await runReviewFanOut(invocation(planFile, ['--working-copy=in-place', '--dry-run']));
    const inPlace = printed.join('\n');
    expect(inPlace).toContain('--- Dry Run ---');
    expect(inPlace).toContain('with concurrency 1');
    expect(inPlace).toContain('security: ah claude --non-interactive --account a-security');
    expect(inPlace).toContain(`prompt: ${path.join(promptDir, 'security.prompt.md')}`);
    expect(inPlace).not.toContain('workspace: provisioned by the daemon');
    expect(inPlace).not.toContain('shared-checkout');

    // 2. In place with `--jobs=2`: several reviewers deliberately sharing the
    //    caller's checkout — prepared, but with no workspace of their own.
    printed.length = 0;
    await runReviewFanOut(
      invocation(planFile, ['--working-copy=in-place', '--jobs=2', '--dry-run']),
    );
    const shared = printed.join('\n');
    expect(shared).toContain('with concurrency 2');
    expect(shared).toContain('reviewers share one checkout');
    expect(shared).toContain('deliberate shared-checkout mode');
    expect(shared).toContain(`prompt: ${path.join(preparedPrompts, 'security.prompt.md')}`);
    expect(shared).toContain(`report: ${path.join(runDir, 'ah-review-security.json')}`);
    expect(shared).not.toContain('workspace: provisioned by the daemon');

    // 3. A worktree each: prepared, isolated.
    printed.length = 0;
    await runReviewFanOut(invocation(planFile, ['--working-copy=worktree', '--dry-run']));
    const worktree = printed.join('\n');
    expect(worktree).toContain(
      `security workspace: provisioned by the daemon when its session starts (--working-copy worktree) on ${reviewerBranch('scripted-run', 'security')}`,
    );
    expect(worktree).toContain(`prompt: ${path.join(preparedPrompts, 'security.prompt.md')}`);
    expect(worktree).toContain(
      `report: ${path.join('target', 'ah-review', 'scripted-run', 'ah-review-security.json')}`,
    );
    expect(worktree).not.toContain('shared-checkout');

    expect(
      [
        resolveReviewExecution('in-place', 2),
        resolveReviewExecution('in-place', 2, 2),
        resolveReviewExecution('worktree', 2),
      ].map(planShape),
    ).toEqual(['direct', 'prepared', 'prepared']);
    // A dry run launches, prepares and records nothing.
    expect(world.spawns).toHaveLength(0);
    expect(world.sdkCalls).toEqual([]);
    expect(ahCalls(ahLog)).toEqual([]);
    expect(events(eventsFile)).toEqual([]);
    expect(fs.existsSync(path.join(runDir, 'parallel-reviewers.json'))).toBe(false);
  });

  it('runs every phase of a prepared run in order, and tells the dispatcher it finished', async () => {
    const { planFile, eventsFile } = writePlan(['security', 'architecture']);
    world.scripts.security = { commit: true };
    world.scripts.architecture = { commit: true };
    const status = await runReviewFanOut(invocation(planFile, ['--working-copy=worktree']));
    expect(status).toBe(0);
    // Each reviewer in a workspace the daemon provisioned, on its own branch.
    for (const launch of world.launches()) {
      expect(launch.request.workspace).toEqual({
        workingCopy: 'worktree',
        branch: reviewerBranch('scripted-run', launch.reviewer),
      });
      expect(launch.execPath).not.toBe(repo);
    }
    // Collected before the merge, merged before the teardown.
    for (const reviewer of ['security', 'architecture']) {
      expect(
        git(repo, ['log', '-1', '--format=%s', reviewerBranch('scripted-run', reviewer)]),
      ).toBe(`review(${reviewer}): fix`);
    }
    const calls = ahCalls(ahLog).filter(call => call[0] === 'review');
    expect(calls.map(call => call[1])).toEqual(['merge', 'cleanup']);
    expect(calls[0]).toEqual(
      expect.arrayContaining([
        '--json',
        '--loop=smart',
        '--merge-policy=manual',
        '--push-policy=never',
      ]),
    );
    const manifest = JSON.parse(
      fs.readFileSync(path.join(runDir, 'parallel-reviewers.json'), 'utf8'),
    ) as Array<{ verdict: string; reviewer: string }>;
    expect(manifest.map(entry => entry.verdict)).toEqual(['succeeded', 'succeeded']);
    // Archived out of the workspaces before they went.
    for (const reviewer of ['security', 'architecture']) {
      expect(fs.existsSync(path.join(runDir, 'reports', `ah-review-${reviewer}.json`))).toBe(true);
    }
    const finished = events(eventsFile).find(event => event.event === 'finished')!;
    expect(finished.phases).toEqual({
      reviewers: 'succeeded',
      collection: 'succeeded',
      merge: 'succeeded',
      'post-completion': 'succeeded',
      archive: 'succeeded',
    });
    expect(finished.childrenReleased).toBe(true);
    expect(finished.keep).toBe(false);
    // A prepared run is finished, never merely settled.
    expect(events(eventsFile).some(event => event.event === 'settled')).toBe(false);
    expect((finished.verdicts as Array<{ outcome: string }>).map(v => v.outcome)).toEqual([
      'succeeded',
      'succeeded',
    ]);
    expect(printed.join('\n')).toContain(
      'All prepared review agents completed with pass verdicts.',
    );
  });

  it('judges a reviewer by its blocking issues, not by a summary that says it passed', async () => {
    // was: the verdict half of `review_conflict_side` (and
    // `review_worker_verdicts`): a report whose `verdict` and prose say pass
    // but which lists a blocking issue is a FAILED reviewer — in the run's
    // outcome, and in the manifest the coordinator merge hands its conflict
    // resolver each side's verdict from.
    const { planFile, eventsFile } = writePlan(['security', 'architecture']);
    world.scripts.security = { report: 'pass-with-blocking', commit: true };
    world.scripts.architecture = { commit: true };
    const status = await runReviewFanOut(invocation(planFile, ['--working-copy=worktree']));
    expect(status).toBe(1);
    expect(printed.join('\n')).toContain('security reviewer failed: 1 blocking issue(s)');
    // The merge still ran — a sibling's fix is worth landing — and read the
    // verdicts from the manifest the loop wrote for it.
    expect(
      ahCalls(ahLog)
        .filter(call => call[0] === 'review')
        .map(call => call[1]),
    ).toEqual(['merge', 'cleanup']);
    const manifest = JSON.parse(
      fs.readFileSync(path.join(runDir, 'parallel-reviewers.json'), 'utf8'),
    ) as Array<{ reviewer: string; verdict: string }>;
    expect(Object.fromEntries(manifest.map(entry => [entry.reviewer, entry.verdict]))).toEqual({
      security: 'failed',
      architecture: 'succeeded',
    });
    const finished = events(eventsFile).find(event => event.event === 'finished')!;
    expect(finished.verdicts).toEqual([
      // Its own words are kept as its narrative; they do not decide its outcome.
      { id: 'security', outcome: 'failed', narrative: 'scripted pass: all good, ship it' },
      { id: 'architecture', outcome: 'succeeded', narrative: 'scripted pass' },
    ]);
    // A failure the verdicts explain.
    expect(finished.unexplainedReviewerFailure).toBe(false);
    expect((finished.phases as Record<string, string>).reviewers).toBe('failed');
  });

  it('nudges a reviewer whose report fails the gate in the same tree, and accepts its correction', async () => {
    const { planFile, eventsFile } = writePlan(['security']);
    world.scripts.security = { report: 'invalid', nudgedReport: 'pass' };
    expect(await runReviewFanOut(invocation(planFile, ['--working-copy=worktree']))).toBe(0);
    expect(world.spawns).toHaveLength(2);
    const [first, nudge] = world.spawns;
    expect(nudge.request.continuesFrom).toBe(first.id);
    expect(nudge.request.workspace).toEqual({ sameAs: first.id });
    expect(nudge.execPath).toBe(first.execPath);
    expect(String(nudge.request.prompt)).toContain('# SYSTEM FOLLOW-UP (attempt #1)');
    // The manifest names the session actually running in the tree: while the
    // follow-up ran (what a cleanup after a crash would read, and must stop
    // before releasing the tree) and at the end.
    const sessionOf = (text: string | null | undefined) =>
      (JSON.parse(text ?? '[]') as Array<{ reviewer?: string; sessionId?: string }>).find(
        entry => entry.reviewer === 'security',
      )?.sessionId;
    expect(sessionOf(world.manifestDuringFollowUp[nudge.id])).toBe(nudge.id);
    expect(
      sessionOf(fs.readFileSync(path.join(world.runDir, 'parallel-reviewers.json'), 'utf8')),
    ).toBe(nudge.id);
    const attempts = events(eventsFile)
      .filter(event => event.event === 'finished')
      .flatMap(event => event.attempts as unknown[]);
    expect(attempts).toEqual([
      { child: 'security', attempts: 2, nudgesSent: 1, budget: REVIEWER_NUDGE_BUDGET },
    ]);
  });

  it('fails a run whose merge conflicted, keeps its workspaces, and says so', async () => {
    const { planFile, eventsFile } = writePlan(['security', 'architecture']);
    scriptMerge({
      outcome: { kind: 'conflict', branch: 'ah-review/scripted-run', conflicts: ['tracked.txt'] },
      failureMessage:
        'coordinator merge into ah-review/scripted-run stopped on conflict (1 file(s)).',
    });
    const status = await runReviewFanOut(
      invocation(planFile, ['--working-copy=worktree', '--loop=rigid']),
    );
    expect(status).toBe(1);
    const calls = ahCalls(ahLog).filter(call => call[0] === 'review');
    expect(
      calls.map(call => call[1]),
      'kept for a human: no teardown',
    ).toEqual(['merge']);
    expect(calls[0]).toContain('--loop=rigid');
    const finished = events(eventsFile).find(event => event.event === 'finished')!;
    expect(finished.keep).toBe(true);
    expect((finished.phases as Record<string, string>).merge).toBe('failed');
    expect(printed.join('\n')).toContain('stopped on conflict');
  });

  it('gates every reviewer of a concurrent phase and collects every failure', async () => {
    // was: parallel_reviewer_wait_collects_invalid_report_and_other_failures
    const { planFile, eventsFile } = writePlan(['security', 'architecture', 'idioms']);
    world.scripts.architecture = { report: 'invalid', nudgedReport: 'invalid' };
    world.scripts.idioms = { status: 'failed', report: 'none' };
    const status = await runReviewFanOut(
      invocation(planFile, ['--working-copy=worktree', '--jobs=3']),
    );
    expect(status).toBe(1);
    expect(world.peak).toBe(3);
    // Every reviewer's work ended, the failures included.
    expect(
      new Set(
        events(eventsFile)
          .filter(event => event.event === 'reviewer' && event.state === 'work-ended')
          .map(event => event.reviewer),
      ),
    ).toEqual(new Set(['security', 'architecture', 'idioms']));
    const output = printed.join('\n');
    expect(output).toContain('architecture reviewer exhausted nudge budget');
    expect(output).toMatch(/idioms reviewer exited with status failed/);
    // The reviewer whose session failed is not gated at all: never nudged,
    // and absent from the gate's ledger — while the one with a bad report was
    // nudged its whole budget.
    const followUps = (reviewer: string) =>
      world.spawns.filter(spawn => spawn.reviewer === reviewer && spawn.request.continuesFrom);
    expect(followUps('idioms')).toHaveLength(0);
    expect(followUps('security')).toHaveLength(0);
    expect(followUps('architecture')).toHaveLength(REVIEWER_NUDGE_BUDGET);
    const finished = events(eventsFile).find(event => event.event === 'finished')!;
    const gated = (finished.attempts as Array<{ child: string }>).map(entry => entry.child);
    expect(gated).not.toContain('idioms');
    expect(new Set(gated)).toEqual(new Set(['security', 'architecture']));
    expect(
      Object.fromEntries(
        (finished.verdicts as Array<{ id: string; outcome: string }>).map(v => [v.id, v.outcome]),
      ),
    ).toEqual({ security: 'succeeded', architecture: 'failed', idioms: 'failed' });
    // Each reviewer's console went to its log, not the terminal.
    expect(output).toContain(`security -> ${path.join(runDir, 'ah-review-security.log')}`);
  });

  it('lays a watched concurrent phase out in panes, one per reviewer session', async () => {
    const { planFile } = writePlan(['security', 'architecture'], { usesMultiplexer: true });
    expect(
      await runReviewFanOut(
        invocation(planFile, ['--working-copy=worktree', '--multiplexer=tmux']),
      ),
    ).toBe(0);
    const watched = ahCalls(ahLog).filter(call => call[0] === 'session' && call[1] === 'watch');
    expect(watched).toHaveLength(2);
    for (const call of watched) {
      expect(call).toContain('--multiplexer=tmux');
      expect(call).toContain('--title=ah-review-scripted-run');
    }
    expect(
      ahCalls(ahLog).some(call => call[0] === 'session' && call[1] === 'logs'),
      'a reviewer in a pane is not also followed into a log',
    ).toBe(false);
  });

  it('goes on to collect, archive and tear down after an interrupt, without merging', async () => {
    // was: parallel_review_phase_sigterm_returns_error_for_cleanup_path
    const { planFile, eventsFile } = writePlan(['security', 'architecture']);
    world.scripts.security = { hang: true };
    world.scripts.architecture = { hang: true };
    const running = runReviewFanOut(invocation(planFile, ['--working-copy=worktree', '--jobs=2']));
    for (let i = 0; i < 100 && world.launches().length < 2; i++) {
      await new Promise(resolve => setTimeout(resolve, 20));
    }
    await new Promise(resolve => setTimeout(resolve, 100));
    process.emit('SIGTERM');
    expect(await running).toBe(1);
    expect(world.cancelled.sort()).toEqual(
      world
        .launches()
        .map(launch => launch.id)
        .sort(),
    );
    const calls = ahCalls(ahLog).filter(call => call[0] === 'review');
    expect(calls.map(call => call[1])).toEqual(['cleanup']);
    const finished = events(eventsFile).find(event => event.event === 'finished')!;
    expect((finished.phases as Record<string, string>).reviewers).toBe('failed');
    // Stopped before they reported, the reviewers never reached a verdict: they
    // are `cancelled`, which is what explains the reviewer phase's failure.
    expect((finished.verdicts as Array<{ outcome: string }>).map(v => v.outcome)).toEqual([
      'cancelled',
      'cancelled',
    ]);
    // ... so the reviewer phase's failure is EXPLAINED, and earns no run step
    // of its own (`ReviewProgress::run_steps` in `crates/ah-cli/src/review/record.rs`).
    // This is what the Rust loop reported for an interrupt: its
    // `review_worker_verdicts` read a reviewer with no status file as
    // `Cancelled`. (The steps double this test once ran against harvested every
    // reviewer as `succeeded`, which is why it once asserted `true`.)
    expect(finished.unexplainedReviewerFailure).toBe(false);
    expect(fs.existsSync(path.join(runDir, 'ah-review-security.status'))).toBe(false);
    expect(fs.existsSync(path.join(runDir, 'ah-review-architecture.status'))).toBe(false);
    expect(printed.join('\n')).toContain('parallel reviewers interrupted by SIGTERM');
  });

  it('keeps the workspace of a reviewer whose commits could not be collected, and fails the run', async () => {
    const { planFile, eventsFile } = writePlan(['security']);
    world.scripts.security = { commit: true, destroy: true };
    const status = await runReviewFanOut(invocation(planFile, ['--working-copy=cow-overlay']));
    expect(status).toBe(1);
    expect(
      ahCalls(ahLog)
        .filter(call => call[0] === 'review')
        .map(call => call[1]),
      "nothing is torn down while a reviewer's work may be in it",
    ).toEqual(['merge']);
    const finished = events(eventsFile).find(event => event.event === 'finished')!;
    expect((finished.phases as Record<string, string>).collection).toBe('failed');
    expect(printed.join('\n')).toContain('reviewer work was not collected');
  });
});

describe('the overlay ah review hands over', () => {
  it('is where the prompts come from, by its absolute path only, and nothing else is', () => {
    const saved = process.env.AH_LIB_OVERLAY_DIR;
    const named = path.join(os.tmpdir(), 'named-overlay');
    try {
      delete process.env.AH_LIB_OVERLAY_DIR;
      useHandedOverOverlay(['codebase', `--ah-lib-overlay=${named}`]);
      expect(process.env.AH_LIB_OVERLAY_DIR).toBe(named);

      // A relative one would name a directory in the checkout under review.
      delete process.env.AH_LIB_OVERLAY_DIR;
      useHandedOverOverlay(['codebase', '--ah-lib-overlay=.ah/ah-lib-overlay']);
      expect(process.env.AH_LIB_OVERLAY_DIR).toBeUndefined();

      // With none handed over, one this process inherited is not used.
      process.env.AH_LIB_OVERLAY_DIR = path.join(os.tmpdir(), 'inherited-overlay');
      useHandedOverOverlay(['codebase']);
      expect(process.env.AH_LIB_OVERLAY_DIR).toBeUndefined();

      // A later call with an argument vector a project loop built keeps what
      // the first one decided.
      process.env.AH_LIB_OVERLAY_DIR = named;
      useHandedOverOverlay(['codebase'], false);
      expect(process.env.AH_LIB_OVERLAY_DIR).toBe(named);
    } finally {
      if (saved === undefined) delete process.env.AH_LIB_OVERLAY_DIR;
      else process.env.AH_LIB_OVERLAY_DIR = saved;
    }
  });
});
