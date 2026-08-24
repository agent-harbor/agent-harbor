/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * `ah spec consolidate` — the consolidation-only pass (`Spec-Writing.md`
 * §"Consolidation is not optional"). No new requirements are added: the pass
 * removes redundancy, establishes a single source of truth per concept, and
 * resolves contradictions.
 *
 * A pass that *introduces* a contradiction is a regression and is reported as
 * one — and it is reported from the MECHANICAL reading of the documents, not
 * from the pass's own self-report, so a pass that quietly left one key assigned
 * two values cannot hide it.
 *
 * The standalone pass is a full campaign step, not a side effect: it records a
 * dedicated round in the durable ledger (the `consolidation_passes` counter is
 * what tells the convergence gate a subsystem has been consolidated), it holds
 * every rewritten document to the design-as-planned voice lint and the gutting
 * floor, and it commits per `--delivery`. Skipping any of the three would make
 * `ah spec consolidate` and the in-loop consolidation cadence mean different
 * things.
 */

import * as fs from 'fs';
import * as path from 'path';
import { bundleTopic } from '@agent-harbor/workflow-sdk';
import { flagList, goalOf, parseArgs, refinementDomainFromArgs, runLoop } from '../utils.js';
import {
  bundleSubsystem,
  campaignContextFromArgs,
  recordRound,
  resolveBundles,
  runConsolidationPass,
} from '../refinement.js';

async function executeConsolidate(): Promise<void> {
  const args = parseArgs();
  const ctx = campaignContextFromArgs(args, refinementDomainFromArgs(args));

  // A consolidation pass runs over EVERY subsystem the project resolves to,
  // converged or not: convergence is a statement about review findings, and a
  // converged subsystem can still carry redundancy worth collapsing.
  const explicit = flagList(args, 'bundles');
  const subsystems =
    explicit.length > 0
      ? explicit
      : await resolveBundles(ctx, goalOf(args) || undefined, path.join(ctx.workDir, 'bundles'));
  console.log(`Consolidating ${subsystems.length} subsystem(s) for ${ctx.projectName}`);
  console.log(`  ledger:   ${ctx.ledgerPath}`);
  console.log(`  delivery: ${ctx.delivery}`);

  let regressions = 0;

  for (const bundleName of subsystems) {
    const roundDir = path.join(ctx.workDir, bundleName, 'consolidate');
    const bundlePath = await bundleSubsystem(ctx, bundleName, roundDir);
    const topic = bundleTopic(bundleName, fs.readFileSync(bundlePath, 'utf8'));

    const outcome = await runConsolidationPass(ctx, bundleName, bundlePath, topic, roundDir);
    regressions += outcome.contradictionsIntroduced;
    console.log(`  ${bundleName}: ${outcome.contradictionsIntroduced} contradiction(s) introduced`);
    for (const note of outcome.notes) console.log(`    - ${note}`);

    // Record the pass as its own ledger round. `ah spec consolidate` is a
    // campaign invocation in its own right, so the durable marker is a round
    // whose `consolidation_passes` is 1 and whose review signals are EMPTY —
    // exactly what the native standalone pass writes.
    //
    // `reviewers` is empty because a consolidation pass is not a review round.
    // It used to record the resolved roster beside `newMustFixCount: 0`, which
    // is precisely the shape `roundCountsAsSurvivedReReview` accepts: two
    // consolidation passes over two providers stamped `:status: completed` into
    // the durable ledger with no review having happened at all. That this
    // un-converges a converged subsystem is the point — a standalone pass
    // REWRITES the documents, and the rewrite has not been reviewed by anybody.
    await recordRound(ctx, bundleName, {
      bundleFile: bundlePath,
      roundNumber: 0, // re-derived by the ledger writer from the existing rounds
      reviewers: [],
      newMustFixCount: 0,
      contradictionsIntroduced: outcome.contradictionsIntroduced,
      frameChallengeOpenCount: 0,
      roundsSinceNewMustFix: 0,
      consolidationPasses: 1,
      convergenceVerdict: 'pending',
      ...(outcome.checkpointCommit ? { checkpointCommit: outcome.checkpointCommit } : {}),
    });
  }

  if (regressions > 0) {
    throw new Error(
      `Consolidation introduced ${regressions} contradiction(s) — that is a regression, not a pass.`,
    );
  }
}

runLoop('spec-consolidate', executeConsolidate);
