/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The review fan-out: `ah review changes|codebase`'s loop.
 *
 * `ah review` used to run this loop as ~8,900 lines of Rust beside this
 * module's sibling `review-isolation.ts`, and the two drifted: the Rust path
 * lost the branch-collection step this side had, and a reviewer's security fix
 * was destroyed as a result. M2 of
 * `milestones/2026-09-28-ah-review-as-an-ah-lib-workflow.milestones.org`
 * deleted the Rust loop body; this is the only one, and the decisions it shares
 * with the milestone review round (concurrency, collection, the manifest, the
 * archive) are made once, in `review-isolation.ts`.
 *
 * ## What this loop decides
 *
 * Everything that makes a review run what it is:
 *
 * 1. which shape the run takes — reviewers one at a time in the caller's
 *    checkout, or each in a workspace of its own (or, deliberately, several in
 *    one shared checkout) — and how many run at once ({@link ReviewFanOutPolicy});
 * 2. when a reviewer's report fails the schema gate, whether it is nudged
 *    again, up to a budget, and what an exhausted budget means;
 * 3. collecting every reviewer's commits into the caller's repository before
 *    anything can destroy them, and what a failed collection does to the run;
 * 4. who settles a conflict between two reviewers' fixes (`--loop`), and
 *    whether the coordinator branch then lands (`--merge-policy`);
 * 5. archiving reports out of workspaces about to be destroyed, and what is
 *    kept for a human (`--keep-workspaces`, a failed collection, a failed
 *    merge);
 * 6. the run's outcome — the conjunction of every reviewer's verdict and every
 *    phase this loop resolved, so a run whose reviewers all passed and whose
 *    merge did not cannot report success.
 *
 * ## What it composes
 *
 * The machinery is `ah review step <op>` (`review-steps.ts`): the private
 * recording daemon, credential projection, workspace preparation, prompt
 * rendering through ah-lib (so `.ah/ah-lib-overlay` prompts work exactly as
 * they always did), the launcher and its process groups, the report and
 * fix-artifact gates, the coordinator merge and its resolver, the teardown,
 * and the run's session rows and report. Each step does one thing and decides
 * nothing about the next.
 *
 * ## Overriding it
 *
 * A project replaces this loop by putting `loops/review-fan-out.mjs` in an
 * ah-lib overlay: the one the operator names with `--ah-lib-overlay`, or the
 * repository's own `.ah/ah-lib-overlay` once the operator has said to trust it
 * (`AH_REVIEW_TRUST_PROJECT_LOOP=1`) — a repository is untrusted input and its
 * loop runs on the host, so the dispatcher refuses one it was not told to run
 * (`crates/ah-cli/src/review/dispatch.rs`, "Whose code runs"). The dispatcher
 * names the loop it allowed with `--project-loop`, and {@link main} runs it
 * instead of this one, handing it this module so it can change only the part
 * it means to — e.g.
 *
 * ```js
 * export default (argv, loop) =>
 *   loop.runReviewFanOut(argv, {
 *     policy: { resolveExecution: (...a) => ({ ...loop.defaultReviewFanOutPolicy.resolveExecution(...a), concurrency: 1 }) },
 *   });
 * ```
 *
 * — or ignore it and drive `ah review step` itself. A prompt overlay can change
 * what reviewers are told; this is how a project changes how the fan-out
 * behaves (`ah-lib/tests/review-fan-out-override.test.ts`).
 */

import { spawnSync } from 'child_process';
import * as fs from 'fs';
import { pathToFileURL } from 'url';
import {
  archiveReviewReports,
  collectBranches,
  collectionFailureDetail,
  resolveReviewExecution,
  writeRunManifest,
  type ReviewExecution,
} from './review-isolation.js';
import {
  ReviewStepError,
  runStep,
  tryStep,
  type ReviewStepContext,
  type StepResult,
} from './review-steps.js';
import { quoteArg } from '@agent-harbor/workflow-sdk';

// ---------------------------------------------------------------------------
// The invocation
// ---------------------------------------------------------------------------

/** One `ah review changes|codebase` invocation, as the dispatcher handed it over. */
export interface ReviewInvocation {
  /** `changes` or `codebase`. */
  mode: string;
  /** The caller's repository root. */
  repoRoot: string;
  ahLibBase?: string;
  ahLibOverlay?: string;
  /** `--target=…`, `--path=…`. */
  subjectFlags: string[];
  /** Every other flag of the invocation, forwarded to each step. */
  commonFlags: string[];
  /** A project's own loop, when the router found one. */
  projectLoop?: string;
}

/** Flags that belong to the hand-off itself and are never forwarded to a step. */
const HAND_OFF_FLAGS = new Set(['repo-root', 'ah-lib-base', 'ah-lib-overlay', 'project-loop']);
const SUBJECT_FLAGS = new Set(['target', 'path']);

function flagName(arg: string): string | undefined {
  if (!arg.startsWith('--')) return undefined;
  const body = arg.slice(2);
  const eq = body.indexOf('=');
  return eq >= 0 ? body.slice(0, eq) : body;
}

function flagValue(arg: string): string | undefined {
  const eq = arg.indexOf('=');
  return eq >= 0 ? arg.slice(eq + 1) : undefined;
}

/**
 * Parse the dispatcher's argument vector
 * (`crates/ah-cli/src/review/dispatch.rs`, `engine_args`): the mode, the
 * hand-off flags, the subject flags and the invocation's own flags, every one
 * spelled `--name=value` or `--name`.
 */
