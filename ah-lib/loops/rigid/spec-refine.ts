/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 */

import { sdk } from '@agent-harbor/sdk';
import { parseStatusFileFromPath } from '@agent-harbor/milestones-file';
import { waitForSession, parseArgs, getLedgerPath, runLoop } from '../utils.js';

async function executeRigidLoop() {
  const { projectName } = parseArgs();
  console.log(`Starting rigid refinement loop for project: ${projectName}`);

  const ledgerPath = getLedgerPath(projectName);

  const ledger = await parseStatusFileFromPath(ledgerPath);
  let allConverged = true;

  for (const milestone of ledger.milestones) {
    if (milestone.status === 'completed' || milestone.status === 'done') {
      continue;
    }

    allConverged = false;
    console.log(`Processing subsystem: ${milestone.name}`);

    // 1. Review
    console.log(`  -> Spawning review session for ${milestone.name}`);
    const reviewSession = await sdk.spawnSession({
      role: 'reviewer',
      prompt: `Review the subsystem bundle for ${milestone.name}. Write your findings to a .findings.org file. Do NOT apply changes.`,
      metadata: { projectName, subsystem: milestone.name, phase: 'review', loopMode: 'rigid' },
    });
    await waitForSession(reviewSession.id);

    // 2. Triage & Apply (Combined into one apply session for TS orchestration)
    console.log(`  -> Spawning apply session for ${milestone.name}`);
    const applySession = await sdk.spawnSession({
      role: 'implementation',
      prompt: `Read the findings for ${milestone.name} from the .findings.org file and apply the accepted changes to the spec suite.`,
      metadata: { projectName, subsystem: milestone.name, phase: 'apply', loopMode: 'rigid' },
    });
    await waitForSession(applySession.id);
  }

  if (allConverged) {
    console.log('All subsystems are already converged.');
  } else {
    console.log('Rigid loop round complete. Please run again if further refinement is needed.');
  }
}

runLoop('rigid loop', executeRigidLoop);
