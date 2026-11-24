/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The executor summary (`GET /api/v1/executors/summary`), read once for every
 * surface that shows "N/M executors": the old navbar's badge
 * (`components/layout/ExecutorSummary.tsx`) and the fleet pulse strip's CPU
 * indicator (specs/Fleet-Balance/Fleet-Summary.md § Fleet CPU profile). A
 * read for the same team within {@link SUMMARY_MAX_AGE_MS}, or one in flight,
 * is shared, so two surfaces on one page cost one request.
 */

import { apiClient, type ExecutorSummaryResponse } from '~/lib/api';

/**
 * The executor-summary service the shell supplies (its top bar's executor
 * button and its sidebar's fleet pulse read the same one): the summary of the
 * given team's fleet. {@link readExecutorSummary} is the live one; a story
 * gives a stand-in (`stand-ins/executors.ts`).
 */
export type ExecutorSummaryService = (team: string | undefined) => Promise<ExecutorSummaryResponse>;

/** A summary this recent is served again instead of re-read. */
export const SUMMARY_MAX_AGE_MS = 30_000;

let cached: { team: string; at: number; value: Promise<ExecutorSummaryResponse> } | null = null;

/**
 * The executor summary for `team` (the active team; `undefined` for none).
 * Rejects when the server refuses or fails; callers decide what to show.
 */
export function readExecutorSummary(
  team: string | undefined,
  now: () => number = Date.now,
): Promise<ExecutorSummaryResponse> {
  const key = team ?? '';
  if (cached && cached.team === key && now() - cached.at < SUMMARY_MAX_AGE_MS) return cached.value;
  // setActiveTeam already makes this the default on the singleton client; it is
  // set here so a team switch on any route reads that team's fleet.
  apiClient.setActiveTeam(team);
  const value = apiClient.getExecutorSummary();
  const entry = { team: key, at: now(), value };
  cached = entry;
  // A failed read is not kept: the next caller tries again.
  value.catch(() => {
    if (cached === entry) cached = null;
  });
  return value;
}

/** Forgets the cached summary (tests). */
export function resetExecutorSummaryCache(): void {
  cached = null;
}
