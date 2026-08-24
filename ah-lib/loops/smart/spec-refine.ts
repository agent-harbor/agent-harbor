/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The smart refinement loop: the fixed rigid round with a mostly-stateless
 * Manager injecting judgement between rounds.
 *
 * This is Axis A `smart` as `specs/Public/Adaptive-Execution-Loops.milestones.org`
 * defines it — "fixed loop + a mostly-stateless Manager injecting judgment",
 * explicitly distinct from `agentic` ("a live agent session drives every step …
 * no fixed loop") — and its M4 deliverable, "run the fixed loop with Manager
 * heartbeats supervising it".
 *
 * The loop shape is fixed: the Manager does not get to invent steps. After each
 * round it is asked what to do next — keep going, rotate the reviewer lenses
 * because the current ones have stopped finding anything, force a consolidation
 * pass, or stop.
 *
 * **The mechanical convergence gate has the final say, and only the gate can say
 * "converged".** A Manager `stop` ends the work; it never certifies it. The
 * verdict this loop reports comes from re-reading the durable ledger after the
 * round is recorded, which is the same four-signal gate `ah spec status` and the
 * relaunch watchdog read. That is the whole difference from `agentic`, where the
 * supervisor ends its own turn and the stop is the agent's judgement.
 */

import * as fs from 'fs';
import * as path from 'path';
import {
  campaignContextFromArgs,
  CONSOLIDATE_EVERY,
  describeRound,
  MIN_INDEPENDENT_REVIEWERS,
  parseReviewers,
  readSubsystem,
  recordRound,
  resolveReviewers,
  runRefinementRound,
  selectSubsystems,
  sessionAgentOf,
  warnIfCorrelatedRoster,
} from '../refinement.js';
import {
  flagBool,
  flagList,
  flagNumber,
  goalOf,
  parseArgs,
  refinementDomainFromArgs,
  renderWorkflowTemplate,
  runLoop,
  runSession,
} from '../utils.js';
import { subsystemHasConverged } from '@agent-harbor/workflow-sdk';

/** What the Manager may decide between rounds. */
interface HeartbeatDecision {
  action: 'continue' | 'rotate-reviewers' | 'consolidate' | 'stop';
  reviewers?: string[];
  rationale?: string;
}

function readDecision(decisionPath: string): HeartbeatDecision {
  if (!fs.existsSync(decisionPath)) return { action: 'continue' };
  try {
    const parsed = JSON.parse(fs.readFileSync(decisionPath, 'utf8')) as HeartbeatDecision;
    return parsed.action ? parsed : { action: 'continue' };
  } catch {
    return { action: 'continue' };
  }
}

async function executeSmartLoop(): Promise<void> {
  const args = parseArgs();
  const ctx = campaignContextFromArgs(args, refinementDomainFromArgs(args));
  let reviewers = resolveReviewers(args);
  const maxRounds = flagNumber(args, 'rounds', flagBool(args, 'until-converged') ? 25 : 1);

  console.log(`Smart ${ctx.domain} refinement campaign for ${ctx.projectName}`);
  console.log(`  ledger:    ${ctx.ledgerPath}`);
  console.log(`  reviewers: ${reviewers.map(r => r.key).join(', ')}`);
  console.log(`  delivery:  ${ctx.delivery}`);

  const subsystems = await selectSubsystems(
    ctx,
    flagList(args, 'bundles'),
    goalOf(args) || undefined,
  );
  if (subsystems.length === 0) {
    console.log('All subsystems have already converged.');
    return;
  }

  for (const bundleName of subsystems) {
    let forceConsolidate = false;

    for (let i = 0; i < maxRounds; i++) {
      const history = readSubsystem(ctx.ledgerPath, bundleName)?.rounds ?? [];
      const roundNumber = history.length + 1;
      const consolidate =
        forceConsolidate ||
        roundNumber % CONSOLIDATE_EVERY === 0 ||
        history.at(-1)?.newMustFixCount === 0;
      forceConsolidate = false;

      const round = await runRefinementRound(ctx, {
        bundleName,
        roundNumber,
        reviewers,
        consolidate,
      });
      const subsystem = await recordRound(ctx, bundleName, round);
      console.log(`  ${bundleName} round ${roundNumber}: ${describeRound(round)}`);

      // The GATE decides convergence, read back from the durable ledger — not
      // the Manager, and not this loop's own bookkeeping.
      if (subsystemHasConverged(subsystem)) {
        console.log(`  ${bundleName} converged.`);
        break;
      }

      // Manager heartbeat — judgement, injected into a loop that keeps its shape.
      const decisionPath = path
        .join(ctx.workDir, bundleName, `round-${roundNumber}`, 'heartbeat.json')
        .split(path.sep)
        .join('/');
      await runSession(`heartbeat after ${bundleName} round ${roundNumber}`, {
        ...sessionAgentOf(ctx),
        role: 'supervisor',
        prompt: renderWorkflowTemplate('spec-refinement/manager-heartbeat.md', {
          PROJECT_NAME: ctx.projectName,
          SUBSYSTEM: bundleName,
          ROUND_HISTORY: subsystem.rounds
            .map(r => `- Round ${r.roundNumber}: ${describeRound(r)}`)
            .join('\n'),
          REVIEWER_LENSES: reviewers.map(r => `- \`${r.key}\``).join('\n'),
          OUTPUT_PATH: decisionPath,
        }),
        metadata: { subsystem: bundleName, phase: 'heartbeat', round: roundNumber },
      });

      const decision = readDecision(
        path.join(ctx.workDir, bundleName, `round-${roundNumber}`, 'heartbeat.json'),
      );
      console.log(
        `  manager: ${decision.action}${decision.rationale ? ` — ${decision.rationale}` : ''}`,
      );

      if (decision.action === 'stop') {
        // A `stop` on an unconverged subsystem ends the work but never claims
        // success: the subsystem is reported as stopped-while-open, and the
        // ledger's verdict — the only thing downstream reads — stays unconverged.
        console.log(`  ${bundleName} stopped by the Manager while still unconverged.`);
        break;
      }
      if (decision.action === 'consolidate') {
        forceConsolidate = true;
      }
      if (decision.action === 'rotate-reviewers' && decision.reviewers?.length) {
        const rotated = parseReviewers(decision.reviewers);
        if (rotated.length >= MIN_INDEPENDENT_REVIEWERS) {
          // A Manager may rotate the lenses; it may not quietly collapse the
          // roster onto one model on its way past the gate.
          warnIfCorrelatedRoster(rotated, false);
          reviewers = rotated;
          console.log(`  reviewers rotated to: ${reviewers.map(r => r.key).join(', ')}`);
        } else {
          console.warn(
            `  !! ignoring reviewer rotation: ${rotated.length} perspective(s) cannot certify convergence`,
          );
        }
      }
    }
  }
}

runLoop('smart refinement loop', executeSmartLoop);
