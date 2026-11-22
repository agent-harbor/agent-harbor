/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The shared body of `ah implement`'s fixed loop modes.
 *
 * `rigid` and `smart` run the SAME per-milestone campaign — implementation →
 * coordination → N independent reviewers → supervisor — and differ only in what
 * happens BETWEEN iterations: rigid runs the fixed cadence, smart additionally
 * asks a mostly-stateless Manager whether to keep going, widen the review, or
 * stop. That is Axis A as `milestones/Adaptive-Execution-Loops.milestones.org`
 * (line 18-22) defines it, and it is the same split
 * `ah-lib/loops/refinement.ts` makes for `ah spec refine`.
 *
 * Two rules travel with the body rather than with either mode, because a mode
 * that dropped one would be unsafe rather than merely different:
 *
 * 1. **Closure never trusts a hand-edited `:status:`.** A milestone is closed at
 *    the boundary by `ah review milestone <id> <file>`, which runs `ah lint`
 *    plus the `ah milestone check` gates first and only then flips the status
 *    (`ah-lib/specs/Milestones-Files.md`). A refusal is the loop's signal to
 *    keep working, never to force the flip.
 * 2. **Every transition is recorded through the SDK.** `milestone_started`,
 *    `supervisor_decision` and `milestone_completed` are appended with
 *    `sdk.appendMilestoneEntry`, the task-scoped append-only log
 *    (`specs/Task-Orchestration-SDK.md` §appendMilestoneEntry), so the
 *    audit trail is written by the server against the task rather than by the
 *    loop editing org text.
 *
 * ## The two false imports, in the concrete
 *
 * This file is one of the worked examples the `program`-mode authoring Manager
 * is handed (`ah-lib/workflows/fragments/loop-design.md`), and the two
 * assumptions that guidance warns about are visible here rather than abstract.
 * Both fail silently, so both are stated where the code that depends on them is.
 *
 * **A phase is not a pure function of its inputs.** The reviewers of one round
 * read no output of each other's and are still not independent, because
 * what they share is the WORKING COPY. Under `--working-copy in-place` they are
 * in the campaign's own checkout, so exactly one runs at a time — sequential is
 * what makes it safe, and it also lets each reviewer see the previous one's
 * fixes. Under an isolated mode each gets its own workspace branched from one
 * snapshot and they run together, and their fix branches are merged afterwards.
 * The graph-shaped version of this loop would need an edge between the in-place
 * reviewers even though neither reads the other's result, because
 * the absence of a data dependency is not the absence of interference.
 *
 * This file used to say something narrower and wrong — that reviewers are safe
 * to overlap because "none of them edits the tree". That was true only because
 * the loop had put them in one shared checkout AND handed them a report-only
 * prompt, and M33 records what it cost: milestone reviewers named defects that
 * nobody applied, while `ah review` reviewers on the same repository fixed,
 * tested and committed them. Reviewers not editing is a CONSEQUENCE of the
 * in-place default, not a property of review. Both now read one contract,
 * `ah-lib/review-agents/Shared-Review-Harness.md`'s "Fix-First" loop; see
 * `ah-lib/loops/review-isolation.ts` for how the isolation that makes fixing
 * safe is arranged.
 *
 * **A retry is not free.** The boundary command acts on the world: it flips
 * `:status:` in a git-tracked plan and, under `--delivery`, checkpoints. So the
 * refusal path here does NOT re-run it — it reports the refusal and goes back
 * round the loop, which is a decision with context the retry would not have had.
 * A `catch` that simply called it again would look like resilience and would be
 * a loop that closed a milestone the gate had refused.
 *
 * ## MILESTONE_BOUNDARY_REVIEW — why the boundary is `ah review`
 *
 * M5 promised "integrates with `ah review` for automated code review at
 * milestone boundaries" and M32 had to decide what that means, because there are
 * two separable things at a boundary and they were being conflated.
 *
 * **The code review is the reviewer SESSIONS, and it stays that way.** Each
 * round fans `REVIEW_LENSES` out over the working tree and each reviewer writes
 * its own `review-<n>.json` for the supervisor to read. Shelling out to
 * `ah review changes` instead was considered and rejected: that command reviews
 * a *git diff* (`HEAD~3..HEAD`, `main..feature`, …) in per-reviewer worktrees,
 * and mid-iteration milestone work is uncommitted, unbranched and still being
 * edited. It also has no way to express the two things this loop's supervisor
 * depends on — a per-reviewer LENS and a per-reviewer OUTPUT PATH. Routing
 * through it would mean committing mid-iteration to manufacture a diff, and
 * would trade a contract the supervisor can read for one it cannot.
 *
 * **The boundary GATE is `ah review milestone`, and that is the shell-out.**
 * `ah review milestone <id> [file]` delegates to the same check-then-close logic
 * as `ah milestone complete`, so nothing about the gate changes; what changes is
 * that all four loop modes now close through ONE command. The agentic mode
 * already did — `ah-lib/workflows/subagent-milestone-execution.md` instructs its
 * supervisor to close via `ah review milestone <milestone>` — so the fixed loops
 * calling `ah milestone complete` was the campaign holding two spellings for one
 * transition, which is the duplicated-rule defect this campaign keeps closing.
 */

