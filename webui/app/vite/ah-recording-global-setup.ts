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

import { createRecordingCache, MissingToolError, type RecordingCache } from './ah-recording-plugin';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

/** The scenarios `stories/fixtures/recorded/index.ts` imports. */
const IMPORTED_SCENARIOS = ['codex_all_events', 'claude_code_all_events', 'webui_feed_coverage'];

/**
 * Records each scenario not recorded yet. A scenario whose tool is missing
 * (one agent's CLI) is skipped, not the ones after it: its import reports
 * the tool, and the others are still recorded here.
 */
export async function recordScenarios(
  cache: Pick<RecordingCache, 'isRecorded' | 'ensure'>,
  names: readonly string[],
): Promise<void> {
  for (const name of names) {
    try {
      if (!cache.isRecorded(name)) await cache.ensure(name);
    } catch (error) {
      if (error instanceof MissingToolError) continue;
      throw error;
    }
  }
}

export default async function setup(): Promise<void> {
  const cache = createRecordingCache({
    repoRoot: resolve(dirname(fileURLToPath(import.meta.url)), '../../..'),
  });
  await recordScenarios(cache, IMPORTED_SCENARIOS);
}
