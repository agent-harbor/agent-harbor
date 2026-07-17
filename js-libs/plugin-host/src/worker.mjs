// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Per-plugin worker entry. Each plugin runs in its own worker thread so its CPU
 * and crashes are contained. The worker loads the plugin module, hands it a
 * deterministic context, and relays its registrations/frames up to the host.
 *
 * Written as plain ESM JavaScript (not TypeScript) so it can be spawned directly
 * as a worker_threads entry without a TypeScript loader.
 */

import { parentPort, workerData } from 'node:worker_threads';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';

async function run() {
  const { pluginDir, main, pluginId, clock } = workerData;

  const modUrl = pathToFileURL(join(pluginDir, main)).href;
  const mod = await import(modUrl);
  const activate = mod.activate ?? (mod.default && mod.default.activate);
  if (typeof activate !== 'function') {
    throw new Error(`plugin ${pluginId} does not export an activate(ctx) function`);
  }

  const ctx = {
    pluginId,
    clock,
    registerPanel(panel) {
      parentPort.postMessage({ type: 'registerPanel', pluginId, panel });
      return `${pluginId}:${panel.id}`;
    },
    pushWebFrame(contributionId, html, morph = 'outer') {
      parentPort.postMessage({ type: 'webFrame', contributionId, html, morph });
    },
    pushTuiFrame(contributionId, ansi) {
      parentPort.postMessage({ type: 'tuiFrame', contributionId, ansi });
    },
  };

  await activate(ctx);
  parentPort.postMessage({ type: 'ready' });
}

run().catch(err => {
  try {
    parentPort.postMessage({
      type: 'error',
      message: String(err && err.message ? err.message : err),
    });
  } catch {
    // parentPort may be gone; fall through to a hard non-zero exit.
  }
  // A non-zero exit signals a crash the host supervisor restarts with backoff.
  process.exit(1);
});
