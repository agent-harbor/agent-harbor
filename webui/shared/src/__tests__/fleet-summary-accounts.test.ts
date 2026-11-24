/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';

import type { AccountLimitHistoryRow, AccountLimits } from '@agent-harbor/rest-client';

import {
  bindingWindow,
  intersectSpans,
  limitedSpans,
  spanHours,
  summarizeAccounts,
} from '../lib/fleet-summary/accounts';

const account = (
  availability: Partial<AccountLimits['availability']>,
  windows: Array<Partial<AccountLimits['windows'][number]>> = [],
) =>
  ({
    account_id: 'claude:team-pool-a',
    name: 'team-pool-a',
    availability: {
      state: 'now',
      available_at_ms: null,
      reason: null,
      stale: false,
      ...availability,
    },
    windows: windows.map(w => ({
      window_kind: 'rolling_5h',
      scope: '',
      used_percent: 10,
      status: 'ok',
      ...w,
    })),
  }) as unknown as AccountLimits;

const row = (t: number, status: string, reset: number | null = null) =>
  ({
    observed_at_ms: t,
    status,
    used_percent: status === 'limited' ? 100 : 50,
    reset_at_ms: reset,
  }) as AccountLimitHistoryRow;

describe('the accounts row', () => {
  it('counts usable, at a limit (soonest back), needing sign-in and unknown', () => {
    const s = summarizeAccounts([
      account({}),
      account({ state: 'at', available_at_ms: 2000 }),
      account({ state: 'at', available_at_ms: 1000 }),
      account({ state: 'unknown', reason: 'signed_out' }),
      account({ state: 'unknown', reason: 'stale' }),
    ]);
    expect(s).toEqual({
      total: 5,
      usable: 1,
      atLimit: 2,
      soonestAvailableAt: 1000,
      needsSignIn: 1,
      unknown: 1,
    });
  });

  it('draws the account-wide limit window nearest its cap', () => {
    expect(
      bindingWindow(
        account({}, [
          { window_kind: 'rolling_5h', used_percent: 40 },
          { window_kind: 'weekly', used_percent: 80 },
          { window_kind: 'credits', used_percent: 99 },
          { window_kind: 'weekly', scope: 'opus', used_percent: 95 },
        ]),
      ),
    ).toEqual({ kind: 'weekly', usedPercent: 80 });
  });
});

describe('the limited spans', () => {
  it('run from a limited reading to the next that is not, or the reset', () => {
    expect(
      limitedSpans([row(0, 'ok'), row(10, 'limited'), row(20, 'limited'), row(30, 'ok')], 100),
    ).toEqual([{ from: 10, to: 30 }]);
    expect(limitedSpans([row(10, 'limited', 25), row(40, 'ok')], 100)).toEqual([
      { from: 10, to: 25 },
    ]);
    expect(limitedSpans([row(10, 'limited')], 100)).toEqual([{ from: 10, to: 100 }]);
  });

  it('with no usable account where every account is limited', () => {
    const both = intersectSpans([
      [{ from: 0, to: 50 }],
      [
        { from: 20, to: 30 },
        { from: 40, to: 90 },
      ],
    ]);
    expect(both).toEqual([
      { from: 20, to: 30 },
      { from: 40, to: 50 },
    ]);
    expect(spanHours(both, 0, 100) * 3_600_000).toBe(20);
    expect(intersectSpans([])).toEqual([]);
  });
});
