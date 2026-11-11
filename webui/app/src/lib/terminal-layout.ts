/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Terminal-size-aware center-column layout (Session-Viewer-UI-Extensions M8).
 *
 * The agent terminal is a **fixed grid** (cols×rows) taken from the recorded
 * `meta`/`RecResize` or the live `PtyResize` — the WebUI never resizes the
 * shared agent PTY to fit the browser. The Terminal view fits the grid into the
 * center column as the sidebars leave it: it renders 1:1 and letterboxes when
 * the grid is smaller, fit-scales when it is somewhat wider, and horizontally
 * scrolls when even the minimum scale does not fit. It never closes a sidebar
 * (TDP-AREQ16).
 *
 * These are pure functions so the sizing policy is unit-testable without a DOM.
 */

export interface TerminalGrid {
  cols: number;
  rows: number;
}

export interface CellMetrics {
  /** Pixel width of a single character cell at the chosen legible font. */
  cellWidthPx: number;
  /** Pixel height of a single character cell (line height). */
  cellHeightPx: number;
}

export interface TerminalViewLayoutInput {
  grid: TerminalGrid;
  metrics: CellMetrics;
  /** Width the center column has, with the sidebars as the viewer has them. */
  availableWidthPx: number;
  /** Chrome padding around the terminal grid (borders/gutters). */
  paddingPx?: number;
  /** Minimum readable scale before switching to horizontal scroll. */
  minScale?: number;
}

export interface TerminalViewLayout {
  /** Natural 1:1 pixel width the grid wants (including padding). */
  gridWidthPx: number;
  gridHeightPx: number;
  /** The width the center column should request for the terminal. */
  desiredCenterWidthPx: number;
  /** Fit-scale factor in (0, 1]; 1 means render at 1:1. */
  scale: number;
  /** True when the grid is narrower than the column (extra space → letterbox). */
  letterbox: boolean;
  /** True when even the minimum scale cannot fit and the grid must scroll. */
  scroll: boolean;
}

/** The 1:1 pixel width a grid occupies, including chrome padding. */
export function terminalPixelWidth(
  grid: TerminalGrid,
  metrics: CellMetrics,
  paddingPx = 16,
): number {
  return Math.ceil(grid.cols * metrics.cellWidthPx) + paddingPx;
}

/** The 1:1 pixel height a grid occupies, including chrome padding. */
export function terminalPixelHeight(
  grid: TerminalGrid,
  metrics: CellMetrics,
  paddingPx = 16,
): number {
  return Math.ceil(grid.rows * metrics.cellHeightPx) + paddingPx;
}

/**
 * Decide how the center column should accommodate the fixed terminal grid.
 *
 * Policy, within the width the center column has:
 *  - If the grid fits, render 1:1 and letterbox the leftover.
 *  - Otherwise fit-scale down to `minScale`, which is the least the terminal
 *    may be shrunk to and still be readable.
 *  - If even `minScale` overflows, keep `minScale` and horizontally scroll.
 */
export function computeTerminalViewLayout(input: TerminalViewLayoutInput): TerminalViewLayout {
  const paddingPx = input.paddingPx ?? 16;
  const minScale = input.minScale ?? 0.6;

  const gridWidthPx = terminalPixelWidth(input.grid, input.metrics, paddingPx);
  const gridHeightPx = terminalPixelHeight(input.grid, input.metrics, paddingPx);

  if (gridWidthPx <= input.availableWidthPx) {
    return {
      gridWidthPx,
      gridHeightPx,
      desiredCenterWidthPx: gridWidthPx,
      scale: 1,
      letterbox: gridWidthPx < input.availableWidthPx,
      scroll: false,
    };
  }

  const rawScale = input.availableWidthPx / gridWidthPx;
  return {
    gridWidthPx,
    gridHeightPx,
    desiredCenterWidthPx: input.availableWidthPx,
    scale: Math.max(minScale, rawScale),
    letterbox: false,
    scroll: rawScale < minScale,
  };
}

/** The terminal's font size. It is fixed: the browser never scales it (TDP-AREQ10). */
export const TERMINAL_FONT_PX = 13;

export interface ViewerGridInput {
  /** The space the terminal may use (the pane's content box). */
  widthPx: number;
  heightPx: number;
  /** The size of one cell at the fixed font. */
  cellWidthPx: number;
  cellHeightPx: number;
}

/**
 * This viewer's size: the whole cells its pane holds at the fixed font, "like a
 * real terminal" (operator, 2026-11-05: "the browser should not scale the font.
 * The browser should compute effective size by keeping the fonts at a fixed
 * size"). It is reported to the terminal sizing work, which sizes the agent's
 * pty as the minimum over the active viewers. A pane with no size (hidden, or a
 * warm page) has no viewer grid.
 */
export function viewerGridForPane(input: ViewerGridInput): TerminalGrid | null {
  if (!(input.widthPx > 0) || !(input.heightPx > 0)) return null;
  if (!(input.cellWidthPx > 0) || !(input.cellHeightPx > 0)) return null;
  return {
    cols: Math.max(1, Math.floor(input.widthPx / input.cellWidthPx)),
    rows: Math.max(1, Math.floor(input.heightPx / input.cellHeightPx)),
  };
}