export function parseReviewInvocation(argv: string[]): ReviewInvocation {
  const invocation: ReviewInvocation = {
    mode: '',
    repoRoot: process.cwd(),
    subjectFlags: [],
    commonFlags: [],
  };
  for (const arg of argv) {
    const name = flagName(arg);
    if (name === undefined) {
      if (!invocation.mode) {
        invocation.mode = arg;
        continue;
      }
      throw new Error(`unexpected argument to the review loop: ${arg}`);
    }
    const value = flagValue(arg);
    if (HAND_OFF_FLAGS.has(name)) {
      if (value === undefined) throw new Error(`--${name} needs a value`);
      if (name === 'repo-root') invocation.repoRoot = value;
      if (name === 'ah-lib-base') invocation.ahLibBase = value;
      if (name === 'ah-lib-overlay') invocation.ahLibOverlay = value;
      if (name === 'project-loop') invocation.projectLoop = value;
      continue;
    }
    if (SUBJECT_FLAGS.has(name)) {
      invocation.subjectFlags.push(arg);
      continue;
    }
    invocation.commonFlags.push(arg);
  }
  if (invocation.mode !== 'changes' && invocation.mode !== 'codebase') {
    throw new Error(
      `the review loop needs a mode (changes|codebase), got ${JSON.stringify(invocation.mode)}`,
    );
  }
  return invocation;
}

/** The value of `--name=…` among `flags`, or `undefined`. */
export function commonFlag(flags: string[], name: string): string | undefined {
  let found: string | undefined;
  for (const arg of flags) {
    if (flagName(arg) === name) found = flagValue(arg) ?? 'true';
  }
  return found;
}

/** Whether the bare flag `--name` is among `flags`. */
export function commonBool(flags: string[], name: string): boolean {
  return flags.some(arg => arg === `--${name}`);
}

/** `flags` with `--name` set to `value` (replacing any occurrence). */
export function withCommonFlag(flags: string[], name: string, value: string): string[] {
  return [...flags.filter(arg => flagName(arg) !== name), `--${name}=${value}`];
}

// ---------------------------------------------------------------------------
// Policy: the decisions a project is most likely to want to change
// ---------------------------------------------------------------------------

/** What `begin` reported about the agent's launcher. */
export interface LauncherFacts {
  subcommand: string;
  /** The launcher's default concurrency cap for isolated reviews, if any. */
  maxDefaultConcurrent: number | null;
}

/** The fan-out decisions, as functions a project loop can replace one at a time. */
export interface ReviewFanOutPolicy {
  /**
   * How many reviewers run at once and whether each gets its own workspace,
   * from `--working-copy`, `--jobs`, the reviewers and the launcher.
   */
  resolveExecution(
    invocation: ReviewInvocation,
    reviewers: string[],
    launcher: LauncherFacts,
  ): ReviewExecution;
  /** Schema-gate nudges one reviewer is worth (`specs/Long-Horizon-Task-Execution.md`). */
  nudgeBudget: number;
  /**
   * The `--loop` mode the coordinator merge settles reviewer conflicts with:
   * `rigid` stops and hands a conflict over, `smart`/`agentic` resolve it.
   */
  conflictLoopMode(invocation: ReviewInvocation): string;
  /**
   * Whether the run's workspaces are kept for a human after the run, given
   * what went wrong. A workspace whose commits were not collected is kept by
   * the teardown regardless — this decides only what is kept on purpose.
   */
  keepWorkspaces(invocation: ReviewInvocation, failures: KeepReasons): boolean;
}

/** What the run knows when it decides whether to keep its workspaces. */
export interface KeepReasons {
  collectionFailed: boolean;
  mergeFailed: boolean;
  postCompletionFailed: boolean;
}

/** The schema gate's nudge budget (`REVIEWER_NUDGE_BUDGET`): an initial check and three retries. */
export const REVIEWER_NUDGE_BUDGET = 3;

/** `ah review`'s own decisions, as they have always been. */
export const defaultReviewFanOutPolicy: ReviewFanOutPolicy = {
  resolveExecution(invocation, reviewers, launcher) {
    const jobsFlag = commonFlag(invocation.commonFlags, 'jobs');
    const jobs = jobsFlag === undefined ? undefined : Number(jobsFlag);
    return resolveReviewExecution(
      commonFlag(invocation.commonFlags, 'working-copy') ?? 'in-place',
      reviewers.length,
      jobs,
      launcher.maxDefaultConcurrent,
    );
  },
  nudgeBudget: REVIEWER_NUDGE_BUDGET,
  conflictLoopMode(invocation) {
    return commonFlag(invocation.commonFlags, 'loop') ?? 'smart';
  },
  keepWorkspaces(invocation, failures) {
    // When the merge hit a conflict (or any merge failure) the reviewer
    // branches and worktrees are what a hand resolution needs; a failed
    // collection leaves a workspace holding the only copy of a fix; a failed
    // completion step leaves work a human has to land.
    return (
      commonBool(invocation.commonFlags, 'keep-workspaces') ||
      failures.collectionFailed ||
      failures.mergeFailed ||
      failures.postCompletionFailed
    );
  },
};

// ---------------------------------------------------------------------------
// The run record the loop keeps: phases and retry counts
// ---------------------------------------------------------------------------

/** Every phase a review run passes through, in order (`ReviewPhase` on the Rust side). */
export const REVIEW_PHASES = [
  'reviewers',
  'collection',
  'merge',
  'post-completion',
  'archive',
] as const;
export type ReviewPhaseName = (typeof REVIEW_PHASES)[number];
type PhaseState = 'pending' | 'succeeded' | 'failed';

/**
 * Where each phase stands. A phase starts pending and the run is not finished
 * while any phase is — so a phase this loop forgot to resolve leaves the run
 * open rather than terminal by omission. The teardown's own phase
 * (`disposition`) is resolved by `finish` from what the teardown did.
 */
export class PhaseLedger {
  private readonly states = new Map<ReviewPhaseName, PhaseState>(
    REVIEW_PHASES.map(phase => [phase, 'pending']),
  );

  resolve(phase: ReviewPhaseName, failed: boolean): void {
    this.states.set(phase, failed ? 'failed' : 'succeeded');
  }

  state(phase: ReviewPhaseName): PhaseState {
    return this.states.get(phase) ?? 'pending';
  }

  toJSON(): Record<string, PhaseState> {
    return Object.fromEntries(this.states);
  }
}

