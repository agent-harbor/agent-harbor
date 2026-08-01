/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 */

import { sdk } from '@agent-harbor/sdk';
import { parseArgs, runLoop } from '../utils.js';

async function executeReviewOnly() {
  const { target } = parseArgs();

  console.log(`Dispatching independent reviewers for: ${target}`);

  const session = await sdk.spawnSession({
    role: 'reviewer',
    prompt: `Review the specification for ${target}. Write your findings to a .findings.org file. Do NOT apply changes.`,
    metadata: {
      target,
      reviewOnly: true,
    },
  });

  console.log(`Review session spawned with ID: ${session.id}`);
  // In a real implementation, we would wait for the session to complete and update the ledger.
}

runLoop('review-only', executeReviewOnly);
