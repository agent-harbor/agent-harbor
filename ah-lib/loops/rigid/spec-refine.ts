/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The rigid refinement loop: the deterministic fallback described in
 * `specs/Public/Spec-Writing.md` §"Execution model" — fixed rounds, no
 * consolidation judgement of its own. Each unconverged subsystem gets one full
 * round (bundle → review → triage → apply → maybe consolidate), the round's
 * signals are recorded, and the normative gate decides whether the subsystem is
 * done. `--rounds N` caps the work; `--until-converged` (the default) keeps
 * going while any subsystem is still open.
 */

import * as path from 'path';
import {
  flagBool,
  flagList,
  flagNumber,
  flagString,
  ledgerPathFromArgs,
  parseArgs,
  runLoop,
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
import * as fs from 'fs';

/** Subsystems to work on: `--bundles`, else the ledger's unconverged units. */
function selectSubsystems(explicit: string[], ledgerPath: string): string[] {
  if (explicit.length > 0) return explicit;
  if (!fs.existsSync(ledgerPath)) {
    throw new Error(
      `No subsystems given and no ledger at ${ledgerPath}. Pass --bundles <name>,<name> ` +
        'or start the campaign with `ah spec refine` so the ledger exists.',
    );
  }
  const ledger = parseRefinementLedger(fs.readFileSync(ledgerPath, 'utf8'));
  return ledger.subsystems
    .filter(subsystem => !subsystemHasConverged(subsystem))
    .map(subsystem => subsystem.bundleName);
}

async function executeRigidLoop(): Promise<void> {
  const args = parseArgs();
  const projectName = flagString(args, 'project-name', 'unknown');
  const ledgerPath = ledgerPathFromArgs(args, 'spec');

  const reviewerSpecs = flagList(args, 'reviewers');
  const reviewers = parseReviewers(
    reviewerSpecs.length > 0
      ? reviewerSpecs
      : DEFAULT_REVIEWER_LENSES.slice(0, MIN_INDEPENDENT_REVIEWERS).map(lens => `claude:${lens}`),
  );
  if (reviewers.length < MIN_INDEPENDENT_REVIEWERS) {
    throw new Error(
      `A convergence claim needs at least ${MIN_INDEPENDENT_REVIEWERS} independent reviewers ` +
        `(correlated blind spots); got ${reviewers.length}. Pass --reviewers provider[:persona],…`,
    );
  }

  const maxRounds = flagNumber(args, 'rounds', flagBool(args, 'until-converged') ? 25 : 1);
  const guidance = flagString(args, 'guidance', '');
  const workDir = path.resolve(
    flagString(args, 'work-dir', path.join('.ah', 'spec-refinement', projectName)),
  );

  console.log(`Rigid refinement campaign for ${projectName}`);
  console.log(`  ledger:    ${ledgerPath}`);
  console.log(`  reviewers: ${reviewers.map(r => r.key).join(', ')}`);

  const subsystems = selectSubsystems(flagList(args, 'bundles'), ledgerPath);
  if (subsystems.length === 0) {
    console.log('All subsystems have already converged.');
    return;
  }

  const campaign = await readCampaignState(projectName, 'spec');
  const state = campaign.state;
  let etag = campaign.etag;

  for (const bundleName of subsystems) {
    for (let i = 0; i < maxRounds; i++) {
      const history = state.subsystems[bundleName] ?? [];
      const roundNumber = history.length + 1;
      // Consolidate on the cadence, and always before a convergence claim: a
      // clean review round is the moment the gate could flip.
      const consolidate =
        roundNumber % CONSOLIDATE_EVERY === 0 || history.at(-1)?.newMustFixCount === 0;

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
    }
  }

  const open = subsystems.filter(
    name =>
      !subsystemHasConverged({
        milestoneId: name,
        bundleName: name,
        status: 'in_progress',
        rounds: state.subsystems[name] ?? [],
      }),
  );
  if (open.length === 0) {
    console.log('All selected subsystems converged.');
  } else {
    console.log(`Still open after ${maxRounds} round(s): ${open.join(', ')}`);
  }
}

runLoop('rigid refinement loop', executeRigidLoop);
