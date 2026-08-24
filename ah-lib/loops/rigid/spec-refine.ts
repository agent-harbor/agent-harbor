/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The rigid refinement loop: the deterministic fallback described in
 * `specs/Public/Spec-Writing.md` §"Execution model" — fixed rounds, no
 * consolidation judgement of its own. Each unconverged subsystem gets one full
 * round (bundle → review → triage → apply → maybe consolidate), the round's
 * signals are recorded in the durable ledger, and the normative gate decides
 * whether the subsystem is done. `--rounds N` caps the work; `--until-converged`
 * (the default) keeps going while any subsystem is still open.
 *
 * The round's guardrails — review isolation and modality, the on-topic filter,
 * the gutting floor, the design-as-planned voice lint, contradiction accounting
 * and the delivery-aware checkpoint — all live in `../refinement.ts`, applied to
 * every round whichever loop drives it. Nothing an operator can override in this
 * file can drop one.
 */

import {
  campaignContextFromArgs,
  CONSOLIDATE_EVERY,
  describeRound,
  readSubsystem,
  recordRound,
  resolveReviewers,
  runRefinementRound,
  selectSubsystems,
} from '../refinement.js';
import {
  flagBool,
  flagList,
  flagNumber,
  goalOf,
  parseArgs,
  refinementDomainFromArgs,
  runLoop,
} from '../utils.js';
import { subsystemHasConverged } from '@agent-harbor/workflow-sdk';

async function executeRigidLoop(): Promise<void> {
  const args = parseArgs();
  const ctx = campaignContextFromArgs(args, refinementDomainFromArgs(args));
  const reviewers = resolveReviewers(args);
  const maxRounds = flagNumber(args, 'rounds', flagBool(args, 'until-converged') ? 25 : 1);

  console.log(`Rigid ${ctx.domain} refinement campaign for ${ctx.projectName}`);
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

  const open: string[] = [];
  for (const bundleName of subsystems) {
    let converged = false;

    for (let i = 0; i < maxRounds; i++) {
      const history = readSubsystem(ctx.ledgerPath, bundleName)?.rounds ?? [];
      const roundNumber = history.length + 1;
      // Consolidate on the cadence, and always before a convergence claim: a
      // clean review round is the moment the gate could flip.
      const consolidate =
        roundNumber % CONSOLIDATE_EVERY === 0 || history.at(-1)?.newMustFixCount === 0;

      const round = await runRefinementRound(ctx, {
        bundleName,
        roundNumber,
        reviewers,
        consolidate,
      });
      const subsystem = await recordRound(ctx, bundleName, round);
      console.log(`  ${bundleName} round ${roundNumber}: ${describeRound(round)}`);

      if (subsystemHasConverged(subsystem)) {
        console.log(`  ${bundleName} converged.`);
        converged = true;
        break;
      }
    }

    if (!converged) open.push(bundleName);
  }

  if (open.length === 0) {
    console.log('All selected subsystems converged.');
  } else {
    console.log(`Still open after ${maxRounds} round(s): ${open.join(', ')}`);
  }
}

runLoop('rigid refinement loop', executeRigidLoop);
