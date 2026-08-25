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
 * stop. That is Axis A as `specs/Public/Adaptive-Execution-Loops.milestones.org`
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
 *    (`specs/Public/Task-Orchestration-SDK.md` §appendMilestoneEntry), so the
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
 * **A phase is not a pure function of its inputs.** `runSessionsConcurrently`
 * fans the reviewers out into ONE shared working copy. They are safe to overlap
 * only because each is told to write to its own `review-<n>.json` and none of
 * them edits the tree — a reviewer that also applied its findings would corrupt
 * its sibling's, and the graph-shaped version of this loop would need an edge
 * between them even though neither reads the other's result. The absence of a
 * data dependency is not the absence of interference.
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
  renderWorkflowTemplate,
  requireNamedAgent,
  runSession,
  runSessionsConcurrently,
  type ParsedArgs,
} from './utils.js';
import { guidanceSection, runAh } from './refinement.js';

/** Distinct lenses handed to the independent reviewers of a milestone. */
export const REVIEW_LENSES = ['correctness and completeness', 'design, risk and maintainability'];

/** Implement→review cycles per milestone before the loop gives up on it. */
export const DEFAULT_MAX_ITERATIONS = 5;
/** Independent reviewers per review round. */
export const DEFAULT_REVIEWERS = 2;
/** Consecutive `NEW_REVIEW_ROUND` decisions tolerated before re-implementing. */
export const MAX_REVIEW_ROUNDS = 3;

/** What the supervisor may decide after a review round. */
export type SupervisorAction = 'CONTINUE' | 'NEW_REVIEW_ROUND' | 'COMPLETE';

export interface SupervisorDecision {
  action: SupervisorAction;
  rationale?: string;
}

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
  /** Axis A, for the banner and the Manager's context. */
  loopMode: string;
  /** Axis B, as the CLI resolved it. */
  milestoneStrategy: string;
  agent: string;
  model?: string;
  workingCopy: string;
  noSandbox: boolean;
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
    loopMode: flagString(args, 'loop', 'rigid'),
    milestoneStrategy: flagString(args, 'milestone-strategy', 'single'),
    // NAMED, never defaulted: see `requireNamedAgent`. Every phase of the
    // campaign — implementation, coordination, both reviewer lenses and the
    // supervisor — is spawned with `ctx.agent`, so one silent default here
    // decided the agent for the entire run.
    agent: requireNamedAgent(args, '`ah implement`'),
    ...(model ? { model } : {}),
    workingCopy: flagString(args, 'working-copy', 'in-place'),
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
  console.log(`Working copy mode: ${ctx.workingCopy}`);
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
  return renderWorkflowTemplate('milestone-execution/implementation.md', {
    MILESTONE_ID: String(first?.id ?? ''),
    MILESTONE_NAME: first?.name ?? '',
    MILESTONE_FILE: ctx.file,
    GUIDANCE: guidanceSection(ctx.guidance),
  });
}

function readDecision(decisionPath: string): SupervisorDecision {
  if (!fs.existsSync(decisionPath)) return { action: 'CONTINUE' };
  try {
    const parsed = JSON.parse(fs.readFileSync(decisionPath, 'utf8')) as {
      action?: string;
      rationale?: string;
    };
    const action = String(parsed.action ?? '').toUpperCase();
    if (action === 'COMPLETE' || action === 'NEW_REVIEW_ROUND' || action === 'CONTINUE') {
      return parsed.rationale ? { action, rationale: parsed.rationale } : { action };
    }
  } catch {
    /* fall through */
  }
  return { action: 'CONTINUE' };
}

/**
 * Append one typed entry to the milestone log through the SDK.
 *
 * Best-effort by design. The entry is an audit record of work that has already
 * happened; a bookkeeping failure — a daemon that went away, a task whose
 * workspace holds no plan file — must not discard the work or stop the campaign.
 * It is loud on stderr instead, because a missing entry is a gap in the trail.
 */
