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
  it('renders 1:1 and letterboxes when the grid fits without touching the sidebar', () => {
    const layout = computeTerminalViewLayout({
      grid: { cols: 40, rows: 24 },
      metrics: METRICS,
      availableWidthPx: 640,
      filesSidebarWidthPx: 384,
    });
    // 40*8+16 = 336, fits in 640.
    expect(layout.collapseFiles).toBe(false);
    expect(layout.scale).toBe(1);
    expect(layout.letterbox).toBe(true);
    expect(layout.scroll).toBe(false);
    expect(layout.desiredCenterWidthPx).toBe(terminalPixelWidth({ cols: 40, rows: 24 }, METRICS));
  });

  it('collapses the files sidebar to fit a wider grid at 1:1', () => {
    const layout = computeTerminalViewLayout({
      grid: { cols: 100, rows: 30 },
      metrics: METRICS,
      availableWidthPx: 640,
      filesSidebarWidthPx: 384,
    });
    // 100*8+16 = 816 > 640 but <= 640+384 = 1024.
    expect(layout.collapseFiles).toBe(true);
    expect(layout.scale).toBe(1);
    expect(layout.scroll).toBe(false);
    expect(layout.desiredCenterWidthPx).toBe(816);
  });

  it('fit-scales when the grid overflows even with the sidebar collapsed', () => {
    const layout = computeTerminalViewLayout({
      grid: { cols: 200, rows: 50 },
      metrics: METRICS,
      availableWidthPx: 640,
      filesSidebarWidthPx: 384,
      minScale: 0.6,
    });
    // 200*8+16 = 1616 > 1024; rawScale = 1024/1616 ≈ 0.634 >= 0.6, so fit-scale.
    expect(layout.collapseFiles).toBe(true);
    expect(layout.scale).toBeGreaterThan(0.6);
    expect(layout.scale).toBeLessThan(1);
    expect(layout.scroll).toBe(false);
  });

  it('falls back to horizontal scroll when the grid cannot fit at minScale', () => {
    const layout = computeTerminalViewLayout({
      grid: { cols: 400, rows: 50 },
      metrics: METRICS,
      availableWidthPx: 640,
      filesSidebarWidthPx: 384,
      minScale: 0.6,
    });
    // 400*8+16 = 3216; rawScale = 1024/3216 ≈ 0.318 < 0.6 => scroll.
    expect(layout.collapseFiles).toBe(true);
    expect(layout.scale).toBe(0.6);
    expect(layout.scroll).toBe(true);
  });
});
