/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A live sparkline's scale has hysteresis (Fleet-Summary.md § Updates in
 * real time): it grows at once and shrinks only when the data falls well
 * inside it, so it does not flicker from frame to frame.
 */

import { render, screen } from '@solidjs/testing-library';
import { createSignal } from 'solid-js';
import { describe, expect, it } from 'vitest';

import { Sparkline } from '@agent-harbor/webui-shared/components/charts/Sparkline';

describe('a live sparkline scale', () => {
  it('grows at once, holds through small dips, and shrinks only past 70 %', () => {
    const series = (top: number) => [
      { t: 0, v: 0 },
      { t: 1, v: top },
    ];
    const [points, setPoints] = createSignal(series(10));
    render(() => <Sparkline points={points()} label="burn" testId="spark" />);
    const max = () => Number(screen.getByTestId('spark').getAttribute('data-max'));
    expect(max()).toBeCloseTo(11);
    setPoints(series(20));
    expect(max()).toBeCloseTo(22);
    // A dip to 18: within the held range, the scale stays.
    setPoints(series(18));
    expect(max()).toBeCloseTo(22);
    // Down to 10: below 70 % of the range, the scale follows.
    setPoints(series(10));
    expect(max()).toBeCloseTo(11);
  });
});
