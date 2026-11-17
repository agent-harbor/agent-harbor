/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';

import type { PlanWorthList, PlanWorthRow } from '@agent-harbor/rest-client';

import {
  ASSUMED_TIER_MARKER,
  formatInterval,
  formatWorthPerDollar,
  planWorthLabel,
  planWorthLine,
  sortedPlanWorthRows,
} from './plan-worth-vm';

function row(overrides: Partial<PlanWorthRow>): PlanWorthRow {
  return {
    account_id: 'claude:work',
    plan: 'claude-max',
    assumed_tier: false,
    model_class: 'opus',
    window: 'weekly',
    plan_price_usd_month: 100,
    k_usd: 775,
    k_interval_90_usd: [520, 1316],
    state: 'prior',
    observations: 0,
    worth_month_usd: 775 * (30.45 / 7),
    worth_per_dollar: (775 * (30.45 / 7)) / 100,
    ...overrides,
  };
}

describe('plan worth view-model', () => {
  it('marks a bare-max plan as an assumed tier and leaves a stated tier unmarked', () => {
    const assumed = row({ assumed_tier: true });
    expect(planWorthLabel(assumed)).toBe(`Claude Max (${ASSUMED_TIER_MARKER})`);
    expect(planWorthLabel(row({ plan: 'claude-ultra' }))).toBe('Claude Ultra');
    expect(planWorthLine(assumed)).toContain('assumed tier');
    expect(planWorthLine(row({}))).not.toContain('assumed tier');
  });

  it('formats the interval and the worth per dollar', () => {
    expect(formatInterval(row({}))).toBe('$520 – $1,316');
    expect(formatWorthPerDollar(row({ worth_per_dollar: null }))).toBe('—');
    expect(formatWorthPerDollar(row({ worth_per_dollar: 33.456 }))).toBe('33.46x');
  });

  it('orders the rows by plan and then by account', () => {
    const list: PlanWorthList = {
      now_ms: 0,
      rows: [
        row({ plan: 'claude-ultra', account_id: 'claude:b' }),
        row({ plan: 'claude-max', account_id: 'claude:z' }),
        row({ plan: 'claude-max', account_id: 'claude:a' }),
      ],
    };
    expect(sortedPlanWorthRows(list).map(r => `${r.plan}/${r.account_id}`)).toEqual([
      'claude-max/claude:a',
      'claude-max/claude:z',
      'claude-ultra/claude:b',
    ]);
  });
});
