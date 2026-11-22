/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * What the graph-backed `ah implement` adapter (`./implement.ts`) decides
 * before it starts anything: which shipped graph a mode has, what a shipped
 * graph cannot express (refused, so the retained script adapter runs it
 * instead of the graph silently ignoring a knob), and the run's input. Apart
 * from the loop script itself because a loop script runs on import.
 */

import * as fs from 'fs';
import * as path from 'path';
import { ahBinary } from '../ask.js';
import type { ImplementContext } from '../milestone-execution.js';
import { MILESTONE_TEMPLATES, REVIEW_HARNESS_ASSET } from '../milestone-loop-core.js';
import { flagOptional, readAhLibAsset, readWorkflowTemplate, type ParsedArgs } from '../utils.js';
import { MAX_GRAPH_ITERATIONS, type FixedLoopMode } from './implement-graph.js';

/** The loop modes that have a shipped graph. */
export function fixedLoopMode(loopMode: string): FixedLoopMode {
  if (loopMode === 'rigid' || loopMode === 'smart') return loopMode;
  throw new Error(
    `\`--graph\` runs the shipped graph of \`--loop rigid\` or \`--loop smart\`; ` +
      `\`--loop ${loopMode}\` has none`,
  );
}

/**
 * Refuse, before anything is started, what the shipped graphs do not express.
 *
 * Each is a knob the script loop honours and a graph run would otherwise
 * ignore — the one outcome worse than a refusal.
 */
export function refuseUnsupported(ctx: ImplementContext, args: ParsedArgs): void {
  const refuse = (what: string, why: string): never => {
    throw new Error(
      `${what} is not supported by the shipped ${ctx.loopMode} graph: ${why}. ` +
        'Run without `--graph` to use the script loop, which supports it.',
    );
  };
  if (flagOptional(args, 'timeout') !== undefined) {
    refuse('`--timeout`', 'a session node carries no per-session wall-clock deadline');
  }
  if (ctx.workingCopy !== 'in-place') {
    refuse(
      `\`--working-copy ${ctx.workingCopy}\``,
      'its reviewers run one at a time in the campaign checkout (the default review strategy)',
    );
  }
  if (ctx.reviewJobs !== undefined) {
    refuse('`--review-jobs`', 'its reviewers run one at a time in the campaign checkout');
  }
  if (ctx.maxIterations > MAX_GRAPH_ITERATIONS) {
    refuse(
      `\`--max-retries ${ctx.maxIterations}\``,
      `a milestone's iterations are bounded at ${MAX_GRAPH_ITERATIONS}`,
    );
  }
  if (!Number.isSafeInteger(ctx.maxIterations) || ctx.maxIterations < 1) {
    refuse(`\`--max-retries ${ctx.maxIterations}\``, 'it must be a positive integer');
  }
}

/**
 * The `ah` binary the closure gate runs, as an absolute path.
 *
 * The gate runs in a script node, whose environment is built from nothing but
 * a `PATH` for its interpreter, so a bare `ah` resolved against the
 * operator's `PATH` here is the one the script loop would have run.
 */
export function resolveAhBinary(binary: string = ahBinary()): string {
  if (path.isAbsolute(binary)) return binary;
  if (binary.includes('/') || binary.includes(path.sep)) return path.resolve(binary);
  for (const dir of (process.env.PATH ?? '').split(path.delimiter)) {
    if (!dir) continue;
    const candidate = path.join(dir, binary);
    try {
      fs.accessSync(candidate, fs.constants.X_OK);
      return candidate;
    } catch {
      /* keep looking */
    }
  }
  throw new Error(`cannot find \`${binary}\` on PATH for the closure gate; set AH_BIN`);
}

/** The run's input: the campaign as the shipped graph's `inputSchema` reads it. */
export function runInput(ctx: ImplementContext, gate: string): Record<string, unknown> {
  return {
    file: ctx.file,
    workDir: ctx.workDir,
    milestones: ctx.selected.map(milestone => ({
      id: String(milestone.id),
      name: milestone.name ?? '',
      status: milestone.status ?? '',
    })),
    maxIterations: ctx.maxIterations,
    reviewers: ctx.reviewerCount,
    guidance: ctx.guidance,
    ahBinary: gate,
    // What the milestone log records about who ran the campaign.
    campaign: { loop: ctx.loopMode, agent: ctx.agent, milestoneStrategy: ctx.milestoneStrategy },
    // The template TEXTS, resolved here through the `--ah-lib` / overlay
    // order: an operator's override reaches the graph as it reaches the
    // script loop, and the run pins exactly what it was given.
    templates: {
      implementation: readWorkflowTemplate(MILESTONE_TEMPLATES.implementation),
      coordination: readWorkflowTemplate(MILESTONE_TEMPLATES.coordination),
      review: readWorkflowTemplate(MILESTONE_TEMPLATES.review),
      supervision: readWorkflowTemplate(MILESTONE_TEMPLATES.supervision),
      heartbeat: readWorkflowTemplate(MILESTONE_TEMPLATES.heartbeat),
      harness: readAhLibAsset(...REVIEW_HARNESS_ASSET),
    },
  };
}
