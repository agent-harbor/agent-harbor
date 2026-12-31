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
 * made this the only loop body, and made it an SDK CONSUMER like every other
 * ah-lib loop: `ah review` runs as a workflow task on the daemon
 * (`crates/ah-cli/src/review/dispatch.rs`, `ExecArgs::for_workflow`), and every
 * reviewer is a session the daemon launches through the orchestration SDK —
 * the same launcher, recorder and workspace provisioning `ah implement`'s
 * milestone reviewers get, through the same functions in `review-isolation.ts`.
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
 * | concern                               | where                                             |
 * |---------------------------------------|---------------------------------------------------|
 * | launch a reviewer, provision its tree | `sdk.spawnSession` (`launchReviewerSession`)      |
 * | wait for it, stop it                  | `waitForSession`, `sdk.cancelSession`             |
 * | nudge it in the same tree             | `sdk.spawnSession` `continuesFrom` + `sameAs`     |
 * | what it is told                       | `review-prompts.ts` (the Shared Review Harness)   |
 * | the schema and fix-artifact gates     | `review-gates.ts`                                 |
 * | concurrency, collection, manifest     | `review-isolation.ts`                             |
 * | the coordinator merge and its resolver| `ah review merge --json`                          |
 * | the teardown                          | `ah review cleanup`                               |
 * | watching reviewers in panes           | `ah session watch`                                |
 * | the run's session rows and report     | the dispatcher, from {@link RunEvents}            |
 *
 * The run's identity (its session, its reviewers' rows, its report and its
 * `session.finished`) is the dispatcher's: it registered the run before handing
 * it over and it settles it when this loop exits, from the events this loop
 * appends to a file only the two of them can reach. The loop never writes a
 * session row itself and never launches a process that is an agent.
 *
 * ## Overriding it
 *
 * A project replaces this loop by putting `loops/review-fan-out.mjs` in an
 * ah-lib overlay the operator chose: one named with `--ah-lib-overlay` runs,
 * and one their own configuration names runs once they have said to trust it
 * (`AH_REVIEW_TRUST_PROJECT_LOOP=1`). The repository under review never
 * chooses: its own `.ah/ah-lib-overlay` is used only when named with
 * `--ah-lib-overlay` (`crates/ah-cli/src/review/dispatch.rs`, "Whose code
 * runs"). The dispatcher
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
 * A prompt overlay can change what reviewers are told; this is how a project
 * changes how the fan-out behaves (`ah-lib/tests/review-fan-out-override.test.ts`).
 */

import { spawn, spawnSync, type ChildProcess } from 'child_process';
import * as fs from 'fs';
import * as path from 'path';
import { pathToFileURL } from 'url';
import { sdk } from '@agent-harbor/sdk';
import { ahBinary } from './ask.js';
import {
  archiveReviewReports,
  awaitReviewerSession,
  collectBranches,
  collectionFailureDetail,
  continueReviewerSession,
  launchReviewerSession,
  resolveReviewExecution,
  runBounded,
  writeOwnerOnlyFile,
  writeRunManifest,
  type ReviewExecution,
  type ReviewerAgent,
  type ReviewerIsolation,
  type ReviewerLaunch,
  type ReviewerSession,
} from './review-isolation.js';
import {
  appendRemotePatchHandoffInstructions,
  composeReviewerPrompt,
  dynamicPromptContext,
  reviewProjectInstructions,
  reviewScopeLabel,
  type ReviewSubject,
} from './review-prompts.js';
import {
  REVIEWER_NUDGE_BUDGET,
  acceptReviewerReport,
  checkReviewerReport,
  isPassingReport,
  prepareReviewerNudge,
  readReviewReport,
  type GatePlan,
} from './review-gates.js';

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
  /** Every other flag of the invocation. */
  commonFlags: string[];
  /** A project's own loop, when the dispatcher allowed one. */
  projectLoop?: string;
  /** The dispatcher's run plan ({@link ReviewRunPlan}). */
  runPlan?: string;
}

/** Flags that belong to the hand-off itself rather than to the invocation. */
const HAND_OFF_FLAGS = new Set([
  'repo-root',
  'ah-lib-base',
  'ah-lib-overlay',
  'project-loop',
  'run-plan',
]);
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
      if (name === 'run-plan') invocation.runPlan = value;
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

