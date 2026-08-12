/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The rigid implementation loop — the PLANNING strategy from
 * `specs/Public/Task-Orchestration-SDK.md` §"Loop driver patterns":
 *
 *   read the milestone file, then for each selected milestone
 *     implementation → coordinator → N reviewers in parallel → supervisor
 *
 * The supervisor decides CONTINUE / NEW_REVIEW_ROUND / COMPLETE and the loop
 * acts on that decision. Milestone closure never trusts a hand-edited
 * `:status:` — it goes through `ah milestone complete`, which runs `ah lint`
 * and the `ah milestone check` gates first
 * (`Adaptive-Execution-Loops.milestones.org` M2).
 */

import * as fs from 'fs';
import * as path from 'path';
import { parseStatusFileFromPath } from '@agent-harbor/milestones-file';
import { selectMilestones } from '@agent-harbor/workflow-sdk';
import {
  emitDryRunPrompt,
  flagBool,
  flagNumber,
  flagOptional,
  flagString,
  parseArgs,
  renderWorkflowTemplate,
  runLoop,
  runSession,
  runSessionsConcurrently,
} from '../utils.js';
import { guidanceSection, runAh } from '../refinement.js';

/** Distinct lenses handed to the independent reviewers of a milestone. */
const REVIEW_LENSES = ['correctness and completeness', 'design, risk and maintainability'];

/** Implement→review cycles per milestone before the loop gives up on it. */
const DEFAULT_MAX_ITERATIONS = 5;
/** Independent reviewers per review round. */
const DEFAULT_REVIEWERS = 2;
/** Consecutive `NEW_REVIEW_ROUND` decisions tolerated before re-implementing. */
const MAX_REVIEW_ROUNDS = 3;

/** What the supervisor may decide after a review round. */
type SupervisorAction = 'CONTINUE' | 'NEW_REVIEW_ROUND' | 'COMPLETE';

function readDecision(decisionPath: string): { action: SupervisorAction; rationale?: string } {
  if (!fs.existsSync(decisionPath)) return { action: 'CONTINUE' };
  try {
    const parsed = JSON.parse(fs.readFileSync(decisionPath, 'utf8')) as {
      action?: string;
      rationale?: string;
    };
    const action = String(parsed.action ?? '').toUpperCase();
    if (action === 'COMPLETE' || action === 'NEW_REVIEW_ROUND' || action === 'CONTINUE') {
      return { action, rationale: parsed.rationale };
    }
  } catch {
    /* fall through */
  }
  return { action: 'CONTINUE' };
}

