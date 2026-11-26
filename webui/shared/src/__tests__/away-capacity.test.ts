/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The evidence `away-capacity-unused` (Away-Hours.md § The evidence).
 */

import { describe, expect, it } from 'vitest';

import {
  awayCapacityUnused,
  awayEvidenceHolds,
  awayHours,
  awaySummary,
  awayWaste,
  fmtWindow,
  typicalAwayWindow,
} from '../lib/fleet-summary/away-capacity';
import type { BalanceSample, OperatorAttention } from '../lib/fleet-summary/model';

const HOUR = 3_600_000;
const WEEK = 7 * 86_400_000;
const DAY0 = Date.UTC(2026, 10, 17);

/** A week of hours, active from 07:00 to 22:00 UTC. */
const week: OperatorAttention = {
  step_seconds: 3600,
  steps: Array.from({ length: 168 }, (_, i) => {
    const t = DAY0 + i * HOUR;
    const h = new Date(t).getUTCHours();
    const active = h >= 7 && h < 22;
    return {
      t,
      surfaces: active
        ? [
            {
              surface: 'inbox',
              front_end: 'webui',
              active_seconds: 900,
              input_characters: { typed: 0, dictated: 0, pasted: 0 },
              words_spoken: 0,
              input_events: {},
              read_words_estimated: { viewport: 0, gaze: null },
            },
          ]
        : [],
    };
  }),
};

/**
 * A sample whose spare compute is, unless given, the compute less the
 * sessions working: a session waiting on the operator uses almost no CPU, so
 * its executor's idle cores are spare (Balance-Model.md § Compute supply).
 */
const sample = (
  t: number,
  compute: number,
  inference: number,
  running: number,
  waiting: number,
  spare = Math.max(0, compute - (running - waiting)),
) =>
  ({
    t,
    compute,
    inference,
    running,
    waiting_on_operator: waiting,
    spare_compute: spare,
    backlog: 30,
    throughput: 3,
    state: 'operator',
    ready: 10,
  }) as BalanceSample;

