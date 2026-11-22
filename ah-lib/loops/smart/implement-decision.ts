/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * What the smart implementation loop lets a Manager decide, and — more to the
 * point — what it does not.
 *
 * `smart` is a FIXED loop with judgement injected between iterations
 * (`milestones/Adaptive-Execution-Loops.milestones.org` line 19). The Manager
 * may keep it going, steer the next implementer turn, or widen the review; it
 * may not invent a step, shrink the review below what the operator asked for,
 * or close a milestone. Closure is `ah milestone complete` and only that.
 *
 * The rules themselves live in `../milestone-loop-core.ts`, which the shipped
 * graph template of `smart` bundles into its step script, so the script loop
 * and the graph-backed loop apply one rule. This module adapts them to the
 * script loop's mutable campaign context.
 *
 * Separated from the loop script itself so these rules are testable: a loop
 * script runs on import, which makes anything defined inside one unreachable
 * from a test that is not willing to run the whole campaign.
 */

import type { ImplementContext } from '../milestone-execution.js';
import {
  WIDEN_REVIEW_CEILING,
  heartbeatEffectLines,
  nextHeartbeatState,
  readHeartbeatDecision,
  readOutstandingWork,
  type HeartbeatDecision,
  type OutstandingWork,
} from '../milestone-loop-core.js';

export {
  WIDEN_REVIEW_CEILING,
  readHeartbeatDecision,
  readOutstandingWork,
  type HeartbeatDecision,
  type OutstandingWork,
};

/**
 * Apply a decision to the campaign context and say whether the loop goes on.
 *
 * Mutates `ctx` because the next iteration reads its guidance and reviewer count
 * from exactly there — that is the whole mechanism by which a mostly-stateless
 * Manager influences a fixed loop. A `stop` ends the work and never claims it
 * succeeded: the milestone keeps whatever status the gate left it with, and the
 * run is reported as failed.
 */
export function applyHeartbeatDecision(
  ctx: ImplementContext,
  decision: HeartbeatDecision,
): 'continue' | 'stop' {
  const outcome = nextHeartbeatState(
    { guidance: ctx.guidance, reviewerCount: ctx.reviewerCount },
    decision,
  );
  ctx.guidance = outcome.state.guidance;
  ctx.reviewerCount = outcome.state.reviewerCount;
  for (const line of heartbeatEffectLines(outcome)) console.log(line);
  return outcome.next;
}