import * as fs from 'fs';
import * as path from 'path';
import { sdk } from '@agent-harbor/sdk';
import {
  parseStatusFileFromPath,
  setMilestoneStatusInFile,
  type Milestone,
} from '@agent-harbor/milestones-file';
import { selectMilestones } from '@agent-harbor/workflow-sdk';
import {
  emitDryRunPrompt,
  flagBool,
  flagNumber,
  flagOptional,
  flagString,
  readAhLibAsset,
  readWorkflowTemplate,
  requireNamedAgent,
  runSession,
  type ParsedArgs,
} from './utils.js';
import { runAh } from './refinement.js';
import {
  DEFAULT_MAX_ITERATIONS,
  DEFAULT_REVIEWERS,
  IN_PLACE_MERGE_REPORT,
  MAX_REVIEW_ROUNDS,
  MILESTONE_TEMPLATES,
  REVIEW_HARNESS_ASSET,
  REVIEW_LENSES,
  coordinationPrompt,
  implementationPrompt,
  iterationDir as iterationDirOf,
  readReviewReport,
  readSupervisorDecision,
  reviewReportPaths,
  reviewRoundLine,
  reviewRoundOutcome,
  reviewerPrompt,
  summarizeReviewRound,
  supervisionPrompt,
  supervisorDecisionPath,
  supervisorLine,
  unclosedMilestoneMessage,
  type ReviewReport,
  type ReviewRoundSummary,
  type SupervisorAction,
  type SupervisorDecision,
} from './milestone-loop-core.js';
import {
  awaitBranchedReviewers,
  awaitReviewerSession,
  cleanupReviewRound,
  collectReviewerBranches,
  landCoordinatorBranch,
  launchReviewerSession,
  mergeReviewerBranches,
  prepareReviewRound,
  resolveReviewExecution,
  reviewerWorkspaceBriefing,
  runBounded,
  type PreparedReviewRound,
} from './review-isolation.js';

export {
  DEFAULT_MAX_ITERATIONS,
  DEFAULT_REVIEWERS,
  MAX_REVIEW_ROUNDS,
  REVIEW_LENSES,
  readReviewReport,
  summarizeReviewRound,
  type ReviewReport,
  type ReviewRoundSummary,
  type SupervisorAction,
  type SupervisorDecision,
};

