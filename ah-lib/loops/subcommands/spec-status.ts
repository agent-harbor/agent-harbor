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
  convergenceShortfall,
  convergenceSignals,
  parseRefinementLedger,
  renderLedgerStatus,
  subsystemHasConverged,
} from '@agent-harbor/workflow-sdk';
import {
  flagBool,
  ledgerPathFromArgs,
  parseArgs,
  refinementDomainFromArgs,
  runLoop,
} from '../utils.js';

function executeStatus(): void {
  const args = parseArgs();
  // The domain is DECLARED, never defaulted: the dashboard reads one ledger of
  // three, and one that guessed would render `.spec-refinement/` while the
  // operator asked about a plan and report "no campaign" for a live one.
  const domain = refinementDomainFromArgs(args);
  const ledgerPath = ledgerPathFromArgs(args, domain);

  if (!fs.existsSync(ledgerPath)) {
    throw new Error(
      `Ledger not found at ${ledgerPath}. Start a campaign with \`ah ${domain} refine\` first.`,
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
  //
  // The floors come from `convergenceShortfall`, which compares against the same
  // constants `subsystemHasConverged` does. Spelling them out here as literals
  // is how this renderer would come to tell an operator `2/2` while the gate
  // demanded three — a status display that disagrees with the gate is worse than
  // none.
  for (const subsystem of selected) {
    if (subsystemHasConverged(subsystem)) continue;
    const signals = convergenceSignals(subsystem);
    if (!signals) {
      console.log(`\n${subsystem.bundleName}: no rounds recorded yet.`);
      continue;
    }
    console.log(`\n${subsystem.bundleName} — why it has not converged:`);
    for (const line of convergenceShortfall(signals)) console.log(`  - ${line}`);
  }
}

runLoop('spec-status', executeStatus);
