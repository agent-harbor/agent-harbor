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
const IMPORTED_SCENARIOS = [
  'codex_all_events',
  'claude_code_all_events',
  'webui_feed_coverage',
  'webui_feed_runs',
];

/**
 * Records each scenario not recorded yet. A scenario that cannot be recorded
 * fails alone, not the run: a missing tool is left to its import, which names
 * the recipe and the tool; a failed recording is reported here, and its
 * imports fail with the same error (the cache does not run it again in this
 * process), while the other scenarios are still recorded and their tests run.
 * Returns the scenarios that failed.
 */
export async function recordScenarios(
  cache: Pick<RecordingCache, 'isRecorded' | 'ensure'>,
  names: readonly string[],
  report: (message: string) => void = message => console.error(message),
): Promise<string[]> {
  const failed: string[] = [];
  for (const name of names) {
    try {
      if (!cache.isRecorded(name)) await cache.ensure(name);
    } catch (error) {
      if (error instanceof MissingToolError) continue;
      failed.push(name);
      report(
        `ah-recording: ${name} was not recorded; only the tests that import it fail. ${(error as Error).message}`,
      );
    }
  }
  return failed;
}

export default async function setup(): Promise<void> {
  const cache = createRecordingCache({
    repoRoot: resolve(dirname(fileURLToPath(import.meta.url)), '../../..'),
  });
  await recordScenarios(cache, IMPORTED_SCENARIOS);
}