/** One reviewer's spend against the schema gate's budget. */
export interface AttemptRecord {
  child: string;
  /** Reads-and-validates, including the first. */
  attempts: number;
  /** Nudges delivered or attempted — a nudge that failed to arrive is still budget spent. */
  nudgesSent: number;
  budget: number;
}

/**
 * What each reviewer's schema gate has spent, for the report and `show`.
 *
 * One entry per reviewer, REPLACED when a reviewer is gated again rather than
 * summed: a re-entered gate must report what it last spent, not the sum of two
 * runs that never both happened. Written before each nudge is awaited, so a
 * gate that died delivering a nudge still reports the budget it spent.
 */
export class AttemptLedger {
  private readonly entries: AttemptRecord[] = [];

  record(child: string, attempts: number, nudgesSent: number, budget: number): void {
    const entry = { child, attempts, nudgesSent, budget };
    const existing = this.entries.findIndex(known => known.child === child);
    if (existing >= 0) this.entries[existing] = entry;
    else this.entries.push(entry);
  }

  snapshot(): AttemptRecord[] {
    return this.entries.map(entry => ({ ...entry }));
  }
}

// ---------------------------------------------------------------------------
// Plans, as `prepare` hands them over
// ---------------------------------------------------------------------------

/** One reviewer's plan (`ParallelReviewerRun`): carried in memory, passed back on stdin. */
export interface ReviewerPlan {
  reviewer: string;
  workspace: {
    execPath: string;
    cleanupToken: string | null;
    workingCopy: string;
    provider: string;
    taskBranch: string | null;
    baseCommit: string | null;
  };
  promptFile: string;
  archivedPromptFile: string;
  outputFile: string;
  archivedOutputFile: string;
  remotePatchFile: string | null;
  statusFile: string;
  credentialProjection: string | null;
  [key: string]: unknown;
}

/** The run manifest for `plans` (credential projections deliberately omitted). */
export function manifestEntries(plans: ReviewerPlan[], loopMode: string) {
  return plans.map(plan => ({
    reviewer: plan.reviewer,
    workspace: plan.workspace.execPath,
    cleanupToken: plan.workspace.cleanupToken ?? null,
    workingCopy: plan.workspace.workingCopy ?? null,
    provider: plan.workspace.provider ?? null,
    taskBranch: plan.workspace.taskBranch ?? null,
    baseCommit: plan.workspace.baseCommit ?? null,
    promptFile: plan.promptFile,
    promptArchiveFile: plan.archivedPromptFile,
    reportFile: plan.outputFile,
    reportArchiveFile: plan.archivedOutputFile,
    remotePatchFile: plan.remotePatchFile ?? null,
    statusFile: plan.statusFile,
    loopMode,
  }));
}

// ---------------------------------------------------------------------------
// One reviewer
// ---------------------------------------------------------------------------

/** How a reviewer's run ended, from the loop's point of view. */
type ReviewerResult = { ok: true } | { ok: false; error: string };

/** The steps a run composes, bound to its invocation. */
export interface RunSteps {
  run(op: string, flags?: string[], input?: unknown): Promise<StepResult>;
  try(op: string, flags?: string[], input?: unknown): Promise<StepResult>;
}

function stepsFor(context: ReviewStepContext): RunSteps {
  return {
    run: (op, flags = [], input) => runStep(context, op, flags, input),
    try: (op, flags = [], input) => tryStep(context, op, flags, input),
  };
}

function errorText(err: unknown): string {
  return err instanceof Error ? err.message : String(err);
}

/**
 * The schema gate for one reviewer: read and judge its report, and nudge it
 * with the validation errors until it produces one that passes or the budget
 * is spent.
 *
 * The decision is this loop's; the check (`check`) and the nudge (`nudge`) are
 * steps. Returns the validation error the budget ran out on, or nothing.
 */
export async function runSchemaGate(
  steps: RunSteps,
  plan: ReviewerPlan,
  budget: number,
  ledger: AttemptLedger,
): Promise<string | undefined> {
  let nudgesSent = 0;
  let lastError = '';
  for (let attempt = 0; attempt <= budget; attempt++) {
    ledger.record(plan.reviewer, attempt + 1, nudgesSent, budget);
    const check = await steps.run('check', [], { plan });
    if (check.valid === true) return undefined;
    lastError = String(check.error ?? 'the report failed validation');
    if (attempt === budget) break;
    // Counted before the delivery is awaited: a nudge that was attempted and
    // failed to arrive is still budget spent.
    nudgesSent += 1;
    ledger.record(plan.reviewer, attempt + 1, nudgesSent, budget);
    try {
      await steps.run('nudge', [], { plan, attempt: nudgesSent, errors: lastError });
    } catch (err) {
      throw new Error(
        `failed to deliver schema-validation nudge to reviewer session (attempt ${attempt + 1}): ` +
          errorText(err),
      );
    }
  }
  ledger.record(plan.reviewer, budget + 1, nudgesSent, budget);
  return lastError;
}

/** Everything one reviewer's handling needs from the run. */
interface ReviewerRunContext {
  steps: RunSteps;
  policy: ReviewFanOutPolicy;
  ledger: AttemptLedger;
  /** `direct` (the caller's checkout, sequential) or `prepared`. */
  shape: 'direct' | 'prepared';
}

/**
 * Gate and accept a reviewer whose agent has exited: the schema gate, then the
 * final gate on its report and fix artifacts.
 */
async function gateAndAccept(
  ctx: ReviewerRunContext,
  plan: ReviewerPlan,
  skipGate: boolean,
): Promise<ReviewerResult> {
  if (!skipGate) {
    const exhausted = await runSchemaGate(ctx.steps, plan, ctx.policy.nudgeBudget, ctx.ledger);
    if (exhausted !== undefined) {
      const where = ctx.shape === 'prepared' ? ` at ${plan.outputFile}` : '';
      return {
        ok: false,
        error:
          `${plan.reviewer} reviewer exhausted nudge budget (${ctx.policy.nudgeBudget} retries) ` +
          `without producing a valid report${where}: ${exhausted}`,
      };
    }
  }
  const accepted = await ctx.steps.try('accept', [`--shape=${ctx.shape}`], { plan });
  if (!accepted.ok) return { ok: false, error: String(accepted.error) };
  if (accepted.passing !== true) {
    return {
      ok: false,
      error:
        `${plan.reviewer} reviewer failed: ${Number(accepted.blockingIssues ?? 0)} blocking ` +
        `issue(s), report ${plan.outputFile}`,
    };
  }
  return { ok: true };
}

