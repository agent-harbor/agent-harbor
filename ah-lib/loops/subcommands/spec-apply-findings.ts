/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 */

import { sdk } from '@agent-harbor/sdk';
import { parseArgs, runLoop } from '../utils.js';

async function executeApplyFindings() {
  const { applyFindings: findingsFile } = parseArgs();

  if (!findingsFile) {
    throw new Error('Missing --apply-findings argument');
  }

  console.log(`Applying findings from: ${findingsFile}`);

  const session = await sdk.spawnSession({
    role: 'implementation',
    prompt: `Read the findings in ${findingsFile} and apply the accepted changes to the spec suite.`,
    metadata: {
      findingsFile,
    },
  });

  console.log(`Apply session spawned with ID: ${session.id}`);
}

runLoop('apply-findings', executeApplyFindings);
