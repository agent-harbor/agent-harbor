/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 */

import { sdk } from '@agent-harbor/sdk';
import { parseArgs, runLoop } from '../utils.js';

async function executeAgenticLoop() {
  const { projectName } = parseArgs();

  console.log(`Starting agentic refinement loop for project: ${projectName}`);

  const session = await sdk.spawnSession({
    role: 'supervisor',
    prompt: `You are the Manager Agent orchestrating a spec refinement campaign for ${projectName}. You have no fixed loop — you decide each step, and YOU decide when your turn is done. Read ah-lib/workflows/subagent-spec-refinement.md for your full playbook.`,
    metadata: {
      projectName,
      loopMode: 'agentic',
    },
  });

  console.log(`Agentic loop session spawned with ID: ${session.id}`);
}

runLoop('agentic loop', executeAgenticLoop);
