// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Ordering and labels for chat-history sessions by their real last activity.
 *
 * `updatedAt` is the provider's last-activity time for the conversation (an
 * RFC 3339 string from `GET /api/v1/chat-history/sessions`), not the time the
 * conversation was synced.
 */

function timeOf(iso: string | null | undefined): number {
  if (!iso) return Number.NEGATIVE_INFINITY;
  const ms = Date.parse(iso);
  return Number.isNaN(ms) ? Number.NEGATIVE_INFINITY : ms;
}

/**
 * Return a copy of `items` ordered by last activity, newest first. Items
 * without a parseable `updatedAt` sort last; ties keep their input order
 * (`Array.prototype.sort` is stable).
 */
export function sortByLastActivity<T extends { updatedAt?: string | null }>(
  items: readonly T[],
): T[] {
  return [...items].sort((a, b) => timeOf(b.updatedAt) - timeOf(a.updatedAt));
}

/**
 * A compact label for a last-activity time: the clock time for today, the
 * month and day within the current year, and the full date otherwise.
 *
 * @param now - the reference instant (injectable for tests)
 * @param locale - BCP 47 locale; `undefined` uses the runtime default
 * @returns the label, or `''` when `iso` does not parse
 */
export function formatLastActivity(
  iso: string | null | undefined,
  now: Date = new Date(),
  locale?: string,
): string {
  const ms = timeOf(iso);
  if (!Number.isFinite(ms)) return '';
  const date = new Date(ms);
  if (date.toDateString() === now.toDateString()) {
    return date.toLocaleTimeString(locale, { hour: 'numeric', minute: '2-digit' });
  }
  if (date.getFullYear() === now.getFullYear()) {
    return date.toLocaleDateString(locale, { month: 'short', day: 'numeric' });
  }
  return date.toLocaleDateString(locale, { year: 'numeric', month: 'short', day: 'numeric' });
}