async function executeLoop(): Promise<void> {
  const args = parseArgs();

  const file = path.resolve(flagString(args, 'file', 'plan.milestones.org'));
  if (!fs.existsSync(file)) {
    throw new Error(`Milestone file not found: ${file}`);
  }

  const plan = await parseStatusFileFromPath(file);
  const selected = selectMilestones(plan.milestones, flagOptional(args, 'milestones'));
  if (selected.length === 0) {
    console.log('No pending milestones to implement.');
    return;
  }

  const guidance = selected.length === 1 ? flagString(args, 'guidance', '') : '';
  const maxIterations = flagNumber(args, 'max-retries', DEFAULT_MAX_ITERATIONS);
  const reviewerCount = Math.max(1, flagNumber(args, 'reviewers', DEFAULT_REVIEWERS));
  const workDir = path.resolve(flagString(args, 'work-dir', path.join('.ah', 'implement')));

  if (flagBool(args, 'dry-run')) {
    console.log('Outer loop mode: rigid');
    console.log(`Milestones file: ${file}`);
    console.log(`Selected: ${selected.map(m => m.id).join(', ')}`);
    console.log(
      `Per milestone: implementation -> coordinator -> ${reviewerCount} reviewers -> supervisor`,
    );
    console.log(`Max iterations: ${maxIterations}`);
    emitDryRunPrompt(
      renderWorkflowTemplate('milestone-execution/implementation.md', {
        MILESTONE_ID: String(selected[0].id),
        MILESTONE_NAME: selected[0].name ?? '',
        MILESTONE_FILE: file,
        GUIDANCE: guidanceSection(guidance),
      }),
    );
    return;
  }

  console.log(`Implementing ${selected.length} milestone(s) from ${file}\n`);

  for (const milestone of selected) {
    console.log(`== ${milestone.id}: ${milestone.name ?? ''}`.trimEnd());
    const milestoneDir = path.join(workDir, String(milestone.id));
    let completed = false;

    for (let iteration = 1; iteration <= maxIterations && !completed; iteration++) {
      const iterationDir = path.join(milestoneDir, `iteration-${iteration}`);
      const posixIterationDir = iterationDir.split(path.sep).join('/');

      await runSession(`implement ${milestone.id} (iteration ${iteration})`, {
        role: 'implementation',
        prompt: renderWorkflowTemplate('milestone-execution/implementation.md', {
          MILESTONE_ID: String(milestone.id),
          MILESTONE_NAME: milestone.name ?? '',
          MILESTONE_FILE: file,
          GUIDANCE: guidanceSection(guidance),
        }),
        metadata: { milestoneId: milestone.id, phase: 'implementation', iteration },
      });

      await runSession(`coordinate ${milestone.id}`, {
        role: 'coordinator',
        prompt: renderWorkflowTemplate('milestone-execution/coordination.md', {
          MILESTONE_ID: String(milestone.id),
          MILESTONE_FILE: file,
        }),
        metadata: { milestoneId: milestone.id, phase: 'coordination', iteration },
      });

      let action: SupervisorAction = 'NEW_REVIEW_ROUND';
      // A supervisor that keeps asking for another review round must not spin
      // forever; after the cap the milestone goes back to the implementer.
      for (let reviewRound = 1; action === 'NEW_REVIEW_ROUND'; reviewRound++) {
        if (reviewRound > MAX_REVIEW_ROUNDS) {
          console.warn(
            `  !! supervisor asked for ${MAX_REVIEW_ROUNDS} review rounds without deciding; re-implementing`,
          );
          action = 'CONTINUE';
          break;
        }
        const reviewPaths = Array.from({ length: reviewerCount }, (_, i) =>
          path.posix.join(posixIterationDir, `review-${i + 1}.json`),
        );

        await runSessionsConcurrently(
          reviewPaths.map((outPath, i) => ({
            label: `review ${milestone.id} (${i + 1}/${reviewerCount})`,
            request: {
              role: 'reviewer' as const,
              prompt: renderWorkflowTemplate('milestone-execution/review.md', {
                MILESTONE_ID: String(milestone.id),
                MILESTONE_FILE: file,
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
          prompt: renderWorkflowTemplate('milestone-execution/supervision.md', {
            MILESTONE_ID: String(milestone.id),
            REVIEW_PATHS: reviewPaths.map(p => `- \`${p}\``).join('\n'),
            OUTPUT_PATH: decisionPath,
          }),
          metadata: { milestoneId: milestone.id, phase: 'supervision', iteration },
        });

        const decision = readDecision(path.join(iterationDir, 'supervisor.json'));
        console.log(
          `  supervisor: ${decision.action}${decision.rationale ? ` — ${decision.rationale}` : ''}`,
        );
        action = decision.action;
      }

      if (action === 'COMPLETE') {
        // Closure runs the integrity gate; it refuses if the gates fail, and
        // that refusal is the loop's signal to keep working, not to force it.
        try {
          // `ah milestone complete <id> [file]` — the milestone file is a
          // positional, not a flag.
          await runAh(['milestone', 'complete', String(milestone.id), file]);
          completed = true;
          console.log(`  ${milestone.id} closed through the integrity gate.`);
        } catch (err) {
          console.warn(`  !! \`ah milestone complete\` refused: ${(err as Error).message}`);
        }
      }
    }

    if (!completed) {
      throw new Error(
        `Milestone ${milestone.id} did not close after ${maxIterations} iteration(s).`,
      );
    }
  }

  console.log('\nAll selected milestones completed.');
}

runLoop('rigid implement loop', executeLoop);
