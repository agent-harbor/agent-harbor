/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';

import {
  computeTerminalViewLayout,
  terminalPixelWidth,
  type CellMetrics,
} from '../terminal-layout';

const METRICS: CellMetrics = { cellWidthPx: 8, cellHeightPx: 17 };

describe('terminal-layout', () => {
  it('renders 1:1 and letterboxes when the grid fits the column', () => {
    const layout = computeTerminalViewLayout({
      grid: { cols: 40, rows: 24 },
      metrics: METRICS,
      availableWidthPx: 640,
    });
    // 40*8+16 = 336, fits in 640.
    expect(layout.scale).toBe(1);
    expect(layout.letterbox).toBe(true);
    expect(layout.scroll).toBe(false);
    expect(layout.desiredCenterWidthPx).toBe(terminalPixelWidth({ cols: 40, rows: 24 }, METRICS));
  });

  it('renders 1:1 without letterbox when the grid is exactly the column', () => {
    const layout = computeTerminalViewLayout({
      grid: { cols: 78, rows: 24 },
      metrics: METRICS,
      availableWidthPx: 640,
    });
    // 78*8+16 = 640.
    expect(layout.scale).toBe(1);
    expect(layout.letterbox).toBe(false);
    expect(layout.scroll).toBe(false);
  });

  it('fit-scales a grid wider than the column, and never closes a sidebar to make room', () => {
    const layout = computeTerminalViewLayout({
      grid: { cols: 100, rows: 30 },
      metrics: METRICS,
      availableWidthPx: 640,
      minScale: 0.6,
    });
    // 100*8+16 = 816 > 640; rawScale = 640/816 ≈ 0.784 >= 0.6, so fit-scale.
    expect(layout.scale).toBeCloseTo(640 / 816);
    expect(layout.desiredCenterWidthPx).toBe(640);
    expect(layout.letterbox).toBe(false);
    expect(layout.scroll).toBe(false);
  });

  it('falls back to horizontal scroll when the grid cannot fit at minScale', () => {
    const layout = computeTerminalViewLayout({
      grid: { cols: 400, rows: 50 },
      metrics: METRICS,
      availableWidthPx: 640,
      minScale: 0.6,
    });
    // 400*8+16 = 3216; rawScale = 640/3216 ≈ 0.199 < 0.6 => scroll at minScale.
    expect(layout.scale).toBe(0.6);
    expect(layout.scroll).toBe(true);
  });
});
