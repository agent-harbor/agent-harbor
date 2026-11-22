/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The step script of `ah implement`'s shipped graph templates
 * (`specs/Graph-Workflows.md` §"Loop modes and shipped graphs", milestone
 * GW5).
 *
 * The rigid and smart loops are workflow GRAPHS: their phases are session
 * nodes the engine launches, their review rounds and iterations are
 * `repeatUntil` nodes, the per-milestone campaign a serial `forEach`, the
 * Manager's heartbeat a `condition`. What a graph's expression vocabulary
 * cannot do — render a prompt template, read the decision file a supervisor
 * wrote, run the closure gate, re-read the plan — is done by this script, run
 * as `script` nodes of the same graph, one STEP per node (`input.step`). It is
 * an opaque node by design: the graph shows which step ran with which inputs
 * and what it answered; the step's internals are plain code.
 *
 * Every rule a step applies is the script loop's own, imported from
 * `../milestone-loop-core.ts` — the prompts, the defaults of an unreadable
 * decision, the review-round cap, the Manager's bounds — so the two
 * representations cannot disagree. The script is BUNDLED (with that module and
 * the milestone-file parser/writer) into one file pinned by digest in the
 * shipped revision (`ah-lib/workflows/graphs/`), because a script node runs as
 * a contained process in the task's workspace with nothing but `node` on its
 * `PATH`: no `node_modules`, no SDK credential, no provider key.
 *
 * Protocol (`crates/ah-rest-server/src/operation_execution.rs`): the input is
 * the JSON file `AH_OPERATION_INPUT` names, the result the JSON written to
 * `AH_OPERATION_OUTPUT`; stdout and stderr are log data. A step that throws
 * exits 1 and its operation fails — which is how `finish` stops a campaign
 * whose milestone did not close, exactly as the script loop's `throw` does.
 */

import { spawnSync } from 'child_process';
import * as fs from 'fs';
import * as path from 'path';
import { setMilestoneStatusInFile } from '@agent-harbor/milestones-file';
import {
  IN_PLACE_MERGE_REPORT,
  coordinationPrompt,
  heartbeatDecisionPath,
  heartbeatPrompt,
  implementationPrompt,
  iterationDir,
  nextHeartbeatState,
  readHeartbeatDecision,
  readOutstandingWork,
  readSupervisorDecision,
  reviewReportPaths,
  reviewRoundOutcome,
  reviewerPrompt,
  summarizeReviewRound,
  supervisionPrompt,
  supervisorDecisionPath,
  unclosedMilestoneMessage,
  type HeartbeatDecision,
  type ReviewRoundSummary,
  type SupervisorDecision,
} from '../milestone-loop-core.js';

/** The milestone a step works on, as the run's input lists it. */
export interface StepMilestone {
  id: string;
  name: string;
  status: string;
}

/** The prompt template texts a run is started with (resolved by the adapter). */
export interface StepTemplates {
  implementation: string;
  coordination: string;
  review: string;
  supervision: string;
  heartbeat: string;
  harness: string;
}

/** Who is running the campaign, as the milestone log records it. */
export interface StepCampaign {
  loop: string;
  agent: string;
  milestoneStrategy: string;
}

/** `start`: mark the milestone as being worked on, and log that it started. */
export interface StartInput {
  step: 'start';
  file: string;
  milestone: StepMilestone;
  campaign: StepCampaign;
  ahBinary: string;
}

/** `prepare`: render one iteration's prompts and name its artifacts. */
export interface PrepareInput {
  step: 'prepare';
  file: string;
  workDir: string;
  milestone: StepMilestone;
  iteration: number;
  guidance: string;
  reviewers: number;
  templates: StepTemplates;
}

/** `decide`: read a review round's decision, and log it. */
export interface DecideInput {
  step: 'decide';
  milestone: StepMilestone;
  iteration: number;
  supervisorFile: string;
  reviewFiles: string[];
  round: number;
  ahBinary: string;
}

