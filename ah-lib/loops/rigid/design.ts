/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 */

import { sdk } from '@agent-harbor/sdk';
import { waitForSession, runLoop } from '../utils.js';

async function executeLoop() {
  console.log('Starting design loop...');

  const args = process.argv.slice(2);
  const goal = args.join(' ');

  console.log('Spawning session...');

  const session = await sdk.spawnSession({
    role: 'planning',
    prompt: `design generation goal: ${goal}`,
  });

  console.log(`Session spawned with ID: ${session.id}`);
  await waitForSession(session.id);
}

runLoop('design loop', executeLoop);
