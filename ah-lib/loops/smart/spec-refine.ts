/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The smart refinement loop: the fixed rigid round with a mostly-stateless
 * Manager injecting judgement between rounds (Axis A `smart`, per
 * `specs/Public/Adaptive-Execution-Loops.milestones.org` M4).
 *
 * The loop shape is fixed — the Manager does not get to invent steps — but
 * after each round it is asked what to do next: keep going, change the reviewer
 * lenses because the current ones have stopped finding anything, force a
 * consolidation pass, or stop. The mechanical convergence gate still has the
 * final say on `stop`: the Manager cannot declare victory the ledger does not
 * support.
 */

import * as path from 'path';
import * as fs from 'fs';
import {
  flagBool,
  flagList,
  flagNumber,
  flagString,
  ledgerPathFromArgs,
  parseArgs,
  renderWorkflowTemplate,
  runLoop,
  runSession,
} from '../utils.js';
import {
  CONSOLIDATE_EVERY,
  DEFAULT_REVIEWER_LENSES,
  MIN_INDEPENDENT_REVIEWERS,
  describeRound,
  parseReviewers,
  readCampaignState,
  recordRound,
  runRefinementRound,
} from '../refinement.js';
import { parseRefinementLedger, subsystemHasConverged } from '@agent-harbor/workflow-sdk';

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

function selectSubsystems(explicit: string[], ledgerPath: string): string[] {
  if (explicit.length > 0) return explicit;
  if (!fs.existsSync(ledgerPath)) {
    throw new Error(
      `No subsystems given and no ledger at ${ledgerPath}. Pass --bundles <name>,<name>.`,
    );
  }
  return parseRefinementLedger(fs.readFileSync(ledgerPath, 'utf8'))
    .subsystems.filter(subsystem => !subsystemHasConverged(subsystem))
    .map(subsystem => subsystem.bundleName);
}

async function executeSmartLoop(): Promise<void> {
  const args = parseArgs();
  const projectName = flagString(args, 'project-name', 'unknown');
  const ledgerPath = ledgerPathFromArgs(args, 'spec');
  const guidance = flagString(args, 'guidance', '');
  const workDir = path.resolve(
    flagString(args, 'work-dir', path.join('.ah', 'spec-refinement', projectName)),
  );
  const maxRounds = flagNumber(args, 'rounds', flagBool(args, 'until-converged') ? 25 : 1);

  const reviewerSpecs = flagList(args, 'reviewers');
  let reviewers = parseReviewers(
    reviewerSpecs.length > 0
      ? reviewerSpecs
      : DEFAULT_REVIEWER_LENSES.slice(0, MIN_INDEPENDENT_REVIEWERS).map(lens => `claude:${lens}`),
  );

  console.log(`Smart refinement campaign for ${projectName}`);
  const subsystems = selectSubsystems(flagList(args, 'bundles'), ledgerPath);
  if (subsystems.length === 0) {
    console.log('All subsystems have already converged.');
    return;
  }

  const campaign = await readCampaignState(projectName, 'spec');
  const state = campaign.state;
  let etag = campaign.etag;

  for (const bundleName of subsystems) {
    let forceConsolidate = false;

    for (let i = 0; i < maxRounds; i++) {
      const history = state.subsystems[bundleName] ?? [];
      const roundNumber = history.length + 1;
      const consolidate =
        forceConsolidate ||
        roundNumber % CONSOLIDATE_EVERY === 0 ||
        history.at(-1)?.newMustFixCount === 0;
      forceConsolidate = false;

      const round = await runRefinementRound({
        projectName,
        bundleName,
        roundNumber,
        reviewers,
        guidance,
        workDir,
        domain: 'spec',
        consolidate,
      });

      const recorded = await recordRound(state, etag, bundleName, round);
      etag = recorded.etag;
      console.log(`  ${bundleName} round ${roundNumber}: ${describeRound(round)}`);

      if (subsystemHasConverged(recorded.subsystem)) {
        console.log(`  ${bundleName} converged.`);
        break;
      }

      // Manager heartbeat — judgement, injected into a loop that keeps its shape.
      const decisionPath = path
        .join(workDir, bundleName, `round-${roundNumber}`, 'heartbeat.json')
        .split(path.sep)
        .join('/');
      await runSession(`heartbeat after ${bundleName} round ${roundNumber}`, {
        role: 'supervisor',
        prompt: renderWorkflowTemplate('spec-refinement/manager-heartbeat.md', {
          PROJECT_NAME: projectName,
          SUBSYSTEM: bundleName,
          ROUND_HISTORY: recorded.subsystem.rounds
            .map(r => `- Round ${r.roundNumber}: ${describeRound(r)}`)
            .join('\n'),
          REVIEWER_LENSES: reviewers.map(r => `- \`${r.key}\``).join('\n'),
          OUTPUT_PATH: decisionPath,
        }),
        metadata: { subsystem: bundleName, phase: 'heartbeat', round: roundNumber },
      });

      const decision = readDecision(
        path.join(workDir, bundleName, `round-${roundNumber}`, 'heartbeat.json'),
      );
      console.log(
        `  manager: ${decision.action}${decision.rationale ? ` — ${decision.rationale}` : ''}`,
      );

      if (decision.action === 'stop') {
        // The gate, not the Manager, decides convergence. A `stop` on an
        // unconverged subsystem ends the work but never claims success.
        console.log(`  ${bundleName} stopped by the Manager while still unconverged.`);
        break;
      }
      if (decision.action === 'consolidate') {
        forceConsolidate = true;
      }
      if (decision.action === 'rotate-reviewers' && decision.reviewers?.length) {
        const rotated = parseReviewers(decision.reviewers);
        if (rotated.length >= MIN_INDEPENDENT_REVIEWERS) {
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