/** Launch one reviewer, then gate and accept it. */
async function runOneReviewer(
  ctx: ReviewerRunContext,
  plan: ReviewerPlan,
  console_: 'inherit' | 'log-file',
): Promise<ReviewerResult> {
  try {
    const launch = await ctx.steps.try('launch', [`--console=${console_}`], { plan });
    if (!launch.ok) return { ok: false, error: String(launch.error) };
    let skipGate = false;
    if (launch.success !== true) {
      // A remote reviewer whose session an operator stopped may still have
      // handed back a report; it is validated, never nudged.
      const stoppedWithReport =
        ctx.shape === 'prepared' &&
        launch.sessionTerminated === true &&
        launch.reportExists === true;
      if (!stoppedWithReport) {
        return {
          ok: false,
          error: `${plan.reviewer} reviewer exited with status ${String(launch.displayCode)}`,
        };
      }
      console.warn(
        `warning: ${plan.reviewer}'s remote launcher exited ${String(launch.displayCode)} after ` +
          `its session was stopped; validating the collected report without nudging`,
      );
      skipGate = true;
    }
    if (launch.sessionTerminated === true) skipGate = true;
    return await gateAndAccept(ctx, plan, skipGate);
  } catch (err) {
    return { ok: false, error: errorText(err) };
  }
}

// ---------------------------------------------------------------------------
// Interrupts
// ---------------------------------------------------------------------------

/** The reviewer phase was interrupted (SIGINT, SIGTERM, SIGHUP). */
export class ReviewInterrupted extends Error {
  constructor(readonly signal: string) {
    super(`parallel reviewers interrupted by ${signal}`);
    this.name = 'ReviewInterrupted';
  }
}

/**
 * Listen for the terminal's interrupt and termination signals while `work`
 * runs, so the loop survives them and goes on to collect, archive and tear
 * down what its reviewers left. The steps running reviewers receive the same
 * signal and stop their reviewers' process groups themselves.
 *
 * With `raceInterrupt`, an interrupt ends the phase at once with
 * {@link ReviewInterrupted}, which is what the concurrent shapes do; without
 * it the phase is left to finish (each reviewer's launch reports its own
 * interruption), which is what the sequential shapes do.
 */
async function withInterrupts<T>(raceInterrupt: boolean, work: () => Promise<T>): Promise<T> {
  let onSignal: ((signal: NodeJS.Signals) => void) | undefined;
  const interrupted = new Promise<never>((_resolve, reject) => {
    onSignal = (signal: NodeJS.Signals) => reject(new ReviewInterrupted(signal));
  });
  // Never left unhandled when no interrupt comes.
  interrupted.catch(() => undefined);
  // One listener per signal, each naming its own: the name is what the run's
  // error reports, and a listener must not depend on being told it.
  const listeners = (['SIGINT', 'SIGTERM', 'SIGHUP'] as NodeJS.Signals[]).map(
    signal => [signal, () => onSignal?.(signal)] as const,
  );
  for (const [signal, listener] of listeners) process.on(signal, listener);
  try {
    return raceInterrupt ? await Promise.race([work(), interrupted]) : await work();
  } finally {
    for (const [signal, listener] of listeners) process.off(signal, listener);
  }
}

// ---------------------------------------------------------------------------
// The run
// ---------------------------------------------------------------------------

/** What `begin` established. */
interface BegunRun {
  runId: string;
  runDir: string;
  repoRoot: string;
  reviewers: string[];
  scopeLabel: string;
  summary: string;
  launcher: LauncherFacts;
  usesMultiplexer: boolean;
  slow: { thresholdMs: number; pollMs: number };
}

/** Options a project loop passes to {@link runReviewFanOut}. */
export interface ReviewFanOutOptions {
  /** Replace any of the fan-out decisions. */
  policy?: Partial<ReviewFanOutPolicy>;
}

/** State the run accumulates and every phase reads. */
interface RunState {
  invocation: ReviewInvocation;
  begun: BegunRun;
  policy: ReviewFanOutPolicy;
  steps: RunSteps;
  ledger: AttemptLedger;
  execution: ReviewExecution;
  dryRun: boolean;
}

/**
 * Run one review, returning the exit status: 0 when every reviewer passed and
 * every phase the run owns succeeded, 1 otherwise.
 */
