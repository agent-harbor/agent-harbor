/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The shipped graph templates of `ah implement --loop rigid|smart`
 * (`specs/Graph-Workflows.md` §"Loop modes and shipped graphs", milestone
 * GW5): the SAME fixed loop `./../milestone-execution.ts` runs, written as a
 * workflow graph the engine executes as a durable workflow run and the WebUI
 * can render.
 *
 * ```text
 * campaign (forEach milestone, one at a time)
 * └─ milestone-run
 *    ├─ start                      mark the milestone in_progress
 *    ├─ iterations (repeatUntil)   implement → audit → review → close
 *    │  ├─ prepare                 render this iteration's prompts
 *    │  ├─ implement   [implementation]
 *    │  ├─ audit       [coordinator]   the Auditor's verification accounting
 *    │  ├─ review (repeatUntil, at most MAX_REVIEW_ROUNDS rounds)
 *    │  │  ├─ reviewers-in-turn (forEach seat, one at a time, in place)
 *    │  │  │  └─ reviewer [reviewer]
 *    │  │  ├─ supervise  [supervisor]
 *    │  │  └─ decide                 read the supervisor's decision
 *    │  ├─ close                     the closure gate, when COMPLETE
 *    │  └─ (smart) manager-check → heartbeat-prompt → heartbeat [supervisor]
 *    │     and advance               apply the Manager's decision
 *    └─ finish                     a milestone left open fails the campaign
 * ```
 *
 * What the two modes preserve, by construction:
 *
 * - **Phase order and roles.** Implementation, then coordination (the role the
 *   Glossary now calls the Auditor, still launched as `coordinator` as the
 *   script loop launches it), then N reviewers ONE AT A TIME in the campaign's
 *   checkout (the default review strategy: in place, sequential — a
 *   `forEach` with `maxConcurrency: 1`), then the supervisor.
 * - **Decision points.** Rigid runs no decision agent beyond the supervisor;
 *   smart adds exactly one Manager heartbeat after an iteration that did not
 *   close the milestone, and nowhere else. No node authors anything.
 * - **Closure.** Only `ah review milestone`'s integrity gate closes a
 *   milestone (`close`), and a refusal sends the loop round again.
 * - **Prompts and LLM cost.** Every prompt is rendered by the step script from
 *   the same template texts with the same functions the script loop uses, so
 *   the same agents are asked the same things the same number of times.
 *
 * The templates are VERSIONED: `shipped-graphs.ts` writes each one, with its
 * layout, as a registry revision document (`ah-lib/workflows/graphs/`) pinned
 * by definition digest, and `ah-lib/tests/shipped-graphs.test.ts` fails when
 * the committed revision no longer matches what this module builds.
 */

import {
  condition,
  defineGraph,
  forEach,
  inputRef,
  literal,
  not,
  ref,
  repeatUntil,
  script,
  sequence,
  session,
  stateRef,
  type GraphNode,
  type WorkflowGraph,
} from '@agent-harbor/workflow-sdk';
import { MAX_REVIEW_ROUNDS } from '../milestone-loop-core.js';

/** The two fixed loop modes, each a shipped graph. */
export type FixedLoopMode = 'rigid' | 'smart';

/** The step script's asset path inside the template's asset root. */
export const STEPS_ASSET = 'implement-steps.mjs';

/**
 * The most iterations per milestone a shipped graph allows.
 *
 * A repeat's bound is part of its definition, so it is a constant here; the
 * campaign's own `--max-retries` (the run input `maxIterations`, at most this)
 * is what actually ends the loop — `close`/`advance` answer `done` on its last
 * iteration. A larger `--max-retries` is refused by the adapter up front.
 */
export const MAX_GRAPH_ITERATIONS = 100;

/** The registry name and revision of a mode's shipped graph. */
export function shippedGraphName(mode: FixedLoopMode): string {
  return `ah.implement.${mode}`;
}

/** The current revision of the shipped graphs; bumped with every change to them. */
export const SHIPPED_GRAPH_REVISION = '1';