/** The campaign-wide context every milestone iteration runs in. */
export interface ImplementContext {
  /** The milestone plan, resolved to an absolute path. */
  file: string;
  /** The milestones this run works on, in plan order. */
  selected: Milestone[];
  /** Extra guidance, honoured only for a single-milestone run. */
  guidance: string;
  maxIterations: number;
  reviewerCount: number;
  /** Where per-iteration review and decision artifacts are written. */
  workDir: string;
  /** Explicit per-session deadline; absent means no wall-clock deadline. */
  sessionTimeoutMs?: number;
  /** Axis A, for the banner and the Manager's context. */
  loopMode: string;
  /** Axis B, as the CLI resolved it. */
  milestoneStrategy: string;
  agent: string;
  model?: string;
  /**
   * Axis B's sibling: how the reviewers' working copy is isolated.
   *
   * Load-bearing rather than informational. It decides whether a review round
   * runs one reviewer at a time in the campaign's own checkout or fans out into
   * per-reviewer branches taken from one snapshot — see
   * `./review-isolation.ts`. It used to be read, printed and then ignored,
   * which made concurrent shared-checkout review the only behaviour available
   * and the one the spec says must be a deliberate opt-in.
   */
  workingCopy: string;
  /**
   * `--review-jobs`: the operator's explicit reviewer concurrency, or absent.
   *
   * Absent is not zero and not one — it means "let the working copy decide",
   * which is the whole point of {@link resolveReviewExecution}. Present on an
   * in-place run is the deliberate shared-checkout opt-in.
   */
  reviewJobs?: number;
  /** The working copy the campaign runs in; reviewer workspaces branch from it. */
  workspace: string;
  noSandbox: boolean;
}

/** Refuse a deadline that the process-supervised agentic loop cannot honor. */
export function rejectAgenticSessionTimeout(args: ParsedArgs): void {
  if (flagOptional(args, 'timeout') === undefined) return;
  throw new Error(
    '`--timeout` applies to session-based implement loops and is not supported by ' +
      '`--loop agentic`, whose supervisor is governed by process liveness and the ' +
      'relaunch watchdog',
  );
}

/**
 * Build the campaign context from a loop script's arguments.
 *
 * Milestone SELECTION happens here, once, through the workflow SDK's
 * `selectMilestones` — the same resolver `M1`, `M3-M5` and a bare run share.
 * Keeping it on this side is what stops the selector from having two
 * implementations that can disagree about which milestones a run covers.
 */
export async function implementContextFromArgs(args: ParsedArgs): Promise<ImplementContext> {
  const file = path.resolve(flagString(args, 'file', 'plan.milestones.org'));
  if (!fs.existsSync(file)) {
    throw new Error(`Milestone file not found: ${file}`);
  }

  // The prose sections are not required to RUN a plan. `ah lint` owns document
  // structure and `ah milestone complete` runs it before any milestone closes,
  // so refusing to start over a missing `* Introduction` would enforce it from
  // the wrong place — and would reject plans `ah implement` has always accepted.
  const plan = await parseStatusFileFromPath(file, { requireProseSections: false });
  const selected = selectMilestones(plan.milestones, flagOptional(args, 'milestones'));

  const model = flagOptional(args, 'model');
  const rawTimeout = flagOptional(args, 'timeout');
  const sessionTimeoutMs = rawTimeout === undefined ? undefined : Number(rawTimeout);
  if (
    sessionTimeoutMs !== undefined &&
    (!Number.isSafeInteger(sessionTimeoutMs) ||
      sessionTimeoutMs <= 0 ||
      sessionTimeoutMs > 2_147_483_647)
  ) {
    throw new Error(
      `--timeout expects a positive integer no greater than 2147483647, got '${rawTimeout}'`,
    );
  }
  return {
    file,
    selected,
    // Operator guidance is the analogue of a sub-agent brief, so it applies only
    // when exactly one milestone was named; a range would send the same brief to
    // work it was not written for.
    guidance: selected.length === 1 ? flagString(args, 'guidance', '') : '',
    maxIterations: flagNumber(args, 'max-retries', DEFAULT_MAX_ITERATIONS),
    reviewerCount: Math.max(1, flagNumber(args, 'reviewers', DEFAULT_REVIEWERS)),
    workDir: path.resolve(flagString(args, 'work-dir', path.join('.ah', 'implement'))),
    ...(sessionTimeoutMs !== undefined ? { sessionTimeoutMs } : {}),
    loopMode: flagString(args, 'loop', 'rigid'),
    milestoneStrategy: flagString(args, 'milestone-strategy', 'single'),
    // NAMED, never defaulted: see `requireNamedAgent`. Every phase of the
    // campaign — implementation, coordination, both reviewer lenses and the
    // supervisor — is spawned with `ctx.agent`, so one silent default here
    // decided the agent for the entire run.
    agent: requireNamedAgent(args, '`ah implement`'),
    ...(model ? { model } : {}),
    workingCopy: flagString(args, 'working-copy', 'in-place'),
    ...(flagOptional(args, 'review-jobs') !== undefined
      ? { reviewJobs: flagNumber(args, 'review-jobs', 1) }
      : {}),
    workspace: path.resolve(flagString(args, 'workspace', process.cwd())),
    noSandbox: flagBool(args, 'no-sandbox'),
  };
}

