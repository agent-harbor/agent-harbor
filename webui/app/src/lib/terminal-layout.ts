/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Terminal-size-aware center-column layout (Session-Viewer-UI-Extensions M8).
 *
 * The agent terminal is a **fixed grid** (cols×rows) taken from the recorded
 * `meta`/`RecResize` or the live `PtyResize` — the WebUI never resizes the
 * shared agent PTY to fit the browser. Instead, switching to the Terminal view
 * adapts the surrounding layout to the grid: it widens the center column and
 * collapses the files sidebar to make room, fit-scales or horizontally scrolls
 * when the grid is still too wide, and letterboxes when it is smaller. The prior
 * layout is restored on switch-back.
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
  /** Total width available to the center column when both sidebars are shown. */
  availableWidthPx: number;
  /** Width reclaimed by collapsing the files sidebar. */
  filesSidebarWidthPx: number;
  /** Chrome padding around the terminal grid (borders/gutters). */
  paddingPx?: number;
  /** Minimum readable scale before switching to horizontal scroll. */
  minScale?: number;
}

export interface TerminalViewLayout {
  /** Natural 1:1 pixel width the grid wants (including padding). */
  gridWidthPx: number;
  gridHeightPx: number;
  /** Whether the files sidebar should be collapsed to widen the center column. */
  collapseFiles: boolean;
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
 * Policy:
 *  - If the grid fits in the currently available width, render 1:1 (letterbox
 *    the leftover) and leave the sidebar as-is.
 *  - Otherwise collapse the files sidebar to reclaim width. If it now fits,
 *    render 1:1.
 *  - If still too wide, fit-scale down to `minScale`.
 *  - If even `minScale` overflows, keep `minScale` and horizontally scroll.
 */
export function computeTerminalViewLayout(input: TerminalViewLayoutInput): TerminalViewLayout {
  const paddingPx = input.paddingPx ?? 16;
  const minScale = input.minScale ?? 0.6;

  const gridWidthPx = terminalPixelWidth(input.grid, input.metrics, paddingPx);
  const gridHeightPx = terminalPixelHeight(input.grid, input.metrics, paddingPx);

  // Fits without touching the sidebar.
  if (gridWidthPx <= input.availableWidthPx) {
    return {
      gridWidthPx,
      gridHeightPx,
      collapseFiles: false,
      desiredCenterWidthPx: gridWidthPx,
      scale: 1,
      letterbox: gridWidthPx < input.availableWidthPx,
      scroll: false,
    };
  }

  // Collapse the files sidebar to reclaim room.
  const widthWithSidebarCollapsed = input.availableWidthPx + input.filesSidebarWidthPx;
  if (gridWidthPx <= widthWithSidebarCollapsed) {
    return {
      gridWidthPx,
      gridHeightPx,
      collapseFiles: true,
      desiredCenterWidthPx: gridWidthPx,
      scale: 1,
      letterbox: gridWidthPx < widthWithSidebarCollapsed,
      scroll: false,
    };
  }

  // Still too wide even with the sidebar collapsed: fit-scale down.
  const rawScale = widthWithSidebarCollapsed / gridWidthPx;
  const scale = Math.max(minScale, rawScale);
  const scroll = rawScale < minScale;
  return {
    gridWidthPx,
    gridHeightPx,
    collapseFiles: true,
    desiredCenterWidthPx: widthWithSidebarCollapsed,
    scale,
    letterbox: false,
    scroll,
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
