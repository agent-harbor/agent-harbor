/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * What the smart implementation loop lets a Manager decide, and — more to the
 * point — what it does not.
 *
 * `smart` is a FIXED loop with judgement injected between iterations
 * (`specs/Public/Adaptive-Execution-Loops.milestones.org` line 19). The Manager
 * may keep it going, steer the next implementer turn, or widen the review; it
 * may not invent a step, shrink the review below what the operator asked for,
 * or close a milestone. Closure is `ah milestone complete` and only that.
 *
 * Separated from the loop script itself so these rules are testable: a loop
 * script runs on import, which makes anything defined inside one unreachable
 * from a test that is not willing to run the whole campaign.
 */

import * as fs from 'fs';
import { parseStatusFileFromPath } from '@agent-harbor/milestones-file';
import type { ImplementContext } from '../milestone-execution.js';

/** What the plan still records as outstanding for a milestone. */
export interface OutstandingWork {
  deliverables: string[];
  verification: string[];
}

/**
 * Re-read the plan for what is still open on a milestone.
 *
 * The Manager is mostly stateless by design: it is handed the plan's own record
 * of what is left rather than a transcript of the campaign, so its judgement is
 * reproducible from the milestone file. Re-read on every heartbeat — the
 * coordinator turn ticks deliverables, and a stale snapshot would ask the
 * Manager to judge work that is already done.
 *
 * Parsed with the SAME relaxation the campaign started under
 * (`implementContextFromArgs`). A stricter re-read here would throw partway
 * through a campaign the loop had already accepted the plan for: the run would
 * start, do an iteration's work, and then die on a missing `* Introduction`.
 * Whether prose sections are required is a decision for the entry point, taken
 * once — it must not be re-taken, differently, in the middle of the loop.
 */
export async function readOutstandingWork(
  file: string,
  milestoneId: string,
): Promise<OutstandingWork> {
  const plan = await parseStatusFileFromPath(file, { requireProseSections: false });
  const current = plan.milestones.find(m => m.id === milestoneId);
  return {
    deliverables: (current?.deliverables ?? []).filter(d => !d.completed).map(d => d.description),
    verification: (current?.verification ?? [])
      .filter(v => v.status !== 'passing')
      .map(v => `${v.testName} (${v.status})`),
  };
}

/** What the Manager may decide between iterations. */
export interface HeartbeatDecision {
  action: 'continue' | 'steer' | 'widen-review' | 'stop';
  guidance?: string;
  reviewers?: number;
  rationale?: string;
}

/**
 * The most reviewers a `widen-review` may reach.
 *
 * An unbounded reviewer count is a budget hole rather than a judgement: each
 * reviewer is a full agent session, and a Manager that answered "how many?" with
 * a large number would multiply the cost of every remaining iteration.
 */
export const WIDEN_REVIEW_CEILING = 4;

/**
 * Read the Manager's decision, defaulting to `continue`.
 *
 * A missing, unreadable or unrecognised decision means the loop keeps its shape
 * and runs another iteration. That is the safe default in both directions: it
 * cannot stop work the operator asked for, and it cannot claim anything, because
 * no `action` this function returns closes a milestone.
 */
export function readHeartbeatDecision(decisionPath: string): HeartbeatDecision {
  if (!fs.existsSync(decisionPath)) return { action: 'continue' };
  try {
    const parsed = JSON.parse(fs.readFileSync(decisionPath, 'utf8')) as HeartbeatDecision;
    if (
      parsed.action === 'continue' ||
      parsed.action === 'steer' ||
      parsed.action === 'widen-review' ||
      parsed.action === 'stop'
    ) {
      return parsed;
    }
  } catch {
    /* fall through */
  }
  return { action: 'continue' };
}

/**
 * Apply a decision to the campaign context and say whether the loop goes on.
 *
 * Mutates `ctx` because the next iteration reads its guidance and reviewer count
 * from exactly there — that is the whole mechanism by which a mostly-stateless
 * Manager influences a fixed loop.
 */
export function applyHeartbeatDecision(
  ctx: ImplementContext,
  decision: HeartbeatDecision,
): 'continue' | 'stop' {
  if (decision.action === 'stop') {
    // Ends the work; never claims it succeeded. The milestone keeps whatever
    // status the gate left it with, and the run is reported as failed.
    return 'stop';
  }

  if (decision.action === 'steer' && decision.guidance?.trim()) {
    ctx.guidance = decision.guidance.trim();
    console.log('  next implementer turn is steered by the Manager.');
  }

  if (decision.action === 'widen-review') {
    // A Manager may ask for MORE perspectives; it may not ask for fewer. Letting
    // it shrink the roster would let it walk a milestone past review by asking
    // for less of it — the one direction the count exists to prevent.
    const requested = Math.max(ctx.reviewerCount + 1, decision.reviewers ?? 0);
    const widened = Math.min(WIDEN_REVIEW_CEILING, requested);
    if (widened > ctx.reviewerCount) {
      ctx.reviewerCount = widened;
      console.log(`  reviewers widened to ${ctx.reviewerCount} for the next iteration.`);
    }
  }

  return 'continue';
}