/**
 * Render the execution plan a `--dry-run` prints, without launching anything.
 *
 * A superset of what the native Rust preview printed: the same header, the same
 * per-milestone step listing with deliverables and verification criteria, plus
 * the driver prompt the mode would actually send — which is the thing an
 * operator tuning a prompt template needs to see and the native preview never
 * showed.
 */
export function renderDryRun(
  ctx: ImplementContext,
  driverPrompt: string,
  promptLabel = 'IMPLEMENTATION DRIVER PROMPT',
): void {
  console.log('=== Dry Run: Implementation Plan ===\n');
  console.log(`Milestones file: ${ctx.file}`);
  console.log(`Outer loop mode: ${ctx.loopMode}`);
  console.log(`Milestone strategy: ${ctx.milestoneStrategy}`);
  console.log(`Agent: ${ctx.agent}`);
  if (ctx.model) console.log(`Model: ${ctx.model}`);
  // What the mode DOES, not merely what it was set to. This line used to print
  // `ctx.workingCopy` and stop, which was an accurate report of a flag that
  // changed nothing; a preview that names the resolved concurrency is what lets
  // an operator see the shared-checkout opt-in before paying for the campaign.
  const execution = resolveReviewExecution(ctx.workingCopy, ctx.reviewerCount, ctx.reviewJobs);
  console.log(
    `Working copy mode: ${ctx.workingCopy} — reviewers run ${execution.concurrency} at a time, ` +
      (execution.isolated
        ? 'each in its own workspace branched from one snapshot'
        : 'in this checkout') +
      (execution.sharedCheckout ? ' (deliberate shared-checkout mode)' : ''),
  );
  console.log(`Sandbox: ${ctx.noSandbox ? 'disabled (--no-sandbox)' : 'default'}`);
  console.log(
    `Per milestone: implementation -> coordinator -> ${ctx.reviewerCount} reviewers -> supervisor`,
  );
  console.log(`Max iterations: ${ctx.maxIterations}`);
  console.log(`Milestones to implement: ${ctx.selected.length}\n`);

  ctx.selected.forEach((milestone, index) => {
    console.log(`--- Step ${index + 1} of ${ctx.selected.length} ---`);
    console.log(`Milestone: ${milestone.id} — ${milestone.name ?? ''}`.trimEnd());
    console.log(`Current status: ${milestone.status || '(none)'}`);
    if (milestone.deliverables.length > 0) {
      console.log('\nDeliverables:');
      for (const deliverable of milestone.deliverables) {
        console.log(`  [${deliverable.completed ? 'x' : ' '}] ${deliverable.description}`);
      }
    }
    if (milestone.verification.length > 0) {
      console.log('\nVerification:');
      for (const entry of milestone.verification) {
        console.log(`  - ${entry.testName} (status: ${entry.status})`);
      }
    }
    console.log();
  });

  emitDryRunPrompt(driverPrompt, promptLabel);
  console.log('=== End of dry run (no agents were launched) ===');
}

/** The implementation prompt a mode's `--dry-run` previews. */
export function driverPromptFor(ctx: ImplementContext): string {
  const first = ctx.selected[0];
  return implementationPrompt(
    readWorkflowTemplate(MILESTONE_TEMPLATES.implementation),
    { id: String(first?.id ?? ''), name: first?.name ?? '' },
    ctx.file,
    ctx.guidance,
  );
}

