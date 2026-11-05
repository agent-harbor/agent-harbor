/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * What a terminal panel tells the server about itself as one of a session's
 * viewers (`specs/WebUI-Terminal-Size.md`, TSIZE-AREQ1 to TSIZE-AREQ3): the
 * grid its area holds at its fixed font, and whether it is active — its page
 * visible, and focused or used within the idle window. The server sizes the
 * session's PTY to the smallest grid of its active viewers.
 *
 * A report is sent when the panel connects and whenever the grid or the
 * activity changes; a burst of size changes (a window being dragged) is
 * reported once, after it settles.
 */

/** A viewer report, as the terminal WebSocket's `viewer` frame carries it. */
export interface ViewerFrame {
  type: 'viewer';
  cols: number;
  rows: number;
  active: boolean;
}

/** How long a panel counts as active after its last focus or input. */
export const DEFAULT_IDLE_MS = 15 * 60 * 1000;

/** How long size changes must settle before they are reported. */
export const RESIZE_SETTLE_MS = 150;

export interface ViewerReporterOptions {
  /** The grid the panel's area holds at its fixed font, when measurable. */
  measure: () => { cols: number; rows: number } | undefined;
  /** Send a frame to the server. */
  send: (frame: ViewerFrame) => void;
  /** Whether the page is visible now. */
  visible: () => boolean;
  /** Whether the panel holds keyboard focus now: a focused panel stays
   * active however long its user only watches. */
  focused?: () => boolean;
  idleMs?: number;
  settleMs?: number;
  now?: () => number;
  setTimer?: (callback: () => void, ms: number) => unknown;
  clearTimer?: (handle: unknown) => void;
}

export interface ViewerReporter {
  /** The panel's socket opened: report from scratch. */
  connected(): void;
  /** The panel's socket closed: nothing is sent until it opens again. */
  disconnected(): void;
  /** The panel had focus or input. */
  activity(): void;
  /** The page's visibility changed. */
  visibilityChanged(): void;
  /** The panel's area changed size. */
  resized(): void;
  dispose(): void;
}

export function createViewerReporter(options: ViewerReporterOptions): ViewerReporter {
  const idleMs = options.idleMs ?? DEFAULT_IDLE_MS;
  const settleMs = options.settleMs ?? RESIZE_SETTLE_MS;
  const now = options.now ?? (() => Date.now());
  const setTimer = options.setTimer ?? ((cb, ms) => setTimeout(cb, ms));
  const clearTimer =
    options.clearTimer ?? (handle => clearTimeout(handle as ReturnType<typeof setTimeout>));

  // The panel opens because someone looks at it.
  let lastActivity = now();
  let last: ViewerFrame | undefined;
  // Nothing is reported before a connection is open to report it on.
  let connected = false;
  let resizeTimer: unknown;
  let idleTimer: unknown;

  const focused = options.focused ?? (() => false);
  const isActive = () => options.visible() && (focused() || now() - lastActivity < idleMs);

  const report = (force: boolean) => {
    if (!connected) return;
    const grid = options.measure();
    const measurable = !!grid && grid.cols > 0 && grid.rows > 0;
    // A panel that cannot be measured is not on screen (hidden behind
    // another view): it stops counting, at the grid it last had.
    if (!measurable && !last) return;
    const frame: ViewerFrame = measurable
      ? {
          type: 'viewer',
          cols: Math.floor(grid.cols),
          rows: Math.floor(grid.rows),
          active: isActive(),
        }
      : { ...last!, active: false };
    if (
      !force &&
      last &&
      last.cols === frame.cols &&
      last.rows === frame.rows &&
      last.active === frame.active
    ) {
      return;
    }
    last = frame;
    options.send(frame);
  };

  // Becoming idle is a change too: report it when the window runs out.
  const armIdle = () => {
    if (idleTimer !== undefined) clearTimer(idleTimer);
    idleTimer = setTimer(() => {
      idleTimer = undefined;
      report(false);
    }, idleMs);
  };
  armIdle();

  return {
    connected() {
      connected = true;
      report(true);
    },
    disconnected() {
      connected = false;
    },
    activity() {
      lastActivity = now();
      armIdle();
      // Typing into an active panel changes nothing to report, and measuring
      // the pane on every keystroke costs a layout read (TSIZE-AREQ8).
      if (last?.active) return;
      report(false);
    },
    visibilityChanged() {
      report(false);
    },
    resized() {
      if (resizeTimer !== undefined) clearTimer(resizeTimer);
      resizeTimer = setTimer(() => {
        resizeTimer = undefined;
        report(false);
      }, settleMs);
    },
    dispose() {
      if (resizeTimer !== undefined) clearTimer(resizeTimer);
      if (idleTimer !== undefined) clearTimer(idleTimer);
    },
  };
}
