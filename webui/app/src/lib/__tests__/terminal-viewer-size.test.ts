/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TDP-AREQ10 (specs/WebUI-Task-Details-Page.md): the browser does not scale the
 * font ("the browser should not scale the font. The browser should compute
 * effective size by keeping the fonts at a fixed size, like a real terminal",
 * operator, 2026-11-05). A viewer's size is the number of whole cells its pane
 * holds at the fixed font; the terminal sizing work takes the minimum over the
 * active viewers.
 *
 * Mocks: none; the function is pure.
 */

import { describe, expect, it } from 'vitest';

import { viewerGridForPane } from '../terminal-layout';

const CELL = { cellWidthPx: 8, cellHeightPx: 16 };

describe('viewerGridForPane', () => {
  it('tdp_areq10_counts_whole_cells_that_fit_the_pane', () => {
    expect(viewerGridForPane({ widthPx: 805, heightPx: 487, ...CELL })).toEqual({
      cols: 100,
      rows: 30,
    });
  });

  it('tdp_areq10_a_sidebar_narrowing_the_pane_lowers_the_columns_not_the_font', () => {
    const wide = viewerGridForPane({ widthPx: 900, heightPx: 700, ...CELL })!;
    const narrow = viewerGridForPane({ widthPx: 560, heightPx: 700, ...CELL })!;
    expect(narrow.cols).toBeLessThan(wide.cols);
    expect(narrow.rows).toBe(wide.rows);
    // The cell size is an input, never an output: nothing here chooses a font.
    expect(Object.keys(narrow).sort()).toEqual(['cols', 'rows']);
  });

  it('tdp_areq10_a_pane_with_no_size_has_no_viewer_grid', () => {
    expect(viewerGridForPane({ widthPx: 0, heightPx: 0, ...CELL })).toBeNull();
    expect(
      viewerGridForPane({ widthPx: 500, heightPx: 400, cellWidthPx: 0, cellHeightPx: 16 }),
    ).toBeNull();
  });

  it('tdp_areq10_a_pane_smaller_than_one_cell_still_reports_one_cell', () => {
    expect(viewerGridForPane({ widthPx: 3, heightPx: 5, ...CELL })).toEqual({ cols: 1, rows: 1 });
  });
});