/**
 * Append one typed entry to the milestone log through the SDK.
 *
 * Best-effort by design. The entry is an audit record of work that has already
 * happened; a bookkeeping failure — a daemon that went away, a task whose
 * workspace holds no plan file — must not discard the work or stop the campaign.
 * It is loud on stderr instead, because a missing entry is a gap in the trail.
 */
export async function recordMilestoneEntry(
  entryType: 'milestone_started' | 'milestone_completed' | 'supervisor_decision',
  milestoneId: string,
  payload: Record<string, unknown>,
): Promise<void> {
  try {
    await sdk.appendMilestoneEntry({ type: entryType, milestoneId, payload });
  } catch (err) {
    console.warn(
      `  !! could not record ${entryType} for ${milestoneId}: ${(err as Error).message}`,
    );
  }
}

/**
 * Mark a milestone as being worked on.
 *
 * The `:status:` write goes through `@agent-harbor/milestones-file`'s
 * `setMilestoneStatusInFile`, the shared writer the whole toolchain uses, rather
 * than through org text assembled here — one writer, one format. The SDK entry
 * beside it is the durable record of WHO started it and under which mode.
 *
 * Note the asymmetry with closure, and that it is deliberate: starting work is
 * not a claim about work, so it needs no gate. `completed` is a claim, so it
 * only ever comes from the boundary gate (`ah review milestone`).
 */
async function markStarted(ctx: ImplementContext, milestone: Milestone): Promise<void> {
  if (milestone.status !== 'in_progress') {
    try {
      await setMilestoneStatusInFile(ctx.file, milestone.id, 'in_progress');
    } catch (err) {
      console.warn(`  !! could not mark ${milestone.id} in_progress: ${(err as Error).message}`);
    }
  }
  await recordMilestoneEntry('milestone_started', milestone.id, {
    loop: ctx.loopMode,
    agent: ctx.agent,
    milestoneStrategy: ctx.milestoneStrategy,
  });
}

/** Hooks a mode injects between the fixed phases without changing their shape. */
export interface ModeHooks {
  /**
   * Runs after each implement→review→supervise iteration that did not close the
   * milestone. Returning `stop` ends work on this milestone; the milestone is
   * NOT closed by that — only the boundary gate (`ah review milestone`)
   * closes anything.
   */
  afterIteration?: (
    ctx: ImplementContext,
    milestone: Milestone,
    iteration: number,
    decision: SupervisorDecision,
  ) => Promise<'continue' | 'stop'>;
}

/** Where one review round writes, and which iteration it belongs to. */
interface ReviewRoundContext {
  iteration: number;
  reviewRound: number;
  iterationDir: string;
  /** Where each reviewer writes its report, in reviewer order. */
  reviewPaths: string[];
}

/**
 * Run one review round in the isolation the operator asked for.
 *
 * The order is the contract, and it is the reason this is one function rather
 * than three call sites:
 *
 * 1. Resolve `--working-copy` into a concurrency and an isolation decision.
 * 2. Render every reviewer's prompt, because the endpoint that creates an
 *    isolated reviewer creates it WITH its prompt.
 * 3. If isolated, take ONE snapshot and branch every reviewer SESSION off it,
 *    BEFORE any reviewer starts. A snapshot taken later would be a snapshot of
 *    another reviewer's fixes.
 * 4. Wait for the reviewers — branched ones are already running in their own
 *    workspaces; in-place ones are spawned here, at most `concurrency` at a
 *    time.
 * 5. If isolated, collect every reviewer's fix branch, merge them, and land the
 *    result.
 *
 * Every reviewer, in either layout, is launched by the ONE reviewer launch
 * `ah review` uses too (`launchReviewerSession` in `./review-isolation.ts`),
 * and the isolation it is given is where its process starts: `in-place` spawns
 * it in the campaign's checkout; `branch` branches it off the round's ONE
 * snapshot (`sdk.branchSession`), which materialises that snapshot into a child
 * workspace and records it on the child session. (`spawnSession` can place a
 * reviewer in a workspace of its own too — `workspace: { workingCopy }`, which
 * `ah review` uses — but the daemon provisions each such workspace on its own;
 * only a snapshot branch pins every reviewer of a round to ONE recorded
 * snapshot, which is what makes the round N reviews of one tree.)
 *
 * Returns the paragraph the supervisor is shown about step 5, because the
 * supervisor's `CONTINUE`/`COMPLETE` call is about a tree, and whether the
 * reviewers' fixes reached that tree is something it cannot see from the
 * reports alone.
 */
