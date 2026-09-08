/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The smart implementation loop — Axis A `smart`: "fixed loop + a mostly-
 * stateless Manager injecting judgment"
 * (`specs/Public/Adaptive-Execution-Loops.milestones.org` line 19), and its M4
 * deliverable, "run the fixed loop with Manager heartbeats supervising it".
 *
 * The loop shape is the rigid one and does not change: the Manager does not get
 * to invent steps, only to judge between them. After each implement → coordinate
 * → review → supervise iteration that did NOT close the milestone, the Manager
 * is asked what should be different about the next one — keep going, steer the
 * implementer, widen the review, or stop.
 *
 * **The closure gate has the final say, and only the gate can close a
 * milestone.** A Manager `stop` ends the work; it never certifies it, and a
 * Manager `continue` cannot get a milestone past `ah milestone complete`. That
 * is the same division `ah-lib/loops/smart/spec-refine.ts` makes between the
 * Manager and the convergence gate, and the reason `smart` is a fixed loop
 * rather than the supervisor-plus-relaunch campaign `agentic` runs.
 */

import * as path from 'path';
import {
  driverPromptFor,
  implementContextFromArgs,
  renderDryRun,
  runFixedLoop,
  type ImplementContext,
  type SupervisorDecision,
} from '../milestone-execution.js';
import { flagBool, parseArgs, renderWorkflowTemplate, runLoop, runSession } from '../utils.js';
import {
  applyHeartbeatDecision,
  readHeartbeatDecision,
  readOutstandingWork,
} from './implement-decision.js';

function bulletList(items: string[], empty: string): string {
  return items.length > 0 ? items.map(item => `- ${item}`).join('\n') : empty;
}

async function heartbeat(
  ctx: ImplementContext,
  milestone: { id: string; name?: string },
  iteration: number,
  decision: SupervisorDecision,
): Promise<'continue' | 'stop'> {
  const iterationDir = path.join(ctx.workDir, String(milestone.id), `iteration-${iteration}`);
  const decisionPath = path.join(iterationDir, 'heartbeat.json').split(path.sep).join('/');

  const outstanding = await readOutstandingWork(ctx.file, String(milestone.id));

  await runSession(
    `heartbeat after ${milestone.id} iteration ${iteration}`,
    {
      role: 'supervisor',
      agent: ctx.agent,
      prompt: renderWorkflowTemplate('milestone-execution/manager-heartbeat.md', {
        MILESTONE_ID: String(milestone.id),
        MILESTONE_FILE: ctx.file,
        ITERATION: String(iteration),
        MAX_ITERATIONS: String(ctx.maxIterations),
        SUPERVISOR_ACTION: decision.action,
        SUPERVISOR_RATIONALE: decision.rationale ? ` — ${decision.rationale}` : '',
        OUTSTANDING_DELIVERABLES: bulletList(
          outstanding.deliverables,
          '(every deliverable is ticked)',
        ),
        OUTSTANDING_VERIFICATION: bulletList(
          outstanding.verification,
          '(every criterion is passing)',
        ),
        OUTPUT_PATH: decisionPath,
      }),
      metadata: { milestoneId: milestone.id, phase: 'heartbeat', iteration },
    },
    ctx.sessionTimeoutMs,
  );

  const heartbeatDecision = readHeartbeatDecision(path.join(iterationDir, 'heartbeat.json'));
  console.log(
    `  manager: ${heartbeatDecision.action}${
      heartbeatDecision.rationale ? ` — ${heartbeatDecision.rationale}` : ''
    }`,
  );
  return applyHeartbeatDecision(ctx, heartbeatDecision);
}

async function executeLoop(): Promise<void> {
  const args = parseArgs();
  const ctx = await implementContextFromArgs(args);
  ctx.loopMode = 'smart';

  if (ctx.selected.length === 0) {
    console.log('No pending milestones to implement.');
    return;
  }

  if (flagBool(args, 'dry-run')) {
    renderDryRun(ctx, driverPromptFor(ctx));
    return;
  }

  await runFixedLoop(ctx, { afterIteration: heartbeat });
}

runLoop('smart implement loop', executeLoop);
