/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Fallback conversation times for chat-history backfill.
 */

/** A discovered conversation whose last-activity time may be unknown. */
export interface TimedThreadSummary {
  updatedAt?: string;
}

/**
 * Give sidebar-ordered conversations approximate last-activity times when the
 * provider reported none.
 *
 * Provider sidebars list conversations newest first, so when no conversation
 * has a real time, the rank is the only ordering signal left. Each thread gets
 * `now - rank` seconds, which preserves that order without pretending to know
 * the dates. The caller must flag the result as approximate
 * (`timestampSource: 'sidebar_rank'`); the store then never lets these times
 * replace real ones already stored.
 *
 * Nothing is synthesized when any thread already has a time: mixing real and
 * rank-derived times would order the two groups against each other
 * arbitrarily.
 *
 * @param threads - discovered threads in sidebar order; mutated in place
 * @param now - the sync time, the upper bound of the synthesized range
 * @returns `true` if times were synthesized
 */
export function applySidebarRankTimes(threads: TimedThreadSummary[], now: Date): boolean {
  if (threads.length === 0 || threads.some(t => t.updatedAt)) {
    return false;
  }
  const nowMs = now.getTime();
  threads.forEach((t, rank) => {
    t.updatedAt = new Date(nowMs - rank * 1000).toISOString();
  });
  return true;
}