async function record(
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
  await record('milestone_started', milestone.id, {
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
  const milestoneDir = path.join(ctx.workDir, String(milestone.id));
  await markStarted(ctx, milestone);

  for (let iteration = 1; iteration <= ctx.maxIterations; iteration++) {
    const iterationDir = path.join(milestoneDir, `iteration-${iteration}`);
    const posixIterationDir = iterationDir.split(path.sep).join('/');

    await runSession(`implement ${milestone.id} (iteration ${iteration})`, {
      role: 'implementation',
      agent: ctx.agent,
      prompt: renderWorkflowTemplate('milestone-execution/implementation.md', {
        MILESTONE_ID: String(milestone.id),
        MILESTONE_NAME: milestone.name ?? '',
        MILESTONE_FILE: ctx.file,
        GUIDANCE: guidanceSection(ctx.guidance),
      }),
      metadata: { milestoneId: milestone.id, phase: 'implementation', iteration },
    });

    await runSession(`coordinate ${milestone.id}`, {
      role: 'coordinator',
      agent: ctx.agent,
      prompt: renderWorkflowTemplate('milestone-execution/coordination.md', {
        MILESTONE_ID: String(milestone.id),
        MILESTONE_FILE: ctx.file,
      }),
      metadata: { milestoneId: milestone.id, phase: 'coordination', iteration },
    });

    let action: SupervisorAction = 'NEW_REVIEW_ROUND';
    let decision: SupervisorDecision = { action };
    // A supervisor that keeps asking for another review round must not spin
    // forever; after the cap the milestone goes back to the implementer.
    for (let reviewRound = 1; action === 'NEW_REVIEW_ROUND'; reviewRound++) {
      if (reviewRound > MAX_REVIEW_ROUNDS) {
        console.warn(
          `  !! supervisor asked for ${MAX_REVIEW_ROUNDS} review rounds without deciding; re-implementing`,
        );
        action = 'CONTINUE';
        decision = { action };
        break;
      }
      const reviewPaths = Array.from({ length: ctx.reviewerCount }, (_, i) =>
        path.posix.join(posixIterationDir, `review-${i + 1}.json`),
      );

      await runSessionsConcurrently(
        reviewPaths.map((outPath, i) => ({
          label: `review ${milestone.id} (${i + 1}/${ctx.reviewerCount})`,
          request: {
            role: 'reviewer' as const,
            agent: ctx.agent,
            prompt: renderWorkflowTemplate('milestone-execution/review.md', {
              MILESTONE_ID: String(milestone.id),
              MILESTONE_FILE: ctx.file,
              REVIEW_LENS: REVIEW_LENSES[i % REVIEW_LENSES.length],
              OUTPUT_PATH: outPath,
            }),
            metadata: { milestoneId: milestone.id, phase: 'review', iteration, reviewer: i + 1 },
          },
        })),
      );

      const decisionPath = path.posix.join(posixIterationDir, 'supervisor.json');
      await runSession(`supervise ${milestone.id}`, {
        role: 'supervisor',
        agent: ctx.agent,
        prompt: renderWorkflowTemplate('milestone-execution/supervision.md', {
          MILESTONE_ID: String(milestone.id),
          REVIEW_PATHS: reviewPaths.map(p => `- \`${p}\``).join('\n'),
          OUTPUT_PATH: decisionPath,
        }),
        metadata: { milestoneId: milestone.id, phase: 'supervision', iteration },
      });

      decision = readDecision(path.join(iterationDir, 'supervisor.json'));
      console.log(
        `  supervisor: ${decision.action}${decision.rationale ? ` — ${decision.rationale}` : ''}`,
      );
      await record('supervisor_decision', milestone.id, {
        iteration,
        reviewRound,
        action: decision.action,
        ...(decision.rationale ? { rationale: decision.rationale } : {}),
      });
      action = decision.action;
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
        await record('milestone_completed', milestone.id, {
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
      throw new Error(
        `Milestone ${milestone.id} did not close after ${ctx.maxIterations} iteration(s).`,
      );
    }
  }

  console.log('\nAll selected milestones completed.');
}
