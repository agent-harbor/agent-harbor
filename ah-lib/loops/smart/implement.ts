/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The smart implementation loop — Axis A `smart`: "fixed loop + a mostly-
 * stateless Manager injecting judgment"
 * (`milestones/Adaptive-Execution-Loops.milestones.org` line 19), and its M4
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
import {
  MILESTONE_TEMPLATES,
  heartbeatDecisionPath,
  heartbeatLine,
  heartbeatPrompt,
  iterationDir,
} from '../milestone-loop-core.js';
import { flagBool, parseArgs, readWorkflowTemplate, runLoop, runSession } from '../utils.js';
import {
  applyHeartbeatDecision,
  readHeartbeatDecision,
  readOutstandingWork,
} from './implement-decision.js';

async function heartbeat(
  ctx: ImplementContext,
  milestone: { id: string; name?: string },
  iteration: number,
  decision: SupervisorDecision,
): Promise<'continue' | 'stop'> {
  const place = { workDir: ctx.workDir, milestoneId: String(milestone.id), iteration };
  const outstanding = await readOutstandingWork(ctx.file, String(milestone.id));

  await runSession(
    `heartbeat after ${milestone.id} iteration ${iteration}`,
    {
      role: 'supervisor',
      agent: ctx.agent,
      // The same prompt the shipped `smart` graph's heartbeat node is given
      // (`../milestone-loop-core.ts`).
      prompt: heartbeatPrompt(
        readWorkflowTemplate(MILESTONE_TEMPLATES.heartbeat),
        milestone,
        ctx.file,
        iteration,
        ctx.maxIterations,
        decision,
        outstanding,
        heartbeatDecisionPath(place),
      ),
      metadata: { milestoneId: milestone.id, phase: 'heartbeat', iteration },
    },
    ctx.sessionTimeoutMs,
  );

  const heartbeatDecision = readHeartbeatDecision(path.join(iterationDir(place), 'heartbeat.json'));
  console.log(heartbeatLine(heartbeatDecision));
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