/** `close`: run the closure gate when the supervisor recommended it, and log a closure. */
export interface CloseInput {
  step: 'close';
  file: string;
  milestone: StepMilestone;
  campaign: StepCampaign;
  action: string;
  ahBinary: string;
  iteration: number;
  maxIterations: number;
}

/** `heartbeat-prompt`: render the smart Manager's prompt. */
export interface HeartbeatPromptInput {
  step: 'heartbeat-prompt';
  file: string;
  workDir: string;
  milestone: StepMilestone;
  iteration: number;
  maxIterations: number;
  decision: SupervisorDecision;
  template: string;
}

/** `advance`: apply the smart Manager's decision and decide whether to go on. */
export interface AdvanceInput {
  step: 'advance';
  closed: boolean;
  heartbeatFile: string;
  iteration: number;
  maxIterations: number;
  guidance: string;
  reviewers: number;
}

/** `finish`: end the milestone's campaign; a milestone left open fails it. */
export interface FinishInput {
  step: 'finish';
  milestone: StepMilestone;
  closed: boolean;
  maxIterations: number;
}

export type StepInput =
  | StartInput
  | PrepareInput
  | DecideInput
  | CloseInput
  | HeartbeatPromptInput
  | AdvanceInput
  | FinishInput;

/** What the closure gate did. */
export interface GateOutcome {
  ran: boolean;
  passed: boolean;
  /** The gate's own transcript (stdout), when it passed. */
  report: string;
  /** Why it refused, when it did. */
  refusal: string;
}

/**
 * Run the closure gate, `ah review milestone <id> <file>`, as the script loop
 * does (`runAh` in `../ask.ts`): its stdout is the transcript, a non-zero exit
 * a refusal — which keeps the loop working and never forces the flip.
 */
export function runGate(ahBinary: string, milestoneId: string, file: string): GateOutcome {
  const args = ['review', 'milestone', String(milestoneId), file];
  const child = spawnSync(ahBinary, args, {
    encoding: 'utf8',
    stdio: ['ignore', 'pipe', 'pipe'],
    maxBuffer: 16 * 1024 * 1024,
  });
  // The gate's diagnostics are log data, kept on this execution's log.
  if (child.stderr) process.stderr.write(child.stderr);
  if (child.error) {
    return {
      ran: true,
      passed: false,
      report: '',
      refusal: `failed to run \`${ahBinary} ${args.join(' ')}\`: ${child.error.message}`,
    };
  }
  const code = child.status ?? 1;
  if (code !== 0) {
    return {
      ran: true,
      passed: false,
      report: '',
      refusal: `\`ah ${args.join(' ')}\` exited ${code}`,
    };
  }
  return { ran: true, passed: true, report: child.stdout ?? '', refusal: '' };
}

/** The milestone log's entry types a step records. */
export type EntryType = 'milestone_started' | 'milestone_completed' | 'supervisor_decision';

/**
 * Append one typed entry to the milestone's log, through `ah milestone
 * record` — the server's own writer of `appendMilestoneEntry`'s format, run
 * here because a script node holds no SDK credential to reach the route.
 *
 * Best-effort, as the script loop's `recordMilestoneEntry` is: the entry is an
 * audit record of work already done, so a failure is reported (the returned
 * warning, which the adapter prints) and never discards the work. Recorded IN
 * the run, at the point the script loop records it, so the plan an agent reads
 * next already carries it — and a run whose adapter went away still keeps its
 * audit trail.
 */
export function recordEntry(
  ahBinary: string,
  entryType: EntryType,
  milestoneId: string,
  payload: Record<string, unknown>,
): string {
  const args = [
    'milestone',
    'record',
    String(milestoneId),
    '--type',
    entryType,
    '--payload',
    JSON.stringify(payload),
  ];
  const child = spawnSync(ahBinary, args, { encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] });
  if (child.stdout) process.stdout.write(child.stdout);
  if (child.stderr) process.stderr.write(child.stderr);
  const failure = child.error
    ? child.error.message
    : child.status === 0
      ? ''
      : `\`ah milestone record\` exited ${child.status ?? 1}`;
  return failure ? `could not record ${entryType} for ${milestoneId}: ${failure}` : '';
}

