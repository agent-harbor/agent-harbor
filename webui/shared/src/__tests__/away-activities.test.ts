/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The away-activities remedy's measure (Remedies.md § Away activities).
 */

import { describe, expect, it } from 'vitest';

import {
  awayHours,
  awayWaste,
  fmtWindow,
  typicalAwayWindow,
} from '../lib/fleet-summary/away-activities';
import type { BalanceSample, OperatorAttention } from '../lib/fleet-summary/model';

const HOUR = 3_600_000;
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

describe('away activities', () => {
  it('finds the hours away and the typical window around midnight', () => {
    expect(awayHours(week).size).toBe(7 * 9);
    const w = typicalAwayWindow(week)!;
    expect(w).toEqual({ from: 22, to: 7 });
    expect(fmtWindow(w)).toBe('22:00–07:00');
  });

  it('counts what the accounts and machines left unused while away', () => {
    const sample = (t: number, inference: number, compute: number, running: number) =>
      ({
        t,
        inference,
        compute,
        running,
        backlog: 30,
        throughput: 3,
        state: 'operator',
        ready: 10,
        waiting_on_operator: 3,
      }) as BalanceSample;
    const samples = [sample(DAY0 + 2 * HOUR, 20, 12, 3), sample(DAY0 + 12 * HOUR, 20, 12, 10)];
    // Only the 02:00 sample is away: min(20, 12) − 3 = 9 sessions for its hour.
    expect(awayWaste(samples, awayHours(week), 3600)).toEqual({
      sessionHours: 9,
      inference: 17,
      compute: 9,
      hours: 1,
    });
  });
});
