/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Vitest's global setup: records, before any worker starts, the scenarios the
 * tests import statically (stories/fixtures/recorded/index.ts). An interactive
 * recording takes about a minute, longer than a worker may wait on one import
 * (Vitest's 60 s RPC timeout); recorded here, in the main process, each import
 * then reads the cache. A missing tool is left to the import, which names the
 * recipe and the tool.
 */

import { createRecordingCache, MissingToolError } from './ah-recording-plugin';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

/** The scenarios `stories/fixtures/recorded/index.ts` imports. */
const IMPORTED_SCENARIOS = ['codex_all_events', 'claude_code_all_events', 'webui_feed_coverage'];

export default async function setup(): Promise<void> {
  const cache = createRecordingCache({
    repoRoot: resolve(dirname(fileURLToPath(import.meta.url)), '../../..'),
  });
  for (const name of IMPORTED_SCENARIOS) {
    try {
      if (!cache.isRecorded(name)) await cache.ensure(name);
    } catch (error) {
      if (error instanceof MissingToolError) return;
      throw error;
    }
  }
}