/** What a step reaches outside its own files: the gate and the milestone log. */
export interface StepTools {
  gate: (ahBinary: string, milestoneId: string, file: string) => GateOutcome;
  record: (
    ahBinary: string,
    entryType: EntryType,
    milestoneId: string,
    payload: Record<string, unknown>,
  ) => string;
}

const REAL_TOOLS: StepTools = { gate: runGate, record: recordEntry };

/** Run one step and return its result document. */
export async function runStep(
  input: StepInput,
  tools: Partial<StepTools> = {},
): Promise<Record<string, unknown>> {
  const { gate, record } = { ...REAL_TOOLS, ...tools };
  switch (input.step) {
    case 'start': {
      // Starting work is not a claim about work, so it needs no gate; the
      // write goes through the toolchain's one milestone-file writer. A failed
      // write is reported, not fatal — as in the script loop.
      let marked = false;
      let warning = '';
      if (input.milestone.status !== 'in_progress') {
        try {
          await setMilestoneStatusInFile(input.file, input.milestone.id, 'in_progress');
          marked = true;
        } catch (err) {
          warning = `could not mark ${input.milestone.id} in_progress: ${(err as Error).message}`;
        }
      }
      const recordWarning = record(input.ahBinary, 'milestone_started', input.milestone.id, {
        loop: input.campaign.loop,
        agent: input.campaign.agent,
        milestoneStrategy: input.campaign.milestoneStrategy,
      });
      return { marked, warning, recordWarning };
    }
    case 'prepare': {
      const place = {
        workDir: input.workDir,
        milestoneId: input.milestone.id,
        iteration: input.iteration,
      };
      const reviewPaths = reviewReportPaths(place, input.reviewers);
      const t = input.templates;
      return {
        implementation: implementationPrompt(
          t.implementation,
          input.milestone,
          input.file,
          input.guidance,
        ),
        coordination: coordinationPrompt(t.coordination, input.milestone, input.file),
        // In place, one at a time (the default review strategy): no reviewer
        // works in a workspace of its own, so none gets a branch briefing.
        reviewers: reviewPaths.map((reportPath, i) => ({
          key: `reviewer-${i + 1}`,
          number: i + 1,
          prompt: reviewerPrompt(
            t.harness,
            t.review,
            input.milestone,
            input.file,
            i,
            reportPath,
            '',
          ),
        })),
        supervisor: supervisionPrompt(
          t.supervision,
          input.milestone,
          reviewPaths,
          IN_PLACE_MERGE_REPORT,
          supervisorDecisionPath(place),
        ),
        reviewFiles: reviewPaths.map(p => path.resolve(p)),
        supervisorFile: path.join(iterationDir(place), 'supervisor.json'),
        heartbeatFile: path.join(iterationDir(place), 'heartbeat.json'),
      };
    }
    case 'decide': {
      const read = readSupervisorDecision(input.supervisorFile);
      const outcome = reviewRoundOutcome(read, input.round);
      const summary: ReviewRoundSummary = summarizeReviewRound(input.reviewFiles);
      // The supervisor's own decision is what the log records, before the
      // review-round cap turns a last NEW_REVIEW_ROUND into CONTINUE.
      const recordWarning = record(input.ahBinary, 'supervisor_decision', input.milestone.id, {
        iteration: input.iteration,
        reviewRound: input.round,
        action: read.action,
        ...(read.rationale ? { rationale: read.rationale } : {}),
      });
      return {
        recordWarning,
        read: decisionDocument(read),
        decision: decisionDocument(outcome.decision),
        action: outcome.decision.action,
        again: outcome.again,
        exhausted: outcome.exhausted,
        nextRound: input.round + 1,
        summary,
      };
    }
    case 'close': {
      const outcome: GateOutcome =
        input.action === 'COMPLETE'
          ? gate(input.ahBinary, input.milestone.id, input.file)
          : { ran: false, passed: false, report: '', refusal: '' };
      const closed = outcome.passed;
      const recordWarning = closed
        ? record(input.ahBinary, 'milestone_completed', input.milestone.id, {
            loop: input.campaign.loop,
            iterations: input.iteration,
          })
        : '';
      return {
        recordWarning,
        gate: outcome,
        closed,
        done: closed || input.iteration >= input.maxIterations,
        nextIteration: input.iteration + 1,
      };
    }
    case 'heartbeat-prompt': {
      const place = {
        workDir: input.workDir,
        milestoneId: input.milestone.id,
        iteration: input.iteration,
      };
      const outstanding = await readOutstandingWork(input.file, input.milestone.id);
      return {
        prompt: heartbeatPrompt(
          input.template,
          input.milestone,
          input.file,
          input.iteration,
          input.maxIterations,
          input.decision,
          outstanding,
          heartbeatDecisionPath(place),
        ),
      };
    }
    case 'advance': {
      const state = { guidance: input.guidance, reviewerCount: input.reviewers };
      const last = input.iteration >= input.maxIterations;
      if (input.closed) {
        // No heartbeat ran: the iteration closed the milestone.
        return {
          heartbeat: false,
          decision: { action: 'continue' },
          stop: false,
          steered: false,
          widened: false,
          guidance: state.guidance,
          reviewers: state.reviewerCount,
          done: true,
          nextIteration: input.iteration + 1,
        };
      }
      const decision: HeartbeatDecision = readHeartbeatDecision(input.heartbeatFile);
      const outcome = nextHeartbeatState(state, decision);
      return {
        heartbeat: true,
        decision: heartbeatDocument(decision),
        stop: outcome.next === 'stop',
        steered: outcome.steered,
        widened: outcome.widened,
        guidance: outcome.state.guidance,
        reviewers: outcome.state.reviewerCount,
        done: outcome.next === 'stop' || last,
        nextIteration: input.iteration + 1,
      };
    }
    case 'finish': {
      if (!input.closed)
        throw new Error(unclosedMilestoneMessage(input.milestone.id, input.maxIterations));
      return { closed: true };
    }
    default: {
      const unknown: never = input;
      throw new Error(`unknown step: ${JSON.stringify((unknown as { step?: unknown }).step)}`);
    }
  }
}

