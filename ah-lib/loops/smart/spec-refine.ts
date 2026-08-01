/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 */

import { sdk } from '@agent-harbor/sdk';
import { parseStatusFileFromPath } from '@agent-harbor/milestones-file';
import { waitForSession, parseArgs, getLedgerPath, runLoop } from '../utils.js';

async function executeSmartLoop() {
  const { projectName } = parseArgs();
  console.log(`Starting smart refinement loop for project: ${projectName}`);

  const ledgerPath = getLedgerPath(projectName);

  let loopCount = 0;
  while (true) {
    loopCount++;
    console.log(`--- Smart Loop Iteration ${loopCount} ---`);

    const ledger = await parseStatusFileFromPath(ledgerPath);
    let allConverged = true;
    for (const milestone of ledger.milestones) {
      if (milestone.status !== 'completed' && milestone.status !== 'done') {
        allConverged = false;
        break;
      }
    }

    if (allConverged) {
      console.log('All subsystems converged! Exiting smart loop.');
      break;
    }

    console.log(`Spawning supervisor session (watchdog)...`);
    const session = await sdk.spawnSession({
      role: 'supervisor',
      prompt: `You are the Manager Agent orchestrating a spec refinement campaign for ${projectName}. You will be relaunched by a watchdog until the convergence ledger for ${projectName} flips to true. Read ah-lib/workflows/subagent-spec-refinement.md for your full playbook.`,
      metadata: { projectName, loopMode: 'smart' },
    });

    console.log(`Session spawned with ID: ${session.id}. Waiting for completion...`);
    await waitForSession(session.id);
  }
}

runLoop('smart loop', executeSmartLoop);