export async function runReviewFanOut(
  argv: string[],
  options: ReviewFanOutOptions = {},
): Promise<number> {
  const invocation = parseReviewInvocation(argv);
  const policy: ReviewFanOutPolicy = { ...defaultReviewFanOutPolicy, ...(options.policy ?? {}) };
  const context: ReviewStepContext = {
    mode: invocation.mode,
    subjectFlags: invocation.subjectFlags,
    commonFlags: invocation.commonFlags,
    ahLibBase: invocation.ahLibBase,
    ahLibOverlay: invocation.ahLibOverlay,
  };
  const baseSteps = stepsFor(context);
  const dryRun = commonBool(invocation.commonFlags, 'dry-run');

  let begin: StepResult;
  try {
    begin = await baseSteps.run('begin');
  } catch (err) {
    console.error(`Error: ${errorText(err)}`);
    return 1;
  }
  if (begin.empty === true) {
    console.log('No changes to review.');
    return 0;
  }
  const begun = begin as unknown as BegunRun;
  const runFlags = [`--run-dir=${begun.runDir}`];
  const steps: RunSteps = {
    run: (op, flags = [], input) => baseSteps.run(op, [...runFlags, ...flags], input),
    try: (op, flags = [], input) => baseSteps.try(op, [...runFlags, ...flags], input),
  };
  const execution = policy.resolveExecution(invocation, begun.reviewers, begun.launcher);
  const state: RunState = {
    invocation,
    begun,
    policy,
    steps,
    ledger: new AttemptLedger(),
    execution,
    dryRun,
  };
  const startedAt = Date.now();

  let daemonPid: number | undefined;
  let finished = false;
  let failure: string | undefined;
  try {
    const start = await steps.run('start', [`--active-reviewers=${execution.concurrency}`], {
      reviewers: begun.reviewers,
      scopeLabel: begun.scopeLabel,
      summary: begun.summary,
    });
    if (typeof start.daemonPid === 'number') daemonPid = start.daemonPid;
    if (dryRun) {
      // The plan a dry run prints is the plan this run would take: the shape
      // is this loop's decision, handed to the step rather than re-derived.
      await steps.run(
        'dry-run',
        [`--active-reviewers=${execution.concurrency}`, `--shape=${planShape(execution)}`],
        { reviewers: begun.reviewers },
      );
    } else if (planShape(execution) === 'prepared') {
      const outcome = await runPrepared(state);
      finished = outcome.finished;
      failure = outcome.failure;
    } else {
      failure = await runDirect(state);
    }
  } catch (err) {
    failure = errorText(err);
  }

  // The private recording daemon goes last of the run's own resources: every
  // reviewer recorded into it. A teardown that fails turns a success into a
  // failure and is added to a failure, never hidden by it.
  if (daemonPid !== undefined) {
    const stopped = await steps.try('daemon-stop', [`--daemon-pid=${daemonPid}`]);
    if (!stopped.ok) {
      failure =
        failure === undefined
          ? `review completed but private recording-daemon cleanup failed: ${stopped.error}`
          : `${failure}: private recording-daemon cleanup also failed: ${stopped.error}`;
    }
  }

  // A run that never reached its own reporting step — an in-place run, or one
  // that failed during setup — is settled here, so a detached caller waiting
  // on `session.finished` is never left waiting forever.
  if (!finished && !dryRun) {
    await steps.try('settle', [`--elapsed-ms=${Date.now() - startedAt}`], {
      failed: failure !== undefined,
      reviewers: begun.reviewers,
      attempts: state.ledger.snapshot(),
    });
  }

  if (failure !== undefined) {
    console.error(`Error: ${failure}`);
    return 1;
  }
  return 0;
}

/**
 * How a run's reviewers are laid out: `direct` — one at a time in the caller's
 * own checkout, nothing prepared — or `prepared`, each in a workspace of its own
 * (or several deliberately sharing the checkout), with a manifest, collection,
 * merge and teardown. The execution decides it; every step that cares is told.
 */
export function planShape(execution: ReviewExecution): 'direct' | 'prepared' {
  return execution.concurrency > 1 || execution.isolated ? 'prepared' : 'direct';
}

/**
 * `ah review`'s default shape: reviewers one at a time in the caller's own
 * checkout, each seeing the previous one's fixes. Nothing is prepared, so
 * nothing is collected, merged or torn down; each reviewer's session row
 * reaches its outcome as its work ends.
 */
async function runDirect(state: RunState): Promise<string | undefined> {
  const { steps, begun, policy, ledger } = state;
  const prepared = await steps.run('prepare', ['--shape=direct'], { reviewers: begun.reviewers });
  const plans = prepared.plans as ReviewerPlan[];
  try {
    return await withInterrupts(false, async () => {
      for (const [index, plan] of plans.entries()) {
        const result = await runOneReviewer(
          { steps, policy, ledger, shape: 'direct' },
          plan,
          'inherit',
        );
        await steps.try('session', [], {
          event: 'finished',
          reviewers: [plan.reviewer],
          outcome: result.ok ? 'succeeded' : 'failed',
        });
        if (!result.ok) {
          // A reviewer that never ran because an earlier one failed is
          // `cancelled` — true, and terminal — rather than left `running`.
          const skipped = plans.slice(index + 1).map(next => next.reviewer);
          if (skipped.length > 0) {
            await steps.try('session', [], {
              event: 'finished',
              reviewers: skipped,
              outcome: 'cancelled',
            });
          }
          return result.error;
        }
      }
      console.log('All review agents completed with pass verdicts.');
      return undefined;
    });
  } finally {
    await releaseProjections(steps, plans);
  }
}

async function releaseProjections(steps: RunSteps, plans: ReviewerPlan[]): Promise<void> {
  const projections = plans
    .map(plan => plan.credentialProjection)
    .filter((root): root is string => typeof root === 'string' && root.length > 0);
  if (projections.length === 0) return;
  const released = await steps.try('release', [], { projections });
  if (!released.ok) {
    console.warn(`warning: could not release reviewer credential projections: ${released.error}`);
  }
}

/** Run `work` while publishing `session.slow` once the threshold has passed. */
async function withSlowDetector<T>(state: RunState, work: () => Promise<T>): Promise<T> {
  const { thresholdMs, pollMs } = state.begun.slow;
  const started = Date.now();
  let busy = false;
  const timer = setInterval(
    () => {
      const elapsed = Date.now() - started;
      if (busy || elapsed < thresholdMs) return;
      busy = true;
      void state.steps.try('slow', [`--elapsed-ms=${elapsed}`]).finally(() => {
        busy = false;
      });
    },
    Math.max(100, pollMs),
  );
  timer.unref();
  try {
    return await work();
  } finally {
    clearInterval(timer);
  }
}

function sleep(ms: number): Promise<void> {
  return new Promise(resolve => setTimeout(resolve, ms));
}

function readStatusCode(file: string): number | 'unreadable' | undefined {
  if (!fs.existsSync(file)) return undefined;
  try {
    const parsed = Number.parseInt(fs.readFileSync(file, 'utf8').trim(), 10);
    return Number.isNaN(parsed) ? 1 : parsed;
  } catch {
    return 'unreadable';
  }
}

/**
 * The reviewer phase of a prepared run, in whichever layout the execution
 * calls for. Returns the phase's error, if it failed.
 */
