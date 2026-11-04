/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Show a window that was created with `show: false` once its first page is
 * ready.
 *
 * `ready-to-show` is the documented way to avoid a visual flash
 * (https://www.electronjs.org/docs/latest/api/browser-window#using-the-ready-to-show-event),
 * but it is tied to the renderer's first paint. Under Wayland (Electron's
 * `--ozone-platform=wayland`) a window that was never mapped has no surface to
 * paint into, so the first paint, and with it `ready-to-show`, never comes:
 * the page loads (`did-finish-load`) and the window stays hidden for good.
 * The packaged Linux AppImage showed exactly that on a private Sway desktop
 * (BPP-M2g in milestones/2026-11-02-Background-Process-Packaging.milestones.org).
 *
 * So the window is shown on whichever comes first: `ready-to-show` (no flash
 * where painting works), or the end of the first load, successful or not
 * (`did-finish-load`, `did-fail-load`). Electron documents `ready-to-show` as
 * usually emitted after `did-finish-load`, so where painting works the window
 * appears about one paint earlier than before, never later.
 */

/** The parts of a BrowserWindow this helper uses (a structural subset). */
export interface ShowableWindow {
  once(event: 'ready-to-show', listener: () => void): unknown;
  isDestroyed(): boolean;
  isVisible(): boolean;
  show(): void;
  webContents: {
    once(event: 'did-finish-load' | 'did-fail-load', listener: () => void): unknown;
  };
}

/** Show `window` the first time it is ready or its first load ends. */
export function showWhenFirstReady(window: ShowableWindow): void {
  let shown = false;
  const show = () => {
    if (shown || window.isDestroyed()) return;
    shown = true;
    if (!window.isVisible()) window.show();
  };
  window.once('ready-to-show', show);
  window.webContents.once('did-finish-load', show);
  window.webContents.once('did-fail-load', show);
}
