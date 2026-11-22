/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The graph-backed command adapter of `ah implement --loop rigid|smart`
 * (`ah implement --graph`; `specs/Graph-Workflows.md` §"Loop modes and
 * shipped graphs", milestone GW5).
 *
 * It runs the SAME campaign the script loops (`../rigid/implement.ts`,
 * `../smart/implement.ts`) run, as the mode's versioned shipped graph
 * (`./implement-graph.ts`, committed under `ah-lib/workflows/graphs/`) started
 * as ONE durable workflow run on the campaign's task: the engine launches the
 * phases' sessions, runs the step script's nodes and the closure gate, and
 * keeps going whether or not this process is still reading. This process
 * only prepares the run's input — the selected milestones, the operator's
 * knobs, the prompt template texts resolved through the ah-lib overlay order —
 * and then follows the run (`./run-follower.ts`), printing the campaign log
 * the script loop prints. The run's own steps record the milestone log
 * entries the script loop records.
 *
 * The script loops are RETAINED beside it (the GW5 deliverable "retain legacy
 * command adapters until behavioral parity is verified"), and they remain the
 * only adapter for what a shipped graph does not express: an isolated review
 * working copy (`--working-copy` other than `in-place`), concurrent in-place
 * reviewers (`--review-jobs`) and a per-session deadline (`--timeout`). Those
 * are refused here, before anything is started, rather than silently run
 * differently.
 */

import { sdk, type WorkflowRunView } from '@agent-harbor/sdk';
import { runAh } from '../ask.js';
import {
  driverPromptFor,
  implementContextFromArgs,
  renderDryRun,
  type ImplementContext,
} from '../milestone-execution.js';
import { flagBool, parseArgs, runLoop } from '../utils.js';
import { fixedLoopMode, refuseUnsupported, resolveAhBinary, runInput } from './adapter.js';
import { type FixedLoopMode } from './implement-graph.js';
import { RunFollower, type FollowerEffect } from './run-follower.js';
import { loadShippedGraph, type ShippedGraph } from './shipped-graphs.js';

/** How often the adapter reads the run it follows. */
const FOLLOW_INTERVAL_MS = 1000;

async function apply(ctx: ImplementContext, effects: FollowerEffect[]): Promise<void> {
  for (const effect of effects) {
    if (effect.kind === 'log') console.log(effect.line);
    else if (effect.kind === 'warn') console.warn(effect.line);
    else await announceLanded(ctx, effect.milestoneId);
  }
}

/**
 * Announce a milestone the run's gate closed to whoever launched the campaign.
 *
 * In the script loop the gate announces it (`workflow.milestone_landed`)
 * from the loop's own environment, which names the launching session. The
 * graph's gate runs in a script node, whose environment names nobody, so the
 * announcement is made here, from that same environment, by
 * `ah milestone announce` — the command that exists for a workflow whose
 * gate could not announce. Best-effort, like the gate's.
 */
async function announceLanded(ctx: ImplementContext, milestoneId: string): Promise<void> {
  try {
    await runAh(['milestone', 'announce', milestoneId, ctx.file]);
  } catch (err) {
    console.warn(`  !! could not announce ${milestoneId}: ${(err as Error).message}`);
  }
}

function settled(view: WorkflowRunView): boolean {
  return ['succeeded', 'failed', 'cancelled', 'blocked'].includes(view.run.status);
}

/** Start the shipped graph's run and follow it to its end. */
export async function runShippedGraph(
  ctx: ImplementContext,
  mode: FixedLoopMode,
  shipped: ShippedGraph,
): Promise<void> {
  const { revision } = shipped;
  console.log(`Implementing ${ctx.selected.length} milestone(s) from ${ctx.file}\n`);
  console.log(
    `Running the shipped ${mode} graph ${revision.name}@${revision.revision} ` +
      `(${revision.definitionDigest})`,
  );
  const started = await sdk.startWorkflowRun(
    { definition: revision.definition, assets: shipped.assets },
    { key: `implement-${mode}`, input: runInput(ctx, resolveAhBinary()), agent: ctx.agent },
  );
  console.log(`  workflow run ${started.run.id}\n`);

  const follower = new RunFollower({
    maxIterations: ctx.maxIterations,
    names: Object.fromEntries(ctx.selected.map(m => [String(m.id), m.name ?? ''])),
  });
  let view: WorkflowRunView = {
    graphSchemaVersion: started.graphSchemaVersion,
    run: started.run,
    nodes: started.nodes,
  };
  for (;;) {
    await apply(ctx, follower.observe(view));
    if (settled(view)) break;
    await new Promise(resolve => setTimeout(resolve, FOLLOW_INTERVAL_MS));
    view = await sdk.readWorkflowRun(started.run.id);
  }

  const outcome = follower.outcome(view);
  switch (outcome.kind) {
    case 'succeeded':
      console.log('\nAll selected milestones completed.');
      return;
    case 'blocked':
      // A blocked run waits for someone to act; a campaign that reported
      // failure and left it waiting would keep its sessions' slots for
      // nothing. It is cancelled, and the campaign fails with the reason.
      await sdk.cancelWorkflowRun(started.run.id);
      throw new Error(outcome.message);
    default:
      throw new Error(outcome.message);
  }
}

async function executeLoop(): Promise<void> {
  const args = parseArgs();
  const ctx = await implementContextFromArgs(args);
  const mode = fixedLoopMode(ctx.loopMode);

  if (ctx.selected.length === 0) {
    console.log('No pending milestones to implement.');
    return;
  }
  refuseUnsupported(ctx, args);
  const shipped = loadShippedGraph(mode);

  if (flagBool(args, 'dry-run')) {
    renderDryRun(ctx, driverPromptFor(ctx));
    console.log(
      `Shipped graph: ${shipped.revision.name}@${shipped.revision.revision} ` +
        `(${shipped.revision.definitionDigest}), run as one workflow run`,
    );
    return;
  }

  await runShippedGraph(ctx, mode, shipped);
}

runLoop('graph implement loop', executeLoop);