async function reviewerPhase(state: RunState, plans: ReviewerPlan[]): Promise<string | undefined> {
  const { steps, policy, ledger, execution, begun } = state;
  const ctx: ReviewerRunContext = { steps, policy, ledger, shape: 'prepared' };
  const workEnded = (reviewer: string) =>
    steps.try('session', [], { event: 'work-ended', reviewers: [reviewer] });

  if (execution.concurrency <= 1) {
    // One at a time, streaming to the terminal. The first failure stops the
    // phase: the remaining reviewers never start, and are settled as such.
    for (const plan of plans) {
      const result = await runOneReviewer(ctx, plan, 'inherit');
      await workEnded(plan.reviewer);
      if (!result.ok) return result.error;
    }
    return undefined;
  }

  const failures: string[] = [];
  const chunks: ReviewerPlan[][] = [];
  for (let i = 0; i < plans.length; i += execution.concurrency) {
    chunks.push(plans.slice(i, i + execution.concurrency));
  }

  if (!begun.usesMultiplexer) {
    // Several at once as direct children, each with its own log beside its
    // status file: several on one stdout interleave into an unreadable
    // transcript, and a supervising agent wants the run's own output short.
    // Every reviewer in a chunk is awaited even if an earlier one failed.
    for (const chunk of chunks) {
      await Promise.all(
        chunk.map(async plan => {
          console.log(`  ${plan.reviewer} -> ${plan.statusFile.replace(/\.status$/, '.log')}`);
          const result = await runOneReviewer(ctx, plan, 'log-file');
          await workEnded(plan.reviewer);
          if (!result.ok) failures.push(`${plan.reviewer}: ${result.error}`);
        }),
      );
    }
    return failures.length > 0 ? failures.join('\n') : undefined;
  }

  // Multiplexer panes, one window per chunk. A pane writes its reviewer's
  // status file when the agent exits; the schema gate then runs here, with any
  // nudge relaunched in this terminal.
  for (const chunk of chunks) {
    const panes = await steps.try('panes', [], { plans: chunk, repoRoot: begun.repoRoot });
    if (!panes.ok) {
      failures.push(String(panes.error));
      continue;
    }
    const pending = new Set(chunk.map(plan => plan.reviewer));
    while (pending.size > 0) {
      for (const plan of chunk) {
        if (!pending.has(plan.reviewer)) continue;
        const status = readStatusCode(plan.statusFile);
        if (status === undefined) continue;
        pending.delete(plan.reviewer);
        await workEnded(plan.reviewer);
        if (status === 'unreadable') {
          failures.push(
            `${plan.reviewer} reviewer status could not be read from ${plan.statusFile}`,
          );
          continue;
        }
        if (status !== 0) {
          failures.push(
            `${plan.reviewer} reviewer exited with status ${status} (workspace ` +
              `${plan.workspace.execPath}, status ${plan.statusFile})`,
          );
          continue;
        }
        let result: ReviewerResult;
        try {
          result = await gateAndAccept(ctx, plan, false);
        } catch (err) {
          result = {
            ok: false,
            error: `${plan.reviewer} reviewer gate driver failed: ${errorText(err)}`,
          };
        }
        if (!result.ok) failures.push(result.error);
      }
      if (pending.size > 0) await sleep(2000);
    }
  }
  return failures.length > 0 ? failures.join('\n') : undefined;
}

function gitHead(repo: string): string | undefined {
  const head = spawnSync('git', ['-C', repo, 'rev-parse', 'HEAD'], { encoding: 'utf8' });
  if (head.status !== 0) return undefined;
  const value = (head.stdout ?? '').trim();
  return value ? value : undefined;
}

/**
 * A run whose reviewers each have a prepared workspace (or that deliberately
 * share the caller's checkout several at a time): plans, a manifest, the
 * reviewer phase, collection, the coordinator merge and completion policy,
 * the archive, the teardown and the run's terminal state — in that order,
 * because each one's inputs are the previous one's outputs and the teardown
 * destroys what every earlier phase reads.
 */