describe('away-capacity-unused', () => {
  it('finds the hours away and the typical window around midnight', () => {
    expect(awayHours(week).size).toBe(7 * 9);
    const w = typicalAwayWindow(week)!;
    expect(w).toEqual({ from: 22, to: 7 });
    expect(fmtWindow(w)).toBe('22:00–07:00');
  });

  it('counts the measured spare compute and inference against working sessions', () => {
    // 02:00, away: C 12, I 20, 5 sessions of which 2 wait: the measured spare
    // is 9 (the waiting sessions' cores are idle), U_C = 9, U_I = 17, U = 9
    // (the fleet ran 20 at once at noon, so nothing is capped).
    const away = awayCapacityUnused(
      [sample(DAY0 + 2 * HOUR, 12, 20, 5, 2), sample(DAY0 + 12 * HOUR, 12, 20, 20, 0)],
      awayHours(week),
      3600,
      105,
    );
    expect(away.away_hours).toBe(1);
    expect(away.peak_sessions).toBe(20);
    expect(away.away_nights).toBe(1);
    expect(away.unused).toEqual({ compute: 9, inference: 17, combined: 9 });
    expect(away.capacity).toEqual({ compute: 12, inference: 20, combined: 12 });
    expect(away.share.compute).toBeCloseTo(9 / 12);
    // Acquisition open by default; no weekly quota, no shortfall to tell.
    expect(away.inference_acquisition).toEqual({ acquisition: 'open', reason: null });
    expect(away.inference_shortfall).toBeNull();
  });

  it('tells the shortfall the away work would leave in the present hours, and the cap', () => {
    // One present hour (10 working, 10 waiting: 20 at once, the peak) and one
    // away hour (17 quota unused), over 2 h.
    const samples = [
      sample(DAY0 + 12 * HOUR, 12, 20, 20, 10),
      sample(DAY0 + 2 * HOUR, 12, 20, 5, 2),
    ];
    const capped = { acquisition: 'capped', reason: 'policy' } as const;
    // A weekly quota of 168 × 20 session-hours is 40 over the 2 h: 10 + 17 fits.
    const fits = awayCapacityUnused(samples, awayHours(week), 3600, 105, {
      weeklyQuota: 168 * 20,
      acquisition: capped,
    });
    expect(fits.inference_shortfall).toBe(0);
    expect(fits.inference_acquisition).toEqual(capped);
    // At 168 × 10 (20 over the 2 h), 27 leaves 7 short.
    const short = awayCapacityUnused(samples, awayHours(week), 3600, 105, {
      weeklyQuota: 168 * 10,
    });
    expect(short.inference_shortfall).toBe(7);
  });

  it('counts no more than the fleet ever ran at once', () => {
    // The fleet's peak is 6: C 12 and I 20 count as 6 each; beside 3 working
    // sessions the peak leaves 3, so U_C = min(9, 3) = 3 and U_I = 3.
    const e = awayCapacityUnused(
      [sample(DAY0 + 2 * HOUR, 12, 20, 5, 2), sample(DAY0 + 12 * HOUR, 12, 20, 6, 0)],
      awayHours(week),
      3600,
      105,
    );
    expect(e.capacity).toEqual({ compute: 6, inference: 6, combined: 6 });
    expect(e.unused).toEqual({ compute: 3, inference: 3, combined: 3 });
  });

  it('holds with presence known and compute or inference mostly unused, and words the remedy per night', () => {
    const away = awayHours(week);
    // Seven nights of 9 away hours, 2 sessions running; at noon the fleet ran 20.
    const samples = [
      ...[...away].map(t => sample(t, 12, 20, 2, 1)),
      sample(DAY0 + 12 * HOUR, 12, 20, 20, 0),
    ];
    const e = awayCapacityUnused(samples, away, 3600, 105);
    expect(e.away_nights).toBe(8);
    expect(awayEvidenceHolds(e, WEEK)).toBe(true);
    // U = min(12 − 1, 20 − 1) = 11 an hour (the waiting session's cores are
    // spare), 693 over 63 hours, over 8 away windows.
    expect(e.unused.combined).toBe(693);
    expect(awaySummary(e, WEEK)).toBe(
      "Use the hours you're away by asking the manager to plan for them (about 85 session-hours a night)",
    );
    const nights = samples.filter(x => away.has(x.t));
    // Presence unknown: too few present hours.
    expect(awayEvidenceHolds({ ...e, present_hours: 4 }, WEEK)).toBe(false);
    // A policy that uses the nights: the shares fall and it no longer holds.
    const used = nights.map(s => ({ ...s, running: 19, waiting_on_operator: 0, spare_compute: 0 }));
    expect(awayEvidenceHolds(awayCapacityUnused(used, away, 3600, 105), WEEK)).toBe(false);
  });

  it('names as waste the resources whose unused share raised it, per night', () => {
    const away = awayHours(week);
    const noon = sample(DAY0 + 12 * HOUR, 12, 20, 20, 0);
    // Both mostly unused: 693 compute and 1197 inference session-hours over 8 nights.
    const both = awayCapacityUnused(
      [...[...away].map(t => sample(t, 12, 20, 2, 1)), noon],
      away,
      3600,
      105,
    );
    expect(awayWaste(both, WEEK)).toEqual({
      away_nights: 8,
      compute: 693 / 8,
      inference: 1197 / 8,
    });
    // The machines full at night (8 working, no spare CPU): only inference
    // raised it (12 of 20 unused an hour), and the remedy's
    // combined figure is under the minimum, so its line carries none.
    const busy = awayCapacityUnused(
      [...[...away].map(t => sample(t, 8, 20, 8, 0, 0)), noon],
      away,
      3600,
      105,
    );
    expect(awayWaste(busy, WEEK)).toEqual({ away_nights: 8, compute: null, inference: 756 / 8 });
    expect(awaySummary(busy, WEEK)).toBe(
      "Use the hours you're away by asking the manager to plan for them",
    );
    // Not holding: no waste.
    expect(awayWaste({ ...both, present_hours: 4 }, WEEK)).toBeNull();
  });
});
