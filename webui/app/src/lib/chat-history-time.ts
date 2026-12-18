// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Ordering and labels for chat-history sessions by their real last activity.
 *
 * `updatedAt` is the provider's last-activity time for the conversation (an
 * RFC 3339 string from `GET /api/v1/chat-history/sessions`), not the time the
 * conversation was synced.
 */

import { format, t } from '@agent-harbor/webui-shared/l10n';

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

/**
 * A short relative age for a last-activity time, as the History rows end with
 * it (operator, 2026-11-21): `now` under a minute, then `5m`, `3h`, `3d`,
 * `2w`, `4mo` and `1y`, each unit floored. A time in the future (a skewed
 * clock) reads `now`.
 *
 * @param now - the reference instant (injectable for tests)
 * @returns the label, or `''` when `iso` does not parse
 */
export function formatRelativeAge(iso: string | null | undefined, now: Date = new Date()): string {
  const ms = timeOf(iso);
  if (!Number.isFinite(ms)) return '';
  const minutes = Math.floor((now.getTime() - ms) / 60_000);
  if (minutes < 1) return format(t({ ctx: 'relative age' })`now`);
  if (minutes < 60) {
    return format(t({ comment: 'A compact age in minutes, as in "5m"' })`${minutes}m`);
  }
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return format(t({ comment: 'A compact age in hours, as in "3h"' })`${hours}h`);
  const days = Math.floor(hours / 24);
  if (days < 7) return format(t({ comment: 'A compact age in days, as in "3d"' })`${days}d`);
  if (days < 30) {
    const weeks = Math.floor(days / 7);
    return format(t({ comment: 'A compact age in weeks, as in "2w"' })`${weeks}w`);
  }
  if (days < 365) {
    const months = Math.floor(days / 30);
    return format(t({ comment: 'A compact age in months, as in "4mo"' })`${months}mo`);
  }
  const years = Math.floor(days / 365);
  return format(t({ comment: 'A compact age in years, as in "1y"' })`${years}y`);
}