const STRING = { type: 'string' } as const;
const BOOLEAN = { type: 'boolean' } as const;
const INTEGER = { type: 'integer' } as const;

/** An object schema whose every property is required: a port the next node reads. */
function record<P extends Record<string, unknown>>(properties: P) {
  return {
    type: 'object',
    properties,
    required: Object.keys(properties),
  } as const;
}

const DECISION = {
  type: 'object',
  properties: { action: STRING, rationale: STRING },
  required: ['action'],
} as const;

const MILESTONE = record({ id: STRING, name: STRING, status: STRING });

/** What a run of a shipped implement graph is started with. */
export const IMPLEMENT_INPUT_SCHEMA = {
  type: 'object',
  properties: {
    file: STRING,
    workDir: STRING,
    milestones: { type: 'array', items: MILESTONE, minItems: 1 },
    maxIterations: { type: 'integer', minimum: 1, maximum: MAX_GRAPH_ITERATIONS },
    reviewers: { type: 'integer', minimum: 1 },
    guidance: STRING,
    ahBinary: STRING,
    campaign: record({ loop: STRING, agent: STRING, milestoneStrategy: STRING }),
    templates: record({
      implementation: STRING,
      coordination: STRING,
      review: STRING,
      supervision: STRING,
      heartbeat: STRING,
      harness: STRING,
    }),
  },
  required: [
    'file',
    'workDir',
    'milestones',
    'maxIterations',
    'reviewers',
    'guidance',
    'ahBinary',
    'campaign',
    'templates',
  ],
} as const;

const START_OUTPUT = record({ marked: BOOLEAN, warning: STRING, recordWarning: STRING });
const PREPARE_OUTPUT = record({
  implementation: STRING,
  coordination: STRING,
  reviewers: {
    type: 'array',
    items: record({ key: STRING, number: INTEGER, prompt: STRING }),
  },
  supervisor: STRING,
  reviewFiles: { type: 'array', items: STRING },
  supervisorFile: STRING,
  heartbeatFile: STRING,
});
const DECIDE_OUTPUT = record({
  recordWarning: STRING,
  read: DECISION,
  decision: DECISION,
  action: STRING,
  again: BOOLEAN,
  exhausted: BOOLEAN,
  nextRound: INTEGER,
  summary: record({ fixes: INTEGER, blocking: INTEGER, warnings: INTEGER, unreadable: INTEGER }),
});
const CLOSE_OUTPUT = record({
  recordWarning: STRING,
  gate: record({ ran: BOOLEAN, passed: BOOLEAN, report: STRING, refusal: STRING }),
  closed: BOOLEAN,
  done: BOOLEAN,
  nextIteration: INTEGER,
});
const HEARTBEAT_PROMPT_OUTPUT = record({ prompt: STRING });
const ADVANCE_OUTPUT = record({
  heartbeat: BOOLEAN,
  decision: {
    type: 'object',
    properties: { action: STRING, guidance: STRING, reviewers: INTEGER, rationale: STRING },
    required: ['action'],
  },
  stop: BOOLEAN,
  steered: BOOLEAN,
  widened: BOOLEAN,
  guidance: STRING,
  reviewers: INTEGER,
  done: BOOLEAN,
  nextIteration: INTEGER,
});
const FINISH_OUTPUT = record({ closed: BOOLEAN });

/** A step of the step script, as a `script` node. */
function step<const S extends Record<string, unknown>>(
  id: string,
  name: string,
  description: string,
  input: Record<string, unknown>,
  outputSchema: S,
): GraphNode {
  return script(id, STEPS_ASSET, {
    description,
    input: { step: literal(name), ...input } as never,
    outputSchema: outputSchema as never,
  });
}

/** The session metadata both representations record for a phase. */
function phaseInput(phase: string, extra: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    milestoneId: ref('milestone.id'),
    phase: literal(phase),
    iteration: stateRef('iteration'),
    ...extra,
  } as Record<string, unknown>;
}