/** Every value of a repeated `--name=…` among `flags`, in order. */
export function commonFlagValues(flags: string[], name: string): string[] {
  return flags
    .filter(arg => flagName(arg) === name)
    .map(arg => flagValue(arg))
    .filter((value): value is string => value !== undefined);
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
// The run plan the dispatcher hands over
// ---------------------------------------------------------------------------

/** What the dispatcher reported about the agent's launcher. */
export interface LauncherFacts {
  subcommand: string;
  /** The launcher's default concurrency cap for isolated reviews, if any. */
  maxDefaultConcurrent: number | null;
}

/**
 * What the dispatcher resolved before handing the run over, read once from a
 * file in a directory only it and this loop can reach.
 *
 * Everything here is either the operator's invocation resolved (the reviewers,
 * the subject, the agent, the launch the daemon will run) or the run's
 * identity (its id, its directory, the rows its reviewers' sessions are
 * recorded under). None of it is a decision about how the fan-out behaves:
 * those are this loop's.
 */
export interface ReviewRunPlan {
  runId: string;
  runDir: string;
  repoRoot: string;
  reviewers: string[];
  subject: ReviewSubject;
  /** What every reviewer session runs: the operator's `--agent` and `--model`. */
  agent: ReviewerAgent;
  launcher: LauncherFacts;
  /**
   * The command line the daemon's executor will run for each reviewer, minus
   * its prompt — what a dry run prints, from the same launch envelope the
   * executor applies.
   */
  launchDisplay: Record<string, string>;
  /** Reviewers run in a VM or devcontainer sandbox and hand fixes back as patches. */
  remoteSandbox: boolean;
  /** Whether a human is watching a terminal that can hold reviewer panes. */
  usesMultiplexer: boolean;
  /** Where in-place prompts are written (`--prompt-dir`, or `<run-dir>/prompts`). */
  promptDir: string;
  /** The session row each reviewer's sessions are recorded under; absent in a dry run. */
  reviewerSessions?: Record<string, string>;
  /** The run's event file ({@link RunEvents}); absent in a dry run. */
  eventsFile?: string | null;
}

/** Read the run plan the dispatcher wrote. */
export function readRunPlan(file: string | undefined): ReviewRunPlan {
  if (!file) {
    throw new Error(
      'the review loop was handed no run plan (`--run-plan`); it is started by ' +
        '`ah review changes|codebase`, not directly',
    );
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(fs.readFileSync(file, 'utf8'));
  } catch (err) {
    throw new Error(`could not read the review run plan ${file}: ${errorText(err)}`);
  }
  const plan = parsed as ReviewRunPlan;
  if (
    typeof plan?.runId !== 'string' ||
    typeof plan.runDir !== 'string' ||
    !Array.isArray(plan.reviewers) ||
    typeof plan.subject !== 'object'
  ) {
    throw new Error(`the review run plan ${file} is not a run plan`);
  }
  return plan;
}

// ---------------------------------------------------------------------------
// Events the dispatcher settles the run from
// ---------------------------------------------------------------------------

/**
 * The run's account of itself, for the dispatcher that registered it.
 *
 * One JSON object per line, appended to a file in the private directory the
 * dispatcher created (never the run directory, which reviewers can write). The
 * dispatcher tails it while the loop runs — the live phase and retry counts on
 * the report, each reviewer's row as its work ends — and settles the run from
 * its last `finished` or `settled` line when the loop exits. A loop that exits
 * without either is a run that failed, and is settled as one.
 */
export class RunEvents {
  constructor(private readonly file: string | null | undefined) {}

  emit(event: Record<string, unknown>): void {
    if (!this.file) return;
    try {
      fs.appendFileSync(this.file, `${JSON.stringify(event)}\n`, { mode: 0o600 });
    } catch (err) {
      // The run is not failed over its bookkeeping: the dispatcher settles a
      // run it heard nothing from as failed, which is the safe direction.
      console.warn(`warning: could not record a review run event: ${errorText(err)}`);
    }
  }

  progress(phases: Record<string, string>, attempts: AttemptRecord[]): void {
    this.emit({ event: 'progress', phases, attempts });
  }

  reviewer(
    reviewer: string,
    state: 'running' | 'work-ended' | 'finished',
    detail: Record<string, unknown> = {},
  ): void {
    this.emit({ event: 'reviewer', reviewer, state, ...detail });
  }
}

// ---------------------------------------------------------------------------
// Policy: the decisions a project is most likely to want to change
// ---------------------------------------------------------------------------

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

export { REVIEWER_NUDGE_BUDGET };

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
    // branches and workspaces are what a hand resolution needs; a failed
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

/** What each `--loop` mode does at the reviewer-conflict decision point, for the banner. */
export function reviewLoopSummary(mode: string): string {
  switch (mode) {
    case 'rigid':
      return 'a conflict between reviewers stops the run and is handed to you';
    case 'smart':
      return (
        'a conflict between reviewers is resolved by an agent, verified, and landed; ' +
        'an unverifiable resolution falls back to rigid'
      );
    case 'agentic':
      return (
        'as smart for the reviewer-conflict decision point; the session-driven review loop ' +
        'is not implemented yet'
      );
    default:
      return 'not available for ah review';
  }
}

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
 * (`disposition`) is resolved by the dispatcher from what the teardown did.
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
// One reviewer's plan
// ---------------------------------------------------------------------------

/** One reviewer of a run: what it is told, where it reports, and once launched, where it works. */
export interface ReviewerPlan {
  reviewer: string;
  /** The prompt its session is launched with. */
  prompt: string;
  /** The prompt as archived in the run directory (and the nudge prompts' sibling). */
  promptFile: string;
  /**
   * Where the reviewer writes its report, relative to the tree it works in when
   * that tree is its own (it does not exist until the daemon provisions it),
   * absolute otherwise.
   */
  reportPath: string;
  /** Where the run keeps the report once the workspace is gone. */
  archivedOutputFile: string;
  /** Where the reviewer hands a fix back as a patch (VM/devcontainer reviewers). */
  remotePatchPath: string | null;
  /** The reviewer's exit status, as `ah review cleanup`'s lifetime rule reads it. */
  statusFile: string;
  /** Where the reviewer's console goes when it is not the terminal. */
  consoleLog: string;
  /** The caller's HEAD the fix gates diff against; `null` for the direct shape. */
  baseCommit: string | null;
  /** Set once the daemon has started the reviewer's session. */
  session?: ReviewerSession;
  /** The verdict, once the reviewer has been judged. */
  verdict?: 'succeeded' | 'failed' | 'cancelled';
}

/** The absolute report path once the reviewer's tree is known. */
export function outputFileOf(plan: ReviewerPlan): string {
  if (path.isAbsolute(plan.reportPath)) return plan.reportPath;
  if (!plan.session) {
    throw new Error(`${plan.reviewer}'s report has no tree to resolve against yet`);
  }
  return path.join(plan.session.execPath, plan.reportPath);
}

function remotePatchFileOf(plan: ReviewerPlan): string | null {
  if (!plan.remotePatchPath) return null;
  if (path.isAbsolute(plan.remotePatchPath)) return plan.remotePatchPath;
  return plan.session ? path.join(plan.session.execPath, plan.remotePatchPath) : null;
}

function gatePlanOf(plan: ReviewerPlan): GatePlan {
  return {
    reviewer: plan.reviewer,
    outputFile: outputFileOf(plan),
    promptFile: plan.promptFile,
    execPath: plan.session?.execPath ?? '',
    baseCommit: plan.baseCommit,
    remotePatchFile: remotePatchFileOf(plan),
  };
}

/** The run manifest for `plans` (credential projections and cleanup secrets aside). */
export function manifestEntries(plans: ReviewerPlan[], loopMode: string) {
  return plans
    .filter(plan => plan.session)
    .map(plan => {
      const session = plan.session!;
      return {
        reviewer: plan.reviewer,
        sessionId: session.sessionId,
        workspace: session.execPath,
        cleanupToken: session.cleanupToken ?? null,
        workingCopy: session.workingCopy ?? null,
        provider: session.provider ?? null,
        taskBranch: session.taskBranch ?? null,
        baseCommit: session.baseCommit ?? plan.baseCommit ?? null,
        promptFile: plan.promptFile,
        promptArchiveFile: plan.promptFile,
        reportFile: outputFileOf(plan),
        reportArchiveFile: plan.archivedOutputFile,
        remotePatchFile: remotePatchFileOf(plan),
        statusFile: plan.statusFile,
        verdict: plan.verdict ?? null,
        loopMode,
      };
    });
}

// ---------------------------------------------------------------------------
// Following a reviewer's console
// ---------------------------------------------------------------------------

/**
 * Stream a reviewer session's console while it runs: to the terminal for a
 * reviewer that has it to itself, to a log file beside its status file when
 * several run at once, or not at all when they are laid out in panes.
 *
 * The session runs headless under the daemon; what a human sees is the
 * daemon's record of it, through `ah session logs -f` — the same command an
 * operator would type, so this adds no channel of its own.
 */
function followConsole(
  sessionId: string,
  target: 'inherit' | { logFile: string } | 'none',
): ChildProcess | undefined {
  if (target === 'none') return undefined;
  let stdio: Array<'ignore' | 'inherit' | number>;
  let fd: number | undefined;
  if (target === 'inherit') {
    stdio = ['ignore', 'inherit', 'inherit'];
  } else {
    fd = fs.openSync(target.logFile, 'a', 0o600);
    stdio = ['ignore', fd, fd];
  }
  try {
    const child = spawn(ahBinary(), ['session', 'logs', '--follow', sessionId], { stdio });
    child.on('error', () => undefined);
    return child;
  } catch {
    return undefined;
  } finally {
    if (fd !== undefined) fs.closeSync(fd);
  }
}

function stopFollowing(child: ChildProcess | undefined): void {
  if (child && child.exitCode === null) child.kill('SIGTERM');
}

// ---------------------------------------------------------------------------
// One reviewer
// ---------------------------------------------------------------------------

/** How a reviewer's run ended, from the loop's point of view. */
type ReviewerResult = { ok: true } | { ok: false; error: string };

/** Everything one reviewer's handling needs from the run. */
interface ReviewerRunContext {
  plan: ReviewRunPlan;
  policy: ReviewFanOutPolicy;
  ledger: AttemptLedger;
  events: RunEvents;
  /** `direct` (the caller's checkout, sequential) or `prepared`. */
  shape: 'direct' | 'prepared';
  isolation: ReviewerIsolation;
  /** Sessions still running, so an interrupt can stop them. */
  live: Set<string>;
  /** Lay a launched reviewer out in a pane, when its console goes to one. */
  openPane?: (session: ReviewerSession) => void;
  /**
   * Rewrite the run manifest from the plans, whenever a reviewer's session
   * changes — launched, or replaced by a nudge's continuation — so that
   * `ah review cleanup` after a crash finds, and stops, the session that is
   * actually running in each workspace before it releases the workspace.
   */
  recordManifest?: () => void;
}

function errorText(err: unknown): string {
  return err instanceof Error ? err.message : String(err);
}

function launchFor(ctx: ReviewerRunContext, plan: ReviewerPlan, prompt: string): ReviewerLaunch {
  return {
    reviewer: plan.reviewer,
    prompt,
    agent: ctx.plan.agent,
    metadata: { reviewer: plan.reviewer, reviewRun: ctx.plan.runId },
    ...(ctx.plan.reviewerSessions?.[plan.reviewer]
      ? { parent: ctx.plan.reviewerSessions[plan.reviewer] }
      : {}),
    launchSlot: plan.reviewer,
    branch: reviewerBranch(ctx.plan.runId, plan.reviewer),
  };
}

/**
 * The branch an isolated reviewer's checkout starts on — `ah-review-<reviewer>-…`,
 * the prefix `ah review cleanup-orphans` sweeps and the conformance suite's
 * "no per-reviewer branch survives" checks.
 */
export function reviewerBranch(runId: string, reviewer: string): string {
  const suffix = runId.replace(/[^A-Za-z0-9]/g, '').slice(0, 8) || 'run';
  return `ah-review-${reviewer}-${suffix}`;
}

/**
 * The schema gate for one reviewer: read and judge its report (`check`), and
 * nudge it with the validation errors until it produces one that passes or the
 * budget is spent. Returns the validation error the budget ran out on, or
 * nothing. The decision is this loop's; the check and the nudge are handed in,
 * so a project loop (or a test) can run the same decision over its own.
 */
export async function runSchemaGate(
  reviewer: string,
  budget: number,
  ledger: AttemptLedger,
  check: () => { valid: true } | { valid: false; error: string },
  nudge: (attempt: number, errors: string) => Promise<void>,
): Promise<string | undefined> {
  let nudgesSent = 0;
  let lastError = '';
  for (let attempt = 0; attempt <= budget; attempt++) {
    ledger.record(reviewer, attempt + 1, nudgesSent, budget);
    const checked = check();
    if (checked.valid) return undefined;
    lastError = checked.error;
    if (attempt === budget) break;
    // Counted before the delivery is awaited: a nudge that was attempted and
    // failed to arrive is still budget spent.
    nudgesSent += 1;
    ledger.record(reviewer, attempt + 1, nudgesSent, budget);
    try {
      await nudge(nudgesSent, lastError);
    } catch (err) {
      throw new Error(
        `failed to deliver schema-validation nudge to reviewer session (attempt ${attempt + 1}): ` +
          errorText(err),
      );
    }
  }
  ledger.record(reviewer, budget + 1, nudgesSent, budget);
  return lastError;
}

function writeStatusFile(plan: ReviewerPlan, code: number): void {
  try {
    writeOwnerOnlyFile(plan.statusFile, `${code}\n`);
  } catch (err) {
    console.warn(`warning: could not record ${plan.reviewer}'s exit status: ${errorText(err)}`);
  }
}

/**
 * Launch one reviewer through the SDK, wait for it, then gate and accept it.
 *
 * `consoleTarget` is where its console is followed. The session is recorded as
 * live from the moment it is spawned, so an interrupt can stop it.
 */
async function runOneReviewer(
  ctx: ReviewerRunContext,
  plan: ReviewerPlan,
  consoleTarget: 'inherit' | 'log-file' | 'pane',
): Promise<ReviewerResult> {
  console.log(`\n--- ${plan.reviewer} reviewer ---`);
  console.log(ctx.plan.launchDisplay[plan.reviewer] ?? `ah ${ctx.plan.launcher.subcommand}`);
  let session: ReviewerSession;
  try {
    session = await launchReviewerSession(
      launchFor(ctx, plan, plan.prompt),
      ctx.isolation,
      ctx.plan.repoRoot,
    );
  } catch (err) {
    writeStatusFile(plan, 1);
    return { ok: false, error: errorText(err) };
  }
  plan.session = session;
  ctx.recordManifest?.();
  ctx.events.reviewer(plan.reviewer, 'running', {
    sessionId: session.sessionId,
    workspace: session.execPath,
    consoleLog: plan.consoleLog,
  });
  console.log(`  ${plan.reviewer}: session ${session.sessionId} in ${session.execPath}`);
  if (consoleTarget === 'pane') ctx.openPane?.(session);

  const runSession = async (current: ReviewerSession) => {
    ctx.live.add(current.sessionId);
    const follower = followConsole(
      current.sessionId,
      consoleTarget === 'log-file'
        ? { logFile: plan.consoleLog }
        : consoleTarget === 'inherit'
          ? 'inherit'
          : 'none',
    );
    try {
      return await awaitReviewerSession(current);
    } finally {
      stopFollowing(follower);
      ctx.live.delete(current.sessionId);
    }
  };

  try {
    const ended = await runSession(session);
    let skipGate = false;
    if (!ended.ok) {
      // A reviewer an operator stopped may still have handed back a report;
      // it is validated, never nudged.
      const stoppedWithReport = ended.stopped && fs.existsSync(outputFileOf(plan));
      if (!stoppedWithReport) {
        // A reviewer stopped before it reported never reached a verdict: it
        // records no exit status, which is what reads as `cancelled` rather
        // than `failed` (a failure for work that never finished is the stale
        // information the run's report exists to remove).
        if (!ended.stopped) writeStatusFile(plan, 1);
        return {
          ok: false,
          error: `${plan.reviewer} reviewer exited with status ${ended.status}`,
        };
      }
      console.warn(
        `warning: ${plan.reviewer}'s session was stopped (${ended.status}); validating the ` +
          'collected report without nudging',
      );
      skipGate = true;
    }
    writeStatusFile(plan, 0);
    if (!skipGate) {
      let current = session;
      const exhausted = await runSchemaGate(
        plan.reviewer,
        ctx.policy.nudgeBudget,
        ctx.ledger,
        () => checkReviewerReport(gatePlanOf(plan)),
        async (attempt, errors) => {
          const nudge = prepareReviewerNudge(gatePlanOf(plan), attempt, errors);
          console.log(`\n--- ${plan.reviewer} reviewer follow-up (attempt ${attempt}) ---`);
          current = await continueReviewerSession(current, launchFor(ctx, plan, nudge.prompt));
          // The continuation is a new session in the same tree: the manifest
          // must name IT, or a cleanup after a crash would stop the finished
          // predecessor and release the tree under the live follow-up.
          plan.session = current;
          ctx.recordManifest?.();
          const followUp = await runSession(current);
          if (!followUp.ok) {
            throw new Error(
              `${plan.reviewer} reviewer follow-up exited with status ${followUp.status}`,
            );
          }
        },
      );
      ctx.events.progress({}, ctx.ledger.snapshot());
      if (exhausted !== undefined) {
        const where = ctx.shape === 'prepared' ? ` at ${outputFileOf(plan)}` : '';
        return {
          ok: false,
          error:
            `${plan.reviewer} reviewer exhausted nudge budget (${ctx.policy.nudgeBudget} retries) ` +
            `without producing a valid report${where}: ${exhausted}`,
        };
      }
    }
    const report = acceptReviewerReport(gatePlanOf(plan), ctx.shape === 'prepared');
    if (!isPassingReport(report)) {
      const blocking = Array.isArray(report.blocking_issues) ? report.blocking_issues.length : 0;
      return {
        ok: false,
        error:
          `${plan.reviewer} reviewer failed: ${blocking} blocking issue(s), report ` +
          outputFileOf(plan),
      };
    }
    return { ok: true };
  } catch (err) {
    return { ok: false, error: errorText(err) };
  }
}

/**
 * The verdict for one reviewer, from structured facts only — whether its
 * session ran to an exit, and its report's `verdict` / `blocking_issues` —
 * never from its prose. A reviewer that never ran is `cancelled`.
 */
function verdictOf(plan: ReviewerPlan): {
  id: string;
  outcome: 'succeeded' | 'failed' | 'cancelled';
  narrative: string | null;
} {
  let narrative: string | null = null;
  let passing = false;
  if (plan.session) {
    try {
      const report = readReviewReport(outputFileOf(plan));
      passing = isPassingReport(report);
      const summary = (report as { summary?: unknown }).summary;
      narrative = typeof summary === 'string' && summary.trim() ? summary.trim() : null;
    } catch {
      // No readable report: the reviewer failed, and has no words of its own.
    }
  }
  const exited = fs.existsSync(plan.statusFile)
    ? fs.readFileSync(plan.statusFile, 'utf8').trim()
    : undefined;
  const outcome =
    exited === undefined ? 'cancelled' : exited === '0' && passing ? 'succeeded' : 'failed';
  plan.verdict = outcome;
  return { id: plan.reviewer, outcome, narrative };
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
 * down what its reviewers left. The reviewers are daemon sessions, so an
 * interrupt reaches them through the SDK: every live session is cancelled.
 *
 * With `raceInterrupt`, an interrupt ends the phase at once with
 * {@link ReviewInterrupted}, which is what the concurrent shapes do; without
 * it the phase is left to finish (each cancelled reviewer reports its own
 * end), which is what the sequential shapes do.
 */
async function withInterrupts<T>(
  live: Set<string>,
  raceInterrupt: boolean,
  work: () => Promise<T>,
): Promise<T> {
  let onSignal: ((signal: NodeJS.Signals) => void) | undefined;
  const interrupted = new Promise<never>((_resolve, reject) => {
    onSignal = (signal: NodeJS.Signals) => {
      for (const sessionId of live) void sdk.cancelSession(sessionId).catch(() => undefined);
      reject(new ReviewInterrupted(signal));
    };
  });
  // Never left unhandled when no interrupt comes.
  interrupted.catch(() => undefined);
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

/** Options a project loop passes to {@link runReviewFanOut}. */
export interface ReviewFanOutOptions {
  /** Replace any of the fan-out decisions. */
  policy?: Partial<ReviewFanOutPolicy>;
}

/** State the run accumulates and every phase reads. */
interface RunState {
  invocation: ReviewInvocation;
  plan: ReviewRunPlan;
  policy: ReviewFanOutPolicy;
  ledger: AttemptLedger;
  events: RunEvents;
  execution: ReviewExecution;
}

/**
 * How a run's reviewers are laid out: `direct` — one at a time in the caller's
 * own checkout, nothing prepared — or `prepared`, each in a workspace of its own
 * (or several deliberately sharing the checkout), with a manifest, collection,
 * merge and teardown. The execution decides it.
 */
export function planShape(execution: ReviewExecution): 'direct' | 'prepared' {
  return execution.concurrency > 1 || execution.isolated ? 'prepared' : 'direct';
}

function printBanner(state: RunState, loopMode: string): void {
  const { plan, execution, invocation } = state;
  console.log(`Review scope: ${reviewScopeLabel(plan.subject.kind)}`);
  console.log(`Review target:\n${plan.subject.summary}\n`);
  console.log(
    `Running ${plan.reviewers.length} reviewer(s) with concurrency ${execution.concurrency} ` +
      `via ah ${plan.launcher.subcommand}: ${plan.reviewers.join(', ')}`,
  );
  console.log(
    `Completion policy: merge=${commonFlag(invocation.commonFlags, 'merge-policy') ?? 'manual'}, ` +
      `push=${commonFlag(invocation.commonFlags, 'push-policy') ?? 'never'}`,
  );
  // Printed next to the completion policy and never merged into it: they are
  // different decisions (who resolves a conflict between reviewers, versus
  // whether the coordinator branch lands).
  console.log(`Loop mode: ${loopMode} (${reviewLoopSummary(loopMode)})`);
  if (execution.sharedCheckout) {
    console.warn(
      `warning: --jobs ${execution.concurrency} with --working-copy in-place: reviewers share ` +
        'one checkout and can race on files and tests. This is a deliberate shared-checkout ' +
        'mode, not the default.',
    );
  }
}

/** The prompt-rendering inputs every reviewer of the run shares. */
function sharedPromptContext(state: RunState): { dynamic: string; project?: string } {
  const flags = state.invocation.commonFlags;
  const dynamic = dynamicPromptContext(state.plan.subject, {
    paths: state.invocation.subjectFlags
      .filter(arg => flagName(arg) === 'path')
      .map(arg => flagValue(arg) ?? ''),
    focus: commonFlagValues(flags, 'focus'),
    mergePolicy: commonFlag(flags, 'merge-policy') ?? 'manual',
    pushPolicy: commonFlag(flags, 'push-policy') ?? 'never',
  });
  const project = reviewProjectInstructions();
  return project ? { dynamic, project } : { dynamic };
}

function gitHead(repo: string): string | undefined {
  const head = spawnSync('git', ['-C', repo, 'rev-parse', 'HEAD'], { encoding: 'utf8' });
  if (head.status !== 0) return undefined;
  const value = (head.stdout ?? '').trim();
  return value ? value : undefined;
}

/**
 * Every reviewer's plan: its prompt, where it reports, where its prompt is
 * archived. Prompts are rendered BEFORE any workspace exists, and can be: an
 * isolated reviewer is told a report path relative to the tree it will wake
 * up in, which the daemon provisions when its session starts.
 */
function buildPlans(state: RunState, shape: 'direct' | 'prepared'): ReviewerPlan[] {
  const { plan, execution } = state;
  const shared = sharedPromptContext(state);
  const archiveDir = shape === 'prepared' ? path.join(plan.runDir, 'prompts') : plan.promptDir;
  const reportsDir = path.join(plan.runDir, 'reports');
  fs.mkdirSync(archiveDir, { recursive: true });
  if (shape === 'prepared') fs.mkdirSync(reportsDir, { recursive: true });
  const baseCommit = shape === 'prepared' ? (gitHead(plan.repoRoot) ?? null) : null;
  return plan.reviewers.map(reviewer => {
    const reportName = `ah-review-${reviewer}.json`;
    // An isolated reviewer reports inside its own tree (the only place its
    // sandbox lets it write), at a path its prompt names relative to that tree.
    const reportPath = execution.isolated
      ? path.join('target', 'ah-review', plan.runId, reportName)
      : path.join(plan.runDir, reportName);
    const promptReportPath =
      !execution.isolated && reportPath.startsWith(plan.repoRoot + path.sep)
        ? path.relative(plan.repoRoot, reportPath)
        : reportPath;
    let prompt = composeReviewerPrompt({
      reviewer,
      outputFileForPrompt: shape === 'prepared' ? promptReportPath : reportPath,
      dynamicContext: shared.dynamic,
      ...(shared.project ? { projectContext: shared.project } : {}),
    });
    let remotePatchPath: string | null = null;
    if (plan.remoteSandbox && shape === 'prepared') {
      remotePatchPath = path.join(
        execution.isolated ? path.join('target', 'ah-review', plan.runId) : plan.runDir,
        `ah-review-${reviewer}.patch`,
      );
      if (baseCommit)
        prompt = appendRemotePatchHandoffInstructions(prompt, baseCommit, remotePatchPath);
    }
    const promptFile = path.join(archiveDir, `${reviewer}.prompt.md`);
    writeOwnerOnlyFile(promptFile, prompt);
    const statusFile = path.join(plan.runDir, `ah-review-${reviewer}.status`);
    return {
      reviewer,
      prompt,
      promptFile,
      reportPath,
      archivedOutputFile:
        shape === 'prepared'
          ? path.join(reportsDir, reportName)
          : path.join(plan.runDir, reportName),
      remotePatchPath,
      statusFile,
      consoleLog: statusFile.replace(/\.status$/, '.log'),
      baseCommit,
    };
  });
}

function printPrompts(plans: ReviewerPlan[]): void {
  for (const plan of plans) {
    console.log(`\n--- BEGIN ${plan.reviewer} PROMPT ---\n`);
    console.log(plan.prompt);
    console.log(`\n--- END ${plan.reviewer} PROMPT ---\n`);
  }
}

/** Print the run a dry run would take, launching nothing. */
function printDryRun(state: RunState, plans: ReviewerPlan[], shape: 'direct' | 'prepared'): void {
  const { plan, execution } = state;
  console.log('\n--- Dry Run ---');
  for (const reviewer of plans) {
    if (shape === 'prepared' && execution.isolated) {
      console.log(
        `${reviewer.reviewer} workspace: provisioned by the daemon when its session starts ` +
          `(--working-copy ${execution.workingCopy}) on ${reviewerBranch(plan.runId, reviewer.reviewer)}`,
      );
    }
    const display = plan.launchDisplay[reviewer.reviewer] ?? `ah ${plan.launcher.subcommand}`;
    console.log(`${reviewer.reviewer}: ${display} --prompt-file ${reviewer.promptFile}`);
    console.log(`  prompt: ${reviewer.promptFile}`);
    console.log(`  report: ${reviewer.reportPath}`);
  }
}

/**
 * Make the overlay `ah review` handed over the first place this loop's prompts
 * come from ({@link ahLibCandidates}): the overlay the person named, or their
 * trusted configuration names. `ah review` gives it as an argument rather than
 * through `ah exec`, where it could also supply the loop's own script. Only an
 * absolute path counts; a relative one would name a directory in the checkout.
 * With none handed over, an `AH_LIB_OVERLAY_DIR` this process inherited is not
 * used either: `ah review` decided there is no overlay. `dropInherited` is false
 * for a later call with an argument vector a project loop built, which may
 * leave the flag out without meaning to drop the overlay.
 */
export function useHandedOverOverlay(argv: string[], dropInherited = true): void {
  const overlay = argv
    .filter(arg => flagName(arg) === 'ah-lib-overlay')
    .map(arg => flagValue(arg))
    .find(value => value !== undefined && path.isAbsolute(value));
  if (overlay) process.env.AH_LIB_OVERLAY_DIR = overlay;
  else if (dropInherited) delete process.env.AH_LIB_OVERLAY_DIR;
}

/**
 * Run one review, returning the exit status: 0 when every reviewer passed and
 * every phase the run owns succeeded, 1 otherwise.
 */
export async function runReviewFanOut(
  argv: string[],
  options: ReviewFanOutOptions = {},
): Promise<number> {
  // main() decided already; a project loop's own call may omit the flag.
  useHandedOverOverlay(argv, false);
  const invocation = parseReviewInvocation(argv);
  const policy: ReviewFanOutPolicy = { ...defaultReviewFanOutPolicy, ...(options.policy ?? {}) };
  const dryRun = commonBool(invocation.commonFlags, 'dry-run');
  let plan: ReviewRunPlan;
  try {
    plan = readRunPlan(invocation.runPlan);
  } catch (err) {
    console.error(`Error: ${errorText(err)}`);
    return 1;
  }
  const events = new RunEvents(dryRun ? null : plan.eventsFile);
  let execution: ReviewExecution;
  try {
    execution = policy.resolveExecution(invocation, plan.reviewers, plan.launcher);
  } catch (err) {
    const failure = errorText(err);
    events.emit({ event: 'settled', failed: true, failure, attempts: [] });
    console.error(`Error: ${failure}`);
    return 1;
  }
  const state: RunState = {
    invocation,
    plan,
    policy,
    ledger: new AttemptLedger(),
    events,
    execution,
  };
  const loopMode = policy.conflictLoopMode(invocation);
  const shape = planShape(execution);
  printBanner(state, loopMode);

  let failure: string | undefined;
  try {
    const plans = buildPlans(state, shape);
    if (commonBool(invocation.commonFlags, 'print-prompts')) printPrompts(plans);
    if (dryRun) {
      printDryRun(state, plans, shape);
      return 0;
    }
    if (shape === 'prepared') {
      failure = await runPrepared(state, plans, loopMode);
    } else {
      failure = await runDirect(state, plans);
    }
  } catch (err) {
    failure = errorText(err);
    events.emit({ event: 'settled', failed: true, failure, attempts: state.ledger.snapshot() });
  }

  if (failure !== undefined) {
    console.error(`Error: ${failure}`);
    return 1;
  }
  return 0;
}

/**
 * `ah review`'s default shape: reviewers one at a time in the caller's own
 * checkout, each seeing the previous one's fixes. Nothing is prepared, so
 * nothing is collected, merged or torn down; each reviewer's row reaches its
 * outcome as its work ends, and the run is settled with a bare outcome.
 */
async function runDirect(state: RunState, plans: ReviewerPlan[]): Promise<string | undefined> {
  const { events, ledger } = state;
  const ctx: ReviewerRunContext = {
    plan: state.plan,
    policy: state.policy,
    ledger,
    events,
    shape: 'direct',
    isolation: { kind: 'in-place' },
    live: new Set(),
  };
  const error = await withInterrupts(ctx.live, false, async () => {
    for (const [index, plan] of plans.entries()) {
      const result = await runOneReviewer(ctx, plan, 'inherit');
      events.reviewer(plan.reviewer, 'finished', { outcome: result.ok ? 'succeeded' : 'failed' });
      if (!result.ok) {
        // A reviewer that never ran because an earlier one failed is
        // `cancelled` — true, and terminal — rather than left `running`.
        for (const next of plans.slice(index + 1)) {
          events.reviewer(next.reviewer, 'finished', { outcome: 'cancelled' });
        }
        return result.error;
      }
    }
    console.log('All review agents completed with pass verdicts.');
    return undefined;
  });
  events.emit({
    event: 'settled',
    failed: error !== undefined,
    failure: error,
    attempts: ledger.snapshot(),
  });
  return error;
}

/**
 * Lay a launched reviewer out in a multiplexer pane following its daemon
 * session, when a human is watching (`ah session watch`, which adds the pane to
 * the run's window). A failure to open one costs nothing but the view: the
 * reviewer is running regardless.
 */
function openPane(state: RunState, session: ReviewerSession): void {
  const args = ['session', 'watch', `--title=ah-review-${state.plan.runId}`];
  const multiplexer = commonFlag(state.invocation.commonFlags, 'multiplexer');
  if (multiplexer) args.push(`--multiplexer=${multiplexer}`);
  args.push(session.sessionId);
  const watched = spawnSync(ahBinary(), args, { stdio: ['ignore', 'inherit', 'inherit'] });
  if (watched.status !== 0) {
    console.warn(
      `warning: could not open a pane for ${session.reviewer}; it is running regardless ` +
        `(\`ah session attach ${session.sessionId}\`)`,
    );
  }
}

/**
 * The reviewer phase of a prepared run, in whichever layout the execution
 * calls for. Returns the phase's error, if it failed.
 */
async function reviewerPhase(
  state: RunState,
  ctx: ReviewerRunContext,
  plans: ReviewerPlan[],
  onLaunched: () => void,
): Promise<string | undefined> {
  const { execution, plan: runPlan, events } = state;
  const workEnded = (plan: ReviewerPlan) => {
    onLaunched();
    events.reviewer(plan.reviewer, 'work-ended');
  };

  if (execution.concurrency <= 1) {
    // One at a time, streaming to the terminal. The first failure stops the
    // phase: the remaining reviewers never start, and are settled as such.
    for (const plan of plans) {
      const result = await runOneReviewer(ctx, plan, 'inherit');
      workEnded(plan);
      if (!result.ok) return result.error;
    }
    return undefined;
  }

  // Several at once. Each reviewer's console goes to a log beside its status
  // file — several on one stdout interleave into an unreadable transcript —
  // unless a human is watching, in which case they are laid out in panes.
  const failures: string[] = [];
  const panes = runPlan.usesMultiplexer;
  const paneCtx: ReviewerRunContext = panes
    ? { ...ctx, openPane: session => openPane(state, session) }
    : ctx;
  await runBounded(plans, execution.concurrency, async plan => {
    if (!panes) console.log(`  ${plan.reviewer} -> ${plan.consoleLog}`);
    const result = await runOneReviewer(paneCtx, plan, panes ? 'pane' : 'log-file');
    workEnded(plan);
    if (!result.ok) failures.push(`${plan.reviewer}: ${result.error}`);
  });
  return failures.length > 0 ? failures.join('\n') : undefined;
}

/** What `ah review merge --json` reports. */
interface MergeReport {
  ok: boolean;
  error?: string;
  outcome?: { kind: string; resolutions?: string[] };
  failureMessage?: string | null;
}

/**
 * The coordinator merge — and, when the reviewers passed, the completion
 * policy — through the command that owns merging.
 *
 * The manifest is rewritten from this loop's memory first, so what the merge
 * reads is what the loop knows rather than whatever a reviewer may have left
 * in the run directory.
 */
function runMerge(
  state: RunState,
  plans: ReviewerPlan[],
  loopMode: string,
  complete: boolean,
  startHead: string | undefined,
): MergeReport {
  const flags = state.invocation.commonFlags;
  writeRunManifest(state.plan.runDir, manifestEntries(plans, loopMode));
  // The ah-lib `ah review` handed over, so the merge reads its conflict
  // template from the same place the reviewers' prompts came from.
  const ahLib: string[] = [];
  if (state.invocation.ahLibBase) ahLib.push(`--ah-lib=${state.invocation.ahLibBase}`);
  if (state.invocation.ahLibOverlay) {
    ahLib.push(`--ah-lib-overlay=${state.invocation.ahLibOverlay}`);
  }
  // After the subcommand: both flags are global, and callers match the
  // command by its first words.
  const args = ['review', 'merge', state.plan.runDir, '--json', `--loop=${loopMode}`, ...ahLib];
  const check = commonFlag(flags, 'resolution-check');
  if (check) args.push(`--resolution-check=${check}`);
  if (complete) {
    args.push(`--merge-policy=${commonFlag(flags, 'merge-policy') ?? 'manual'}`);
    args.push(`--push-policy=${commonFlag(flags, 'push-policy') ?? 'never'}`);
    if (startHead) args.push(`--start-head=${startHead}`);
  }
  const merged = spawnSync(ahBinary(), args, {
    encoding: 'utf8',
    stdio: ['ignore', 'pipe', 'inherit'],
    maxBuffer: 64 * 1024 * 1024,
  });
  const stdout = merged.stdout ?? '';
  const start = stdout.lastIndexOf('\n{');
  const json = start >= 0 ? stdout.slice(start + 1) : stdout.trim().startsWith('{') ? stdout : '';
  const prose = start >= 0 ? stdout.slice(0, start) : json ? '' : stdout;
  if (prose.trim()) process.stdout.write(prose.endsWith('\n') ? prose : `${prose}\n`);
  if (json) {
    try {
      return JSON.parse(json) as MergeReport;
    } catch {
      // Fall through to the exit status.
    }
  }
  return {
    ok: false,
    error: merged.error
      ? `failed to run \`ah review merge\`: ${merged.error.message}`
      : `\`ah review merge\` exited ${merged.status} without reporting an outcome`,
  };
}

/** The teardown, through the command that owns it. */
function runTeardown(state: RunState, plans: ReviewerPlan[], loopMode: string): string | undefined {
  writeRunManifest(state.plan.runDir, manifestEntries(plans, loopMode));
  const cleaned = spawnSync(ahBinary(), ['review', 'cleanup', state.plan.runDir], {
    encoding: 'utf8',
    stdio: ['ignore', 'inherit', 'pipe'],
  });
  if (cleaned.status === 0) return undefined;
  const why = cleaned.error ? cleaned.error.message : (cleaned.stderr ?? '').trim();
  if (cleaned.stderr) process.stderr.write(cleaned.stderr);
  return `review workspace teardown failed: ${why || `exit ${cleaned.status}`}`;
}

/**
 * A run whose reviewers each work in a tree of their own (or deliberately
 * share the caller's checkout several at a time): the reviewer phase,
 * collection, the coordinator merge and completion policy, the archive, the
 * teardown and the run's account of itself — in that order, because each
 * one's inputs are the previous one's outputs and the teardown destroys what
 * every earlier phase reads.
 */
async function runPrepared(
  state: RunState,
  plans: ReviewerPlan[],
  loopMode: string,
): Promise<string | undefined> {
  const { plan: runPlan, policy, ledger, invocation, execution, events } = state;
  const reviewStarted = Date.now();
  const phases = new PhaseLedger();
  const announce = () => events.progress(phases.toJSON(), ledger.snapshot());
  const isolation: ReviewerIsolation = execution.isolated
    ? {
        kind: 'workspace',
        workingCopy: execution.workingCopy,
        ...(commonFlag(invocation.commonFlags, 'fs-snapshots') &&
        commonFlag(invocation.commonFlags, 'fs-snapshots') !== 'auto'
          ? { fsSnapshots: commonFlag(invocation.commonFlags, 'fs-snapshots') }
          : {}),
      }
    : { kind: 'in-place' };
  const ctx: ReviewerRunContext = {
    plan: runPlan,
    policy,
    ledger,
    events,
    shape: 'prepared',
    isolation,
    live: new Set(),
  };
  // The manifest `ah review merge` and `cleanup` read, kept current as each
  // reviewer's workspace comes into being — so a run that dies part-way still
  // names everything it allocated.
  const recordManifest = () => {
    try {
      writeRunManifest(runPlan.runDir, manifestEntries(plans, loopMode));
    } catch (err) {
      console.warn(`warning: could not write the run manifest: ${errorText(err)}`);
    }
  };
  recordManifest();
  ctx.recordManifest = recordManifest;
  const startHead = gitHead(runPlan.repoRoot);
  announce();

  let runError: string | undefined;
  let interrupted = false;
  try {
    runError = await withInterrupts(ctx.live, execution.concurrency > 1, () =>
      reviewerPhase(state, ctx, plans, recordManifest),
    );
  } catch (err) {
    interrupted = err instanceof ReviewInterrupted;
    runError = errorText(err);
  }
  recordManifest();
  phases.resolve('reviewers', runError !== undefined);
  announce();

  // Collection FIRST, before the merge (which needs the branches) and before
  // any teardown (which would destroy the only copy). It runs even when the
  // reviewer phase failed or was interrupted: commits made before the failure
  // are exactly the work a user wants after diagnosing it.
  const launched = plans.filter(plan => plan.session);
  const collection = collectBranches(
    runPlan.repoRoot,
    launched.map(plan => ({
      reviewer: plan.reviewer,
      execPath: plan.session!.execPath,
      taskBranch: plan.session!.taskBranch,
    })),
  );
  phases.resolve('collection', collection.failures.length > 0);
  announce();
  for (const lost of collection.failures) {
    // The path is the only thing that makes the commits recoverable by hand,
    // and it stops being valid the moment the workspace is released.
    console.error(
      `could not collect ${lost.reviewer}'s branch from ${lost.execPath}: ${lost.detail}`,
    );
  }

  // Every verdict, and every reviewer's own words, out of its workspace
  // BEFORE anything is torn down — the merge's resolver reads them too.
  const verdicts = plans.map(verdictOf);

  // The coordinator merge, settling a conflict between reviewers by the run's
  // conflict mode, and — when every reviewer passed — the completion policy.
  // It runs even when a reviewer failed (a sibling's fix is still worth
  // landing), but not after an interrupt.
  const merge: MergeReport = interrupted
    ? { ok: true, outcome: { kind: 'nothingToMerge' } }
    : runMerge(state, plans, loopMode, runError === undefined, startHead);
  const outcome = merge.ok ? merge.outcome : undefined;
  const mergeFailed = !merge.ok || outcome?.kind === 'conflict';
  // `ah review merge` reports a completion that failed after a successful
  // merge as `completionError`; it is the post-completion phase's failure.
  const postCompletionError =
    merge.ok && typeof (merge as { completionError?: unknown }).completionError === 'string'
      ? ((merge as { completionError?: string }).completionError as string)
      : undefined;
  phases.resolve('merge', mergeFailed);
  phases.resolve('post-completion', postCompletionError !== undefined);
  announce();

  const keep = policy.keepWorkspaces(invocation, {
    collectionFailed: collection.failures.length > 0,
    mergeFailed,
    postCompletionFailed: postCompletionError !== undefined,
  });

  const failedVerdicts = verdicts.filter(verdict => verdict.outcome === 'failed').length;
  const cancelledVerdicts = verdicts.filter(verdict => verdict.outcome === 'cancelled').length;
  // The reviewer phase failing for a reason no verdict carries — a nudge that
  // could not be delivered, a workspace that could not be provisioned, an
  // interrupt — earns the phase a step of its own in the run's outcome.
  const unexplainedReviewerFailure =
    runError !== undefined && failedVerdicts === 0 && cancelledVerdicts === 0;
  const loopResolution =
    outcome?.kind === 'success' && (outcome.resolutions?.length ?? 0) > 0
      ? outcome.resolutions!.join('; ')
      : undefined;

  let archiveError: string | undefined;
  try {
    archiveReviewReports(
      launched.map(plan => ({
        outputFile: outputFileOf(plan),
        archivedOutputFile: plan.archivedOutputFile,
        execPath: plan.session!.execPath,
        taskBranch: plan.session!.taskBranch,
        baseCommit: plan.session!.baseCommit ?? plan.baseCommit,
      })),
    );
  } catch (err) {
    archiveError = errorText(err);
  }
  phases.resolve('archive', archiveError !== undefined);
  announce();

  // The run's own teardown. Every reviewer session has ended, so nothing can
  // still be writing to a workspace.
  const teardownError = keep ? undefined : runTeardown(state, plans, loopMode);

  events.emit({
    event: 'finished',
    reviewers: plans.map(plan => plan.reviewer),
    workspaces: Object.fromEntries(launched.map(plan => [plan.reviewer, plan.session!.execPath])),
    verdicts,
    phases: phases.toJSON(),
    unexplainedReviewerFailure,
    failure: runError,
    childrenReleased: teardownError === undefined || keep,
    keep,
    attempts: ledger.snapshot(),
    loopResolution: loopResolution ?? null,
    elapsedMs: Date.now() - reviewStarted,
  });

  // The run's error: the first of these that happened, the rest as warnings.
  // A failed collection comes before the merge because it is the CAUSE of the
  // merge's `fatal: bad revision`, and the one an operator acts on while the
  // workspace still exists.
  const errors: string[] = [];
  if (runError !== undefined) errors.push(runError);
  const lostWork = collectionFailureDetail(collection);
  if (lostWork)
    errors.push(`reviewer work was not collected into ${runPlan.repoRoot}: ${lostWork}`);
  if (!merge.ok) {
    errors.push(`coordinator merge into ah-review/<run-id> failed: ${merge.error}`);
  } else if (typeof merge.failureMessage === 'string' && merge.failureMessage) {
    errors.push(merge.failureMessage);
  }
  if (archiveError !== undefined) errors.push(archiveError);
  if (postCompletionError !== undefined) errors.push(postCompletionError);
  if (teardownError !== undefined) errors.push(teardownError);
  for (const secondary of errors.slice(1)) console.warn(`warning: ${secondary}`);
  if (errors.length > 0) return errors[0];
  console.log('All prepared review agents completed with pass verdicts.');
  return undefined;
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
  readRunPlan,
  commonFlag,
  commonFlagValues,
  commonBool,
  withCommonFlag,
  runSchemaGate,
  manifestEntries,
  planShape,
  reviewerBranch,
  resolveReviewExecution,
  launchReviewerSession,
  continueReviewerSession,
  awaitReviewerSession,
  runBounded,
  collectBranches,
  archiveReviewReports,
  writeRunManifest,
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
  useHandedOverOverlay(argv);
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
      console.error('Error in review fan-out loop:', errorText(err));
      process.exit(1);
    },
  );
}
