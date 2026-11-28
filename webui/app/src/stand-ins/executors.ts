/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The stand-in executor-summary service (WTA-AREQ10): the fleet the shell's
 * top-bar executor button and its sidebar's fleet pulse both read in a story
 * (`services/executor-summary.ts` is the live one).
 */

import type { ExecutorSummaryResponse } from '@agent-harbor/rest-client';

import type { ExecutorSummaryService } from '../services/executor-summary';

/** Four of six executors available: four Linux machines and two Macs. */
export const STAND_IN_EXECUTOR_SUMMARY: ExecutorSummaryResponse = {
  total: 6,
  available: 4,
  byOs: {
    linux: { total: 4, available: 3 },
    macos: { total: 2, available: 1 },
  },
};

/** The stand-in service: answers `summary` (default {@link STAND_IN_EXECUTOR_SUMMARY}) for any team. */
export function createStandInExecutorSummary(
  summary: ExecutorSummaryResponse = STAND_IN_EXECUTOR_SUMMARY,
): ExecutorSummaryService {
  return async () => summary;
}
