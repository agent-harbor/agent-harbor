/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * `ah spec status` — render the refinement ledger's per-subsystem convergence
 * signals. This is the honest dashboard: it reports what the normative gate
 * says, not what the last round hoped.
 */

import * as fs from 'fs';
import {
  bundleMatchesGlob,
  convergenceSignals,
  parseRefinementLedger,
  renderLedgerStatus,
  subsystemHasConverged,
  type RefinementDomain,
} from '@agent-harbor/workflow-sdk';
import { flagBool, flagString, ledgerPathFromArgs, parseArgs, runLoop } from '../utils.js';

function executeStatus(): void {
  const args = parseArgs();
  const domain = flagString(args, 'domain', 'spec') as RefinementDomain;
  const ledgerPath = ledgerPathFromArgs(args, domain);

  if (!fs.existsSync(ledgerPath)) {
    throw new Error(
      `Ledger not found at ${ledgerPath}. Start a campaign with \`ah spec refine\` first.`,
    );
  }

  const ledger = parseRefinementLedger(fs.readFileSync(ledgerPath, 'utf8'));

  if (flagBool(args, 'json')) {
    console.log(
      JSON.stringify(
        {
          ledgerPath,
          domain,
          subsystems: ledger.subsystems.map(subsystem => ({
            id: subsystem.milestoneId,
            bundle: subsystem.bundleName,
            status: subsystem.status,
            converged: subsystemHasConverged(subsystem),
            signals: convergenceSignals(subsystem) ?? null,
            rounds: subsystem.rounds.length,
          })),
        },
        null,
        2,
      ),
    );
    return;
  }

  // The optional positional is the subsystem selector, exactly as the native
  // dashboard reads it: it narrows the table, and the per-subsystem "why it has
  // not converged" notes below it, to the bundles it names.
  const bundleGlob = args.positional[0];
  console.log(renderLedgerStatus(ledgerPath, ledger, domain, bundleGlob));

  const selected =
    bundleGlob === undefined
      ? ledger.subsystems
      : ledger.subsystems.filter(subsystem => bundleMatchesGlob(bundleGlob, subsystem.bundleName));

  // The four gate signals, spelled out for the subsystems that have not passed.
  for (const subsystem of selected) {
    if (subsystemHasConverged(subsystem)) continue;
    const signals = convergenceSignals(subsystem);
    if (!signals) {
      console.log(`\n${subsystem.bundleName}: no rounds recorded yet.`);
      continue;
    }
    console.log(`\n${subsystem.bundleName} — why it has not converged:`);
    if (signals.cleanIndependentReviewers < 2) {
      console.log(
        `  - clean independent reviewers: ${signals.cleanIndependentReviewers}/2 (a round that found something resets this)`,
      );
    }
    if (signals.contradictionsIntroduced > 0) {
      console.log(`  - contradictions introduced last round: ${signals.contradictionsIntroduced}`);
    }
    if (signals.frameChallengeOpenCount > 0) {
      console.log(`  - open frame challenges: ${signals.frameChallengeOpenCount}`);
    }
    if (signals.survivedReReviews < 2) {
      console.log(`  - survived re-reviews: ${signals.survivedReReviews}/2`);
    }
  }
}

runLoop('spec-status', executeStatus);
