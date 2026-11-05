/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TDP-AREQ10 (specs/WebUI-Task-Details-Page.md): the terminal pane takes the
 * place of the activity column and the agent's fixed grid never exceeds it. The
 * agent's PTY is not resized, so the viewer fits the grid by choosing the
 * largest font at which every column and row is inside the pane.
 *
 * Mocks: none; the function is pure.
 */

import { describe, expect, it } from 'vitest';

import { fitFontSizePx } from '../terminal-layout';

// A typical monospace font: a cell is 0.6 em wide and 1.2 em high.
const RATIOS = { cellWidthPerFontPx: 0.6, lineHeightPerFontPx: 1.2 };

describe('fitFontSizePx', () => {
  it('tdp_areq10_keeps_the_normal_font_when_the_grid_fits', () => {
    // 80x24 at 13px needs 624 x 375.
    expect(fitFontSizePx({ cols: 80, rows: 24, widthPx: 900, heightPx: 600, ...RATIOS })).toBe(13);
  });

  it('tdp_areq10_shrinks_the_font_until_every_column_is_inside_a_narrower_pane', () => {
    const size = fitFontSizePx({ cols: 80, rows: 24, widthPx: 400, heightPx: 600, ...RATIOS });
    expect(size).toBeLessThan(13);
    expect(80 * size * RATIOS.cellWidthPerFontPx).toBeLessThanOrEqual(400);
  });

  it('tdp_areq10_shrinks_the_font_until_every_row_is_inside_a_shorter_pane', () => {
    const size = fitFontSizePx({ cols: 80, rows: 40, widthPx: 900, heightPx: 400, ...RATIOS });
    expect(size).toBeLessThan(13);
    expect(40 * size * RATIOS.lineHeightPerFontPx).toBeLessThanOrEqual(400);
  });

  it('tdp_areq10_a_sidebar_opening_narrows_the_pane_and_the_font_follows_it_down_and_back_up', () => {
    const at = (widthPx: number) =>
      fitFontSizePx({ cols: 100, rows: 30, widthPx, heightPx: 700, ...RATIOS });
    const wide = at(900);
    const narrow = at(560);
    expect(narrow).toBeLessThan(wide);
    expect(at(900)).toBe(wide);
  });

  it('tdp_areq10_never_goes_below_the_minimum_legible_font', () => {
    expect(fitFontSizePx({ cols: 200, rows: 24, widthPx: 100, heightPx: 600, ...RATIOS })).toBe(6);
  });

  it('tdp_areq10_an_unmeasured_pane_keeps_the_normal_font', () => {
    expect(fitFontSizePx({ cols: 80, rows: 24, widthPx: 0, heightPx: 0, ...RATIOS })).toBe(13);
  });
});
