/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The inference side of the fleet summary read from the account limits
 * store (specs/Fleet-Balance/Fleet-Summary.md § Fleet rows and § Drill-downs →
 * Inference): the Accounts row from `GET /api/v1/account-limits`, and each
 * account's binding window and the hours it was at its limit from
 * `GET /api/v1/account-limits/{account_id}/history`
 * (specs/Account-Limits-Dashboard.md, AL18). These are the summary's only
 * inference series the server already stores.
 *
 * Pure.
 */

import type { AccountLimitHistoryRow, AccountLimits } from '@agent-harbor/rest-client';

import type { SeriesPoint } from '../charts/series-geometry.js';

/** The Accounts row (Fleet-Summary.md § Fleet rows). */
export interface AccountsSummary {
  total: number;
  /** Availability `now`: the account can serve a session. */
  usable: number;
  /** Availability `at`: at a limit until `available_at_ms`. */
  atLimit: number;
  /** The soonest time an account at a limit becomes usable. */
  soonestAvailableAt: number | null;
  /** Signed out or with invalid credentials: a sign-in brings it back. */
  needsSignIn: number;
  /** Availability unknown for another reason (no source, stale). */
  unknown: number;
}

const SIGN_IN_REASONS = new Set(['signed_out', 'invalid']);

export function summarizeAccounts(accounts: readonly AccountLimits[]): AccountsSummary {
  const out: AccountsSummary = {
    total: accounts.length,
    usable: 0,
    atLimit: 0,
    soonestAvailableAt: null,
    needsSignIn: 0,
    unknown: 0,
  };
  for (const a of accounts) {
    const av = a.availability;
    if (av.state === 'now') out.usable++;
    else if (av.state === 'at') {
      out.atLimit++;
      if (
        av.available_at_ms !== null &&
        (out.soonestAvailableAt === null || av.available_at_ms < out.soonestAvailableAt)
      ) {
        out.soonestAvailableAt = av.available_at_ms;
      }
    } else if (av.reason !== null && SIGN_IN_REASONS.has(av.reason)) out.needsSignIn++;
    else out.unknown++;
  }
  return out;
}

/** Window kinds that are usage limits (not credit balances or overage meters). */
const LIMIT_KINDS = new Set(['rolling_5h', 'weekly', 'daily', 'monthly', 'per_minute']);

/**
 * The account-wide limit window nearest its limit now: the one whose history
 * the inference drill-down draws for the account. `null` without one.
 */
export function bindingWindow(
  account: AccountLimits,
): { kind: string; usedPercent: number } | null {
  let best: { kind: string; usedPercent: number } | null = null;
  for (const w of account.windows) {
    if (w.scope !== '' || !LIMIT_KINDS.has(w.window_kind) || w.used_percent === null) continue;
    if (!best || w.used_percent > best.usedPercent)
      best = { kind: w.window_kind, usedPercent: w.used_percent };
  }
  return best;
}

/** Used percent per stored reading, oldest first. */
export function usedSeries(rows: readonly AccountLimitHistoryRow[]): SeriesPoint[] {
  return rows.map(r => ({ t: r.observed_at_ms, v: r.used_percent }));
}

export interface Span {
  from: number;
  to: number;
}

/**
 * The intervals a window was at its limit: from a `limited` reading until the
 * next reading that is not, or its reset, or `until`, whichever is first.
 */
export function limitedSpans(rows: readonly AccountLimitHistoryRow[], until: number): Span[] {
  const spans: Span[] = [];
  for (let i = 0; i < rows.length; i++) {
    const r = rows[i]!;
    if (r.status !== 'limited') continue;
    let end = until;
    for (let j = i + 1; j < rows.length; j++) {
      if (rows[j]!.status !== 'limited') {
        end = rows[j]!.observed_at_ms;
        break;
      }
    }
    if (r.reset_at_ms !== null && r.reset_at_ms < end) end = r.reset_at_ms;
    if (end <= r.observed_at_ms) continue;
    const last = spans[spans.length - 1];
    if (last && r.observed_at_ms <= last.to) last.to = Math.max(last.to, end);
    else spans.push({ from: r.observed_at_ms, to: end });
  }
  return spans;
}

/** The intervals covered by every one of the lists (none for no lists). */
export function intersectSpans(lists: readonly (readonly Span[])[]): Span[] {
  if (lists.length === 0) return [];
  let acc: Span[] = [...lists[0]!];
  for (const list of lists.slice(1)) {
    const next: Span[] = [];
    for (const a of acc) {
      for (const b of list) {
        const from = Math.max(a.from, b.from);
        const to = Math.min(a.to, b.to);
        if (to > from) next.push({ from, to });
      }
    }
    acc = next.sort((x, y) => x.from - y.from);
  }
  return acc;
}

/** Total hours of the spans clipped to `[from, to]`. */
export function spanHours(spans: readonly Span[], from: number, to: number): number {
  let ms = 0;
  for (const s of spans) ms += Math.max(0, Math.min(s.to, to) - Math.max(s.from, from));
  return ms / 3_600_000;
}