async function runReviewRound(
  ctx: ImplementContext,
  milestone: Milestone,
  round: ReviewRoundContext,
): Promise<string> {
  const execution = resolveReviewExecution(ctx.workingCopy, ctx.reviewerCount, ctx.reviewJobs);
  const label = `review-${milestone.id}-i${round.iteration}-r${round.reviewRound}`;
  const runDir = path.join(round.iterationDir, `round-${round.reviewRound}`);

  // The prompts are rendered BEFORE the workspaces exist, and they can be:
  // nothing in them names a path any more. The orientation section names the
  // branch this reviewer's commits are collected onto, which is derived from
  // the round's label and is therefore known in advance — see
  // `reviewerWorkspaceBriefing` for why naming the workspace would be a step
  // backwards rather than a convenience.
  // One shape for a reviewer's session record, whichever isolation it runs in.
  const reviewerMetadata = (i: number): Record<string, unknown> => ({
    milestoneId: milestone.id,
    phase: 'review',
    iteration: round.iteration,
    reviewer: i + 1,
  });
  // The same composition the shipped graph's step script renders
  // (`./milestone-loop-core.ts`), from the same template texts.
  const harness = readAhLibAsset(...REVIEW_HARNESS_ASSET);
  const reviewTemplate = readWorkflowTemplate(MILESTONE_TEMPLATES.review);
  const renderPrompts = (isolated: boolean): string[] =>
    round.reviewPaths.map((outPath, i) =>
      reviewerPrompt(
        harness,
        reviewTemplate,
        milestone,
        ctx.file,
        i,
        outPath,
        isolated ? reviewerWorkspaceBriefing(`${label}-reviewer-${i + 1}`) : '',
      ),
    );

  let prepared: PreparedReviewRound | null = null;
  if (execution.isolated) {
    prepared = await prepareReviewRound({
      workspace: ctx.workspace,
      // The SAME `--agent` the in-place branch below passes to `spawnSession`.
      // A branched reviewer names its agent rather than inheriting the task's
      // (M35), so the two paths now read from one source instead of one reading
      // the flag and the other silently reading the task.
      agent: ctx.agent,
      runDir,
      workingCopy: execution.workingCopy,
      label,
      reportFiles: round.reviewPaths.map(p => path.resolve(p)),
      prompts: renderPrompts(true),
      metadata: round.reviewPaths.map((_, i) => reviewerMetadata(i)),
    });
  }

  // The fallback when isolation could not be arranged is SEQUENTIAL in-place
  // review, never concurrent shared-checkout review. Reviewers now fix what
  // they find, so silently downgrading isolation to "everyone in one tree at
  // once" would turn a provider limitation into corrupted work.
  const concurrency = execution.isolated && !prepared ? 1 : execution.concurrency;
  if (execution.isolated && !prepared) {
    console.warn(
      `  !! could not isolate reviewer workspaces; running ${ctx.reviewerCount} reviewer(s) one at a time in place`,
    );
  }
  if (execution.sharedCheckout) {
    console.warn(
      `  !! --review-jobs ${concurrency} with --working-copy in-place: ${concurrency} reviewers ` +
        'share one checkout and can race on files and tests. This is a deliberate shared-checkout ' +
        'mode, not the default.',
    );
  }
  console.log(
    `  review round ${round.reviewRound}: ${ctx.reviewerCount} reviewer(s), ` +
      `${concurrency} at a time, ${prepared ? `branched from snapshot ${prepared.snapshotId}` : `in place (${execution.workingCopy})`}`,
  );

  if (prepared) {
    // Already running, each in the workspace its own session record names.
    // There is nothing to throttle: they share nothing.
    for (const workspace of prepared.workspaces) {
      console.log(
        `  -> review ${milestone.id} (${workspace.reviewer}) session ${workspace.sessionId}`,
      );
    }
    await awaitBranchedReviewers(prepared, ctx.sessionTimeoutMs);
  } else {
    // The same reviewer launch `ah review` uses (`review-isolation.ts`): a
    // session the daemon starts in the campaign's checkout, `concurrency` at a
    // time. A reviewer session that failed fails the round, as it always has.
    const outcomes = await runBounded(renderPrompts(false), concurrency, async (prompt, i) => {
      console.log(`  -> review ${milestone.id} (${i + 1}/${ctx.reviewerCount})`);
      const session = await launchReviewerSession(
        {
          reviewer: `reviewer-${i + 1}`,
          agent: ctx.agent,
          // ONE contract: the Shared Review Harness protocol and schema, plus
          // the milestone lens as its role section. See `renderReviewHarness`.
          prompt,
          metadata: reviewerMetadata(i),
        },
        { kind: 'in-place' },
        ctx.workspace,
      );
      console.log(`     session ${session.sessionId}`);
      return awaitReviewerSession(session, ctx.sessionTimeoutMs);
    });
    const failed = outcomes.find(outcome => !outcome.ok);
    if (failed && !failed.ok) throw new Error(failed.error);
  }

  const counted = summarizeReviewRound(round.reviewPaths.map(p => path.resolve(p)));
  console.log(reviewRoundLine(counted));

  if (!prepared) {
    return IN_PLACE_MERGE_REPORT;
  }

  let mergeReport: string;
  try {
    // The reviewers' commits live in workspaces with their own object stores,
    // so they have to become branches in the campaign repository before the
    // command that merges branches can see them.
    await collectReviewerBranches(prepared);
    await mergeReviewerBranches(prepared);
    const landed = await landCoordinatorBranch(prepared, ctx.workspace);
    mergeReport = `Reviewer fix branches were merged: ${landed.detail}`;
    console.log(`  ${landed.detail}`);
  } catch (err) {
    // A failed merge is reported, never worked around. The fixes are still on
    // the reviewer branches; claiming they are in the tree would be worse than
    // saying they are not.
    mergeReport =
      `The reviewer fix branches could NOT be merged (${(err as Error).message}). ` +
      'Treat anything in `fixes_applied` as work that is committed on a reviewer branch but ' +
      'not present in this checkout.';
    console.warn(`  !! ${mergeReport}`);
  }
  await cleanupReviewRound(prepared);
  return mergeReport;
}

