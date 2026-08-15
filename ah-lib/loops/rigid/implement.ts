/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The rigid implementation loop — Axis A `rigid`, "dev-hardcoded phases"
 * (`specs/Public/Adaptive-Execution-Loops.milestones.org` line 19), and the
 * PLANNING strategy from `specs/Public/Task-Orchestration-SDK.md` §"Loop driver
 * patterns":
 *
 *   read the milestone file, then for each selected milestone
 *     implementation → coordinator → N reviewers in parallel → supervisor
 *
 * The supervisor decides CONTINUE / NEW_REVIEW_ROUND / COMPLETE and the loop
 * acts on that decision. Nothing is injected between iterations — that is the
 * whole difference from `smart`, which shares this body (see
 * `ah-lib/loops/milestone-execution.ts`) and adds a Manager heartbeat.
 *
 * Milestone closure never trusts a hand-edited `:status:` — it goes through
 * `ah milestone complete`, which runs `ah lint` and the `ah milestone check`
 * gates first (`Adaptive-Execution-Loops.milestones.org` M2).
 */

import {
  driverPromptFor,
  implementContextFromArgs,
  renderDryRun,
  runFixedLoop,
} from '../milestone-execution.js';
import { flagBool, parseArgs, runLoop } from '../utils.js';

async function executeLoop(): Promise<void> {
  const args = parseArgs();
  const ctx = await implementContextFromArgs(args);

  // Checked before the dry-run branch, as the native preview did: a plan whose
  // milestones are all closed has no execution plan to show.
  if (ctx.selected.length === 0) {
    console.log('No pending milestones to implement.');
    return;
  }

  if (flagBool(args, 'dry-run')) {
    renderDryRun(ctx, driverPromptFor(ctx));
    return;
  }

  await runFixedLoop(ctx);
}

runLoop('rigid implement loop', executeLoop);