/**
 * Build a mode's shipped graph: its definition, layout and pinned step script.
 *
 * `assetRoot` is the directory holding `implement-steps.mjs` (the committed
 * bundle, `ah-lib/workflows/graphs/implement/`).
 */
export async function buildImplementGraph(
  mode: FixedLoopMode,
  assetRoot: string,
): Promise<WorkflowGraph> {
  const prepare = step(
    'prepare',
    'prepare',
    "Render this iteration's prompts from the campaign's templates and name its report files",
    {
      file: inputRef('file'),
      workDir: inputRef('workDir'),
      milestone: ref('milestone'),
      iteration: stateRef('iteration'),
      guidance: stateRef('guidance'),
      reviewers: stateRef('reviewers'),
      templates: inputRef('templates'),
    },
    PREPARE_OUTPUT,
  );

  const reviewRound = sequence('review-round', [
    forEach('reviewers-in-turn', {
      items: ref('prepare.reviewers'),
      // A reviewer's seat in the round: its key, number and prompt.
      as: 'seat',
      itemKey: 'key',
      // In place, one at a time: reviewers FIX what they find, and two of them
      // fixing in one checkout would corrupt each other's work.
      maxConcurrency: 1,
      body: session('reviewer', {
        role: 'reviewer',
        prompt: ref('seat.prompt'),
        input: phaseInput('review', { reviewer: ref('seat.number') }) as never,
      }),
    }),
    session('supervise', {
      role: 'supervisor',
      prompt: ref('prepare.supervisor'),
      input: phaseInput('supervision') as never,
    }),
    step(
      'decide',
      'decide',
      "Read and log the supervisor's decision; after the last allowed review round, re-implement",
      {
        milestone: ref('milestone'),
        iteration: stateRef('iteration'),
        supervisorFile: ref('prepare.supervisorFile'),
        reviewFiles: ref('prepare.reviewFiles'),
        round: stateRef('round'),
        ahBinary: inputRef('ahBinary'),
      },
      DECIDE_OUTPUT,
    ),
  ]);

  const close = step(
    'close',
    'close',
    'Run the closure gate (`ah review milestone`) when the supervisor recommends COMPLETE',
    {
      file: inputRef('file'),
      milestone: ref('milestone'),
      campaign: inputRef('campaign'),
      action: ref('decide.action'),
      ahBinary: inputRef('ahBinary'),
      iteration: stateRef('iteration'),
      maxIterations: inputRef('maxIterations'),
    },
    CLOSE_OUTPUT,
  );

  const iterationSteps: GraphNode[] = [
    prepare,
    session('implement', {
      role: 'implementation',
      prompt: ref('prepare.implementation'),
      input: phaseInput('implementation') as never,
    }),
    session('audit', {
      role: 'coordinator',
      prompt: ref('prepare.coordination'),
      input: phaseInput('coordination') as never,
    }),
    repeatUntil('review', {
      maxIterations: MAX_REVIEW_ROUNDS,
      carried: [{ name: 'round', initial: 1, next: ref('decide.nextRound') }],
      body: reviewRound,
      until: not(ref('decide.again')),
    }),
    close,
  ];

  // What the next iteration starts from. Rigid carries the campaign's
  // guidance and reviewer count unchanged; smart carries what the Manager's
  // decision left them as.
  let until = ref('close.done');
  let next = {
    iteration: ref('close.nextIteration'),
    guidance: stateRef('guidance'),
    reviewers: stateRef('reviewers'),
  };
  if (mode === 'smart') {
    iterationSteps.push(
      condition('manager-check', not(ref('close.closed')), {
        whenTrue: sequence('manager', [
          step(
            'heartbeat-prompt',
            'heartbeat-prompt',
            "Render the Manager's heartbeat prompt from the plan's outstanding work",
            {
              file: inputRef('file'),
              workDir: inputRef('workDir'),
              milestone: ref('milestone'),
              iteration: stateRef('iteration'),
              maxIterations: inputRef('maxIterations'),
              decision: ref('decide.decision'),
              template: inputRef('templates.heartbeat'),
            },
            HEARTBEAT_PROMPT_OUTPUT,
          ),
          session('heartbeat', {
            role: 'supervisor',
            prompt: ref('heartbeat-prompt.prompt'),
            input: phaseInput('heartbeat') as never,
          }),
        ]),
      }),
      step(
        'advance',
        'advance',
        "Apply the Manager's decision (steer, widen the review, or stop) to the next iteration",
        {
          closed: ref('close.closed'),
          heartbeatFile: ref('prepare.heartbeatFile'),
          iteration: stateRef('iteration'),
          maxIterations: inputRef('maxIterations'),
          guidance: stateRef('guidance'),
          reviewers: stateRef('reviewers'),
        },
        ADVANCE_OUTPUT,
      ),
    );
    until = ref('advance.done');
    next = {
      iteration: ref('advance.nextIteration'),
      guidance: ref('advance.guidance'),
      reviewers: ref('advance.reviewers'),
    };
  }

  const milestoneRun = sequence('milestone-run', [
    step(
      'start',
      'start',
      'Mark the milestone in_progress through the milestone-file writer and log that it started',
      {
        file: inputRef('file'),
        milestone: ref('milestone'),
        campaign: inputRef('campaign'),
        ahBinary: inputRef('ahBinary'),
      },
      START_OUTPUT,
    ),
    repeatUntil('iterations', {
      maxIterations: MAX_GRAPH_ITERATIONS,
      carried: [
        { name: 'iteration', initial: 1, next: next.iteration },
        { name: 'guidance', initial: inputRef('guidance'), next: next.guidance },
        { name: 'reviewers', initial: inputRef('reviewers'), next: next.reviewers },
      ],
      body: sequence('iteration-body', iterationSteps),
      until,
    }),
    step(
      'finish',
      'finish',
      'End the milestone; one the gate did not close fails the campaign',
      {
        milestone: ref('milestone'),
        closed: ref('close.closed'),
        maxIterations: inputRef('maxIterations'),
      },
      FINISH_OUTPUT,
    ),
  ]);

  return defineGraph({
    id: `ah-implement-${mode}`,
    description:
      mode === 'rigid'
        ? '`ah implement --loop rigid`: implementation, coordination, reviewers one at a time and ' +
          'the supervisor, per milestone, until the closure gate accepts it.'
        : '`ah implement --loop smart`: the rigid loop plus a Manager heartbeat after each ' +
          'iteration that did not close the milestone.',
    inputSchema: IMPLEMENT_INPUT_SCHEMA,
    body: forEach('campaign', {
      items: inputRef('milestones'),
      as: 'milestone',
      itemKey: 'id',
      // One milestone at a time, in plan order: a later milestone starts only
      // once the one before it closed (its `finish` succeeded).
      maxConcurrency: 1,
      body: milestoneRun,
    }),
    assetRoot,
    layout: layoutFor(mode),
  });
}

/**
 * The editor layout of a mode's graph: the phases top to bottom, the review
 * round and the Manager's branch to the side. Layout is not execution
 * identity; it is shipped so the WebUI renders the loop the way it reads.
 */
function layoutFor(mode: FixedLoopMode): { nodes: Record<string, { x: number; y: number }> } {
  const column = (x: number, ids: string[], y0 = 0) =>
    Object.fromEntries(ids.map((id, i) => [id, { x, y: y0 + i * 120 }]));
  return {
    nodes: {
      ...column(0, ['campaign', 'milestone-run', 'start', 'iterations', 'finish']),
      ...column(320, ['iteration-body', 'prepare', 'implement', 'audit', 'review', 'close']),
      ...column(640, ['review-round', 'reviewers-in-turn', 'reviewer', 'supervise', 'decide'], 480),
      ...(mode === 'smart'
        ? column(320, ['manager-check', 'manager', 'heartbeat-prompt', 'heartbeat', 'advance'], 720)
        : {}),
    },
  };
}