/**
 * Run one milestone to closure (or to the iteration cap).
 *
 * Returns whether the boundary gate (`ah review milestone`) accepted it.
 */
export async function runMilestone(
  ctx: ImplementContext,
  milestone: Milestone,
  hooks: ModeHooks = {},
): Promise<boolean> {
  console.log(`== ${milestone.id}: ${milestone.name ?? ''}`.trimEnd());
  await markStarted(ctx, milestone);

  const templates = {
    implementation: readWorkflowTemplate(MILESTONE_TEMPLATES.implementation),
    coordination: readWorkflowTemplate(MILESTONE_TEMPLATES.coordination),
    supervision: readWorkflowTemplate(MILESTONE_TEMPLATES.supervision),
  };
  for (let iteration = 1; iteration <= ctx.maxIterations; iteration++) {
    const place = { workDir: ctx.workDir, milestoneId: String(milestone.id), iteration };
    const iterationDir = iterationDirOf(place);

    await runSession(
      `implement ${milestone.id} (iteration ${iteration})`,
      {
        role: 'implementation',
        agent: ctx.agent,
        prompt: implementationPrompt(templates.implementation, milestone, ctx.file, ctx.guidance),
        metadata: { milestoneId: milestone.id, phase: 'implementation', iteration },
      },
      ctx.sessionTimeoutMs,
    );

    await runSession(
      `coordinate ${milestone.id}`,
      {
        role: 'coordinator',
        agent: ctx.agent,
        prompt: coordinationPrompt(templates.coordination, milestone, ctx.file),
        metadata: { milestoneId: milestone.id, phase: 'coordination', iteration },
      },
      ctx.sessionTimeoutMs,
    );

    let action: SupervisorAction = 'NEW_REVIEW_ROUND';
    let decision: SupervisorDecision = { action };
    // A supervisor that keeps asking for another review round must not spin
    // forever; after the cap the milestone goes back to the implementer
    // (`reviewRoundOutcome`, the rule the shipped graph's step script applies).
    for (let reviewRound = 1; ; reviewRound++) {
      const reviewPaths = reviewReportPaths(place, ctx.reviewerCount);
      const mergeReport = await runReviewRound(ctx, milestone, {
        iteration,
        reviewRound,
        iterationDir,
        reviewPaths,
      });

      await runSession(
        `supervise ${milestone.id}`,
        {
          role: 'supervisor',
          agent: ctx.agent,
          prompt: supervisionPrompt(
            templates.supervision,
            milestone,
            reviewPaths,
            mergeReport,
            supervisorDecisionPath(place),
          ),
          metadata: { milestoneId: milestone.id, phase: 'supervision', iteration },
        },
        ctx.sessionTimeoutMs,
      );

      const read = readSupervisorDecision(path.join(iterationDir, 'supervisor.json'));
      console.log(supervisorLine(read));
      await recordMilestoneEntry('supervisor_decision', milestone.id, {
        iteration,
        reviewRound,
        action: read.action,
        ...(read.rationale ? { rationale: read.rationale } : {}),
      });
      const outcome = reviewRoundOutcome(read, reviewRound);
      if (outcome.exhausted) {
        console.warn(
          `  !! supervisor asked for ${MAX_REVIEW_ROUNDS} review rounds without deciding; re-implementing`,
        );
      }
      decision = outcome.decision;
      action = decision.action;
      if (!outcome.again) break;
    }

    if (action === 'COMPLETE') {
      // Closure runs the integrity gate; it refuses if the gates fail, and
      // that refusal is the loop's signal to keep working, not to force it.
      try {
        // `ah review milestone <id> [file]` — the milestone file is a
        // positional, not a flag. See MILESTONE_BOUNDARY_REVIEW above for why
        // the boundary is spelled `ah review` and not `ah milestone complete`.
        const gateReport = await runAh(['review', 'milestone', String(milestone.id), ctx.file]);
        // `runAh` PIPES the child's stdout, and the gate's transcript is where
        // it says WHICH check it ran and passed. Dropping it would leave the
        // campaign log with nothing but an exit code at the one point where a
        // milestone changes state.
        for (const line of gateReport.split('\n')) {
          if (line.trim()) console.log(`  | ${line.trimEnd()}`);
        }
        console.log(`  ${milestone.id} closed through the integrity gate.`);
        await recordMilestoneEntry('milestone_completed', milestone.id, {
          loop: ctx.loopMode,
          iterations: iteration,
        });
        return true;
      } catch (err) {
        console.warn(`  !! \`ah review milestone\` refused: ${(err as Error).message}`);
      }
    }

    if (hooks.afterIteration) {
      const next = await hooks.afterIteration(ctx, milestone, iteration, decision);
      if (next === 'stop') {
        console.log(`  ${milestone.id} stopped while still open.`);
        return false;
      }
    }
  }

  return false;
}

/**
 * Run the fixed loop over every selected milestone.
 *
 * Shared by `rigid` and `smart`; the mode supplies only its between-iteration
 * hooks. A milestone that does not close is a hard failure — a loop that
 * reported success over an unclosed milestone would make the plan lie.
 */
export async function runFixedLoop(ctx: ImplementContext, hooks: ModeHooks = {}): Promise<void> {
  if (ctx.selected.length === 0) {
    console.log('No pending milestones to implement.');
    return;
  }

  console.log(`Implementing ${ctx.selected.length} milestone(s) from ${ctx.file}\n`);

  for (const milestone of ctx.selected) {
    const closed = await runMilestone(ctx, milestone, hooks);
    if (!closed) {
      throw new Error(unclosedMilestoneMessage(milestone.id, ctx.maxIterations));
    }
  }

  console.log('\nAll selected milestones completed.');
}