/** A supervisor decision as a result document: `rationale` only when there is one. */
function decisionDocument(decision: SupervisorDecision): Record<string, unknown> {
  return decision.rationale
    ? { action: decision.action, rationale: decision.rationale }
    : { action: decision.action };
}

/** A Manager decision as a result document, keeping only the fields it may carry. */
function heartbeatDocument(decision: HeartbeatDecision): Record<string, unknown> {
  const out: Record<string, unknown> = { action: decision.action };
  if (typeof decision.guidance === 'string') out['guidance'] = decision.guidance;
  if (typeof decision.reviewers === 'number' && Number.isFinite(decision.reviewers)) {
    out['reviewers'] = decision.reviewers;
  }
  if (typeof decision.rationale === 'string') out['rationale'] = decision.rationale;
  return out;
}

/** The entry point a script node runs: input file in, result file out. */
export async function main(env: NodeJS.ProcessEnv = process.env): Promise<void> {
  const inputPath = env['AH_OPERATION_INPUT'];
  const outputPath = env['AH_OPERATION_OUTPUT'];
  if (!inputPath || !outputPath) {
    throw new Error(
      "AH_OPERATION_INPUT and AH_OPERATION_OUTPUT must name the step's input and result files",
    );
  }
  const input = JSON.parse(fs.readFileSync(inputPath, 'utf8')) as StepInput;
  const result = await runStep(input);
  fs.writeFileSync(outputPath, JSON.stringify(result));
}
