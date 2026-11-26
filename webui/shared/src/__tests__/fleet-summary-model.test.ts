/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';

import {
  balanceHeadline,
  binds,
  lossSeries,
  parseActivityFrame,
  sessionHours,
  type BalancePool,
  type BalanceSample,
} from '../lib/fleet-summary/model';

const pool = (over: Partial<BalancePool>): BalancePool => ({
  pool: 'any',
  label: 'Any',
  compute: 14,
  inference: 22,
  backlog: 6,
  throughput: 6,
  state: 'backlog',
  deficit_sessions: 8,
  waiting_on_operator: { specs: 0, plans: 0, initiatives: 0, inbox: 0, issues: 0 },
  unknown: { executors: 0, accounts: 0 },
  ...over,
});

const sample = (t: number, c: number, i: number, b: number, state: string): BalanceSample => ({
  t,
  compute: c,
  inference: i,
  backlog: b,
  throughput: Math.min(c, i, b),
  state,
  running: 0,
  ready: 0,
  waiting_on_operator: 0,
  spare_compute: 0,
});

describe('the balance headline', () => {
  it('says the binding resource and what the next one allows', () => {
    expect(balanceHeadline(pool({}))).toBe('Limited by backlog: 6 of 14 sessions');
    expect(balanceHeadline(pool({ state: 'backlog+compute', deficit_sessions: 16 }))).toBe(
      'Limited by backlog and compute: 6 of 22 sessions',
    );
    expect(balanceHeadline(pool({ state: 'balanced', throughput: 9 }))).toBe(
      'Balanced: 9 sessions',
    );
    expect(
      balanceHeadline(pool({ state: 'unknown', unknown: { executors: 0, accounts: 3 } })),
    ).toBe('Balance unknown: 3 accounts not checked');
  });
});

describe('the losses', () => {
  const samples = [
    sample(0, 4, 10, 8, 'compute'),
    sample(300_000, 10, 3, 8, 'inference'),
    sample(600_000, 10, 10, 2, 'backlog'),
    sample(900_000, 5, 5, 9, 'compute+inference'),
  ];

  it('is the other two factors less the binding one, only while it binds', () => {
    expect(lossSeries(samples, 'compute').map(p => p.v)).toEqual([4, 0, 0, 0]);
    expect(lossSeries(samples, 'inference').map(p => p.v)).toEqual([0, 5, 0, 0]);
    expect(lossSeries(samples, 'backlog').map(p => p.v)).toEqual([0, 0, 8, 0]);
  });

  it('sums to session-hours over the step', () => {
    expect(sessionHours(lossSeries(samples, 'compute'), 300)).toBeCloseTo(4 / 12);
  });

  it('reads a joined state as both factors binding', () => {
    expect(binds('compute+inference', 'inference')).toBe(true);
    expect(binds('balanced', 'compute')).toBe(false);
  });
});

describe('the activity frame', () => {
  it('reads a fleet frame', () => {
    const f = parseActivityFrame(
      JSON.stringify({
        activeAgents: 3,
        tokensPerSec: 12.5,
        targetTokensPerSec: 0,
        idleSinceMs: null,
        scope: 'fleet',
        degraded: true,
        executors: [{ deviceName: 'build-01', activeAgents: 3, tokensPerSec: 12.5, online: true }],
      }),
    );
    expect(f.scope).toBe('fleet');
    expect(f.degraded).toBe(true);
    expect(f.executors?.[0]?.deviceName).toBe('build-01');
  });

  it('refuses a frame without its numbers', () => {
    expect(() => parseActivityFrame('{"activeAgents":1}')).toThrow(/tokensPerSec/);
  });
});