async function runPrepared(state: RunState): Promise<{ finished: boolean; failure?: string }> {
  const { steps, begun, policy, ledger, invocation, execution } = state;
  let plans: ReviewerPlan[];
  try {
    // This process owns the workspaces: a session-owned clone lives as long
    // as its owner does, and the step that prepares it exits at once.
    const prepared = await steps.run(
      'prepare',
      ['--shape=prepared', `--owner-pid=${process.pid}`],
      {
        reviewers: begun.reviewers,
      },
    );
    plans = prepared.plans as ReviewerPlan[];
  } catch (err) {
    // `prepare` released whatever it had prepared before failing: no reviewer
    // has run in it.
    return { finished: false, failure: errorText(err) };
  }
  const reviewStarted = Date.now();
  const loopMode = policy.conflictLoopMode(invocation);
  const phases = new PhaseLedger();
  const announce = () =>
    steps.try('progress', [], { phases: phases.toJSON(), attempts: ledger.snapshot() });

  // Setup: the manifest `ah review merge` / `cleanup` read, and the run
  // directory claimed for this process before the first reviewer starts.
  let runError: string | undefined;
  try {
    writeRunManifest(begun.runDir, manifestEntries(plans, loopMode));
    await steps.run('setup', [`--owner-pid=${process.pid}`], { plans });
  } catch (err) {
    runError = errorText(err);
  }
  const startHead = gitHead(begun.repoRoot);
  await announce();

  let interrupted = false;
  if (runError === undefined) {
    try {
      runError = await withSlowDetector(state, () =>
        withInterrupts(execution.concurrency > 1, () => reviewerPhase(state, plans)),
      );
    } catch (err) {
      interrupted = err instanceof ReviewInterrupted;
      runError = errorText(err);
    }
  }
  phases.resolve('reviewers', runError !== undefined);
  await announce();

  // Collection FIRST, before the merge (which needs the branches) and before
  // any teardown (which would destroy the only copy). It runs even when the
  // reviewer phase failed or was interrupted: commits made before the failure
  // are exactly the work a user wants after diagnosing it.
  const collection = collectBranches(
    begun.repoRoot,
    plans.map(plan => ({
      reviewer: plan.reviewer,
      execPath: plan.workspace.execPath,
      taskBranch: plan.workspace.taskBranch,
    })),
  );
  phases.resolve('collection', collection.failures.length > 0);
  await announce();
  for (const lost of collection.failures) {
    // The path is the only thing that makes the commits recoverable by hand,
    // and it stops being valid the moment the workspace is released.
    console.error(
      `could not collect ${lost.reviewer}'s branch from ${lost.execPath}: ${lost.detail}`,
    );
  }

  // The coordinator merge, settling a conflict between reviewers by the run's
  // `--loop` mode. It runs even when a reviewer failed — a sibling's fix is
  // still worth landing — but not after an interrupt.
  let merge: StepResult;
  if (interrupted) {
    merge = { ok: true, outcome: { kind: 'nothingToMerge' } };
  } else {
    merge = await tryMerge(state, plans, loopMode);
  }
  const outcome = merge.ok
    ? (merge.outcome as { kind: string; resolutions?: string[] })
    : undefined;
  const mergeFailed = !merge.ok || outcome?.kind === 'conflict';

  let postCompletionError: string | undefined;
  if (runError === undefined) {
    const completed = await steps.try('complete', [], {
      repoRoot: begun.repoRoot,
      merge: merge.ok ? merge.outcome : null,
      mergeError: merge.ok ? null : merge.error,
      originalHead: merge.ok ? (merge.originalHead ?? null) : null,
      startHead: startHead ?? null,
    });
    if (!completed.ok) postCompletionError = String(completed.error);
  }
  phases.resolve('merge', mergeFailed);
  phases.resolve('post-completion', postCompletionError !== undefined);
  await announce();

  const keep = policy.keepWorkspaces(invocation, {
    collectionFailed: collection.failures.length > 0,
    mergeFailed,
    postCompletionFailed: postCompletionError !== undefined,
  });

  // Every verdict, and every reviewer's own words, out of its workspace
  // BEFORE the teardown destroys it.
  const harvested = await steps.try('harvest', [], { plans });
  const verdicts = (harvested.ok ? harvested.verdicts : []) as Array<{
    id: string;
    outcome: string;
    narrative: string | null;
  }>;
  const failedVerdicts = verdicts.filter(verdict => verdict.outcome === 'failed').length;
  const cancelledVerdicts = verdicts.filter(verdict => verdict.outcome === 'cancelled').length;
  // The reviewer phase failing for a reason no verdict carries — a nudge that
  // could not be delivered, a multiplexer that would not open, an interrupt —
  // earns the phase a step of its own in the run's outcome.
  const unexplainedReviewerFailure =
    runError !== undefined && failedVerdicts === 0 && cancelledVerdicts === 0;
  const loopResolution =
    outcome?.kind === 'success' && (outcome.resolutions?.length ?? 0) > 0
      ? outcome.resolutions!.join('; ')
      : undefined;

  let archiveError: string | undefined;
  try {
    archiveReviewReports(
      plans.map(plan => ({
        outputFile: plan.outputFile,
        archivedOutputFile: plan.archivedOutputFile,
        execPath: plan.workspace.execPath,
        taskBranch: plan.workspace.taskBranch,
        baseCommit: plan.workspace.baseCommit,
      })),
    );
  } catch (err) {
    archiveError = errorText(err);
  }
  phases.resolve('archive', archiveError !== undefined);
  await announce();

  // The run's own teardown. Nothing can relaunch a reviewer after this, so
  // their credential projections go too.
  const teardown = await steps.try('teardown', keep ? ['--keep'] : [], {
    plans,
    repoRoot: begun.repoRoot,
  });
  await releaseProjections(steps, plans);

  const workspaces = Object.fromEntries(
    plans.map(plan => [plan.reviewer, plan.workspace.execPath]),
  );
  await steps.try(
    'finish',
    [...(keep ? ['--keep'] : []), `--elapsed-ms=${Date.now() - reviewStarted}`],
    {
      reviewers: plans.map(plan => plan.reviewer),
      workspaces,
      verdicts,
      phases: phases.toJSON(),
      unexplainedReviewerFailure,
      childrenReleased: teardown.ok || keep,
      attempts: ledger.snapshot(),
      loopResolution: loopResolution ?? null,
    },
  );

  // The run's error: the first of these that happened, the rest as warnings.
  // A failed collection comes before the merge because it is the CAUSE of the
  // merge's `fatal: bad revision`, and the one an operator acts on while the
  // workspace still exists.
  const errors: string[] = [];
  if (runError !== undefined) errors.push(runError);
  const lostWork = collectionFailureDetail(collection);
  if (lostWork) errors.push(`reviewer work was not collected into ${begun.repoRoot}: ${lostWork}`);
  if (!merge.ok) {
    errors.push(`coordinator merge into ah-review/<run-id> failed: ${merge.error}`);
  } else if (typeof merge.failureMessage === 'string') {
    errors.push(merge.failureMessage);
  }
  if (archiveError !== undefined) errors.push(archiveError);
  if (postCompletionError !== undefined) errors.push(postCompletionError);
  if (!teardown.ok) errors.push(String(teardown.error));
  for (const secondary of errors.slice(1)) console.warn(`warning: ${secondary}`);
  if (errors.length > 0) return { finished: true, failure: errors[0] };
  console.log('All prepared review agents completed with pass verdicts.');
  return { finished: true };
}

