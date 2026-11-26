/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';

import {
  nearestIndex,
  niceTicks,
  seriesAreaPath,
  seriesPath,
  spansWhere,
  valueDomain,
} from '../lib/charts/series-geometry';

const box = { width: 100, height: 10 };
const span = { from: 0, to: 100 };

describe('series geometry', () => {
  it('scales a series into the box, the domain from 0', () => {
    expect(
      seriesPath(
        [
          { t: 0, v: 0 },
          { t: 100, v: 10 },
        ],
        box,
        span,
        { min: 0, max: 10 },
      ),
    ).toBe('M0,10L100,0');
  });

  it('breaks the line at a gap instead of bridging it', () => {
    const d = seriesPath(
      [
        { t: 0, v: 1 },
        { t: 10, v: 1 },
        { t: 20, v: null },
        { t: 30, v: 1 },
        { t: 40, v: 1 },
      ],
      box,
      span,
      { min: 0, max: 1 },
    );
    expect(d.match(/M/g)).toHaveLength(2);
  });

  it('draws a step line for counts', () => {
    expect(
      seriesPath(
        [
          { t: 0, v: 0 },
          { t: 50, v: 10 },
        ],
        box,
        span,
        { min: 0, max: 10 },
        { step: true },
      ),
    ).toBe('M0,10H50V0');
  });

  it('keeps a lone sample visible as a short tick', () => {
    expect(seriesPath([{ t: 50, v: 5 }], box, span, { min: 0, max: 10 })).toBe('M48.5,5L51.5,5');
  });

  it('closes the area down to the baseline', () => {
    expect(
      seriesAreaPath(
        [
          { t: 0, v: 0 },
          { t: 100, v: 10 },
        ],
        box,
        span,
        { min: 0, max: 10 },
      ),
    ).toBe('M0,10L0,10L100,0V10Z');
  });

  it('lifts the domain to a reference and keeps an all-zero series drawable', () => {
    expect(valueDomain([{ t: 0, v: 2 }], 10).max).toBeCloseTo(11);
    expect(valueDomain([{ t: 0, v: 0 }]).max).toBe(1);
  });

  it('finds the sample nearest a time', () => {
    const pts = [0, 10, 20, 30].map(t => ({ t, v: t }));
    expect(nearestIndex(pts, 14)).toBe(1);
    expect(nearestIndex(pts, 16)).toBe(2);
    expect(nearestIndex(pts, 99)).toBe(3);
    expect(nearestIndex([], 5)).toBe(-1);
  });

  it('picks round ticks', () => {
    expect(niceTicks(10, 3)).toEqual([0, 5, 10]);
    expect(niceTicks(3900, 3)).toEqual([0, 2000]);
    expect(niceTicks(0)).toEqual([0]);
  });

  it('finds the spans a predicate holds', () => {
    const pts = [0, 1, 1, 0, 1].map((v, i) => ({ t: i * 10, v }));
    expect(spansWhere(pts, v => v > 0)).toEqual([
      { from: 10, to: 30 },
      { from: 40, to: 40 },
    ]);
  });
});