/** The coordinator merge, with the conflict loop mode the policy chose. */
async function tryMerge(
  state: RunState,
  plans: ReviewerPlan[],
  loopMode: string,
): Promise<StepResult> {
  const { invocation, begun, steps } = state;
  if (loopMode === (commonFlag(invocation.commonFlags, 'loop') ?? 'smart')) {
    return steps.try('merge', [], { plans, repoRoot: begun.repoRoot });
  }
  // A policy that settles conflicts differently from what the operator typed
  // runs the merge step with its own `--loop`; clap refuses a repeated flag,
  // so the invocation's is replaced rather than appended to.
  const context: ReviewStepContext = {
    mode: invocation.mode,
    subjectFlags: invocation.subjectFlags,
    commonFlags: withCommonFlag(invocation.commonFlags, 'loop', loopMode),
    ahLibBase: invocation.ahLibBase,
    ahLibOverlay: invocation.ahLibOverlay,
  };
  return tryStep(context, 'merge', [`--run-dir=${begun.runDir}`], {
    plans,
    repoRoot: begun.repoRoot,
  });
}

// ---------------------------------------------------------------------------
// Which loop runs: the shipped one, or the project's
// ---------------------------------------------------------------------------

/** The shipped loop script, as the workflow engine resolves it. */
export const SHIPPED_REVIEW_LOOP_SCRIPT = 'ah-lib/dist/loops/review-fan-out.js';

/**
 * The single argument the router hands the loop: the whole invocation, as
 * base64url-encoded JSON.
 *
 * The engine splits a directive line on whitespace and honours only `\"` and
 * `\\` inside quotes (`split_command_line` in `crates/ah-cli/src/exec_cmd.rs`),
 * so an argument carrying a line break — a multi-line `--focus`, say — would
 * end the directive early, and whatever followed the break would reach the
 * engine as a line of its own: text, or a directive. Encoding the invocation
 * makes the directive one token with nothing in it to split, so every argument
 * arrives byte for byte.
 */
export const INVOCATION_FLAG = '--invocation=';

/** `argv` as the router's one-token hand-off ({@link INVOCATION_FLAG}). */
export function encodeInvocation(argv: string[]): string {
  return `${INVOCATION_FLAG}${Buffer.from(JSON.stringify(argv), 'utf8').toString('base64url')}`;
}

/**
 * The invocation the router handed over, or `argv` itself when it is not a
 * router hand-off (a test, or a project loop calling {@link main} directly).
 */
export function decodeInvocation(argv: string[]): string[] {
  if (argv.length !== 1 || !argv[0].startsWith(INVOCATION_FLAG)) return argv;
  let decoded: unknown;
  try {
    decoded = JSON.parse(
      Buffer.from(argv[0].slice(INVOCATION_FLAG.length), 'base64url').toString('utf8'),
    );
  } catch (err) {
    throw new Error(`the review router handed over an unreadable invocation: ${errorText(err)}`);
  }
  if (!Array.isArray(decoded) || !decoded.every(arg => typeof arg === 'string')) {
    throw new Error('the review router handed over an invocation that is not a list of arguments');
  }
  return decoded as string[];
}

/**
 * The directive the `review` workflow router prints: hand the terminal to the
 * review loop (`@exec-script`, so nothing a reviewer prints is read as a
 * directive), with the invocation encoded so no argument can split the line.
 *
 * Which loop runs is not decided here. The dispatcher
 * (`crates/ah-cli/src/review/dispatch.rs`, `project_review_loop`) decides
 * whether a project's own loop may run — a question of trusting code, which
 * cannot be delegated to code — and names it with `--project-loop`, which
 * travels inside the invocation to {@link main}.
 */
export function reviewRouterDirective(argv: string[]): string {
  return `@exec-script ${SHIPPED_REVIEW_LOOP_SCRIPT} ${encodeInvocation(argv)}`;
}

/**
 * The building blocks a project loop is handed: the default loop, its policy,
 * and the pieces it is made of, so a project changes the part it means to and
 * reuses the rest.
 */
export const reviewLoopLibrary = {
  runReviewFanOut,
  defaultReviewFanOutPolicy,
  parseReviewInvocation,
  commonFlag,
  commonBool,
  withCommonFlag,
  runSchemaGate,
  manifestEntries,
  planShape,
  resolveReviewExecution,
  collectBranches,
  archiveReviewReports,
  writeRunManifest,
  runStep,
  tryStep,
  REVIEWER_NUDGE_BUDGET,
};

/** What a project loop's default export is called with. */
export type ProjectReviewLoop = (
  argv: string[],
  loop: typeof reviewLoopLibrary,
) => Promise<number> | number;

/**
 * Run the review: the project's own loop when the dispatcher allowed one
 * (`--project-loop`), this one otherwise. Returns the exit status.
 */
export async function main(handedOver: string[]): Promise<number> {
  const argv = decodeInvocation(handedOver);
  const projectArg = argv.find(arg => flagName(arg) === 'project-loop');
  if (projectArg) {
    const project = flagValue(projectArg) ?? '';
    const rest = argv.filter(arg => arg !== projectArg);
    const loaded = (await import(pathToFileURL(project).href)) as {
      default?: ProjectReviewLoop;
      run?: ProjectReviewLoop;
    };
    const run = loaded.default ?? loaded.run;
    if (typeof run !== 'function') {
      throw new Error(
        `the project review loop ${project} must export a default function ` +
          '`(argv, loop) => exitStatus`',
      );
    }
    console.log(`Review loop: ${project} (project override)`);
    const status = await run(rest, reviewLoopLibrary);
    return typeof status === 'number' ? status : 0;
  }
  return runReviewFanOut(argv);
}

/**
 * Whether this file is the script node was asked to run, rather than a module
 * a test or a project loop imported. ah-lib compiles to CommonJS, so the test
 * is the CommonJS one; under an ES-module loader (vitest) neither `require` nor
 * `module` names this file and the answer is no.
 */
function invokedAsScript(): boolean {
  try {
    return (
      typeof require !== 'undefined' && typeof module !== 'undefined' && require.main === module
    );
  } catch {
    return false;
  }
}

if (invokedAsScript()) {
  main(process.argv.slice(2)).then(
    status => process.exit(status),
    err => {
      if (err instanceof ReviewStepError) console.error(`Error: ${err.message}`);
      else console.error('Error in review fan-out loop:', errorText(err));
      process.exit(1);
    },
  );
}
