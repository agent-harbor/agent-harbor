/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Disposes an xterm.js `Terminal` once its pending frame work has run.
 *
 * Works around an xterm 5.5 bug (upstream:
 * https://github.com/xtermjs/xterm.js/issues/5011): `Terminal.reset()` (and
 * `clear()`) call `Viewport.reset()`, which queues
 * `requestAnimationFrame(() => this.syncScrollArea())` without keeping the
 * frame id, so `dispose()` cannot cancel it. When the terminal is disposed
 * before that frame (seen when it is opened and reset in one task, as a seek
 * preview does when its moment is already cached, and the view is left at
 * once), the frame reads `RenderService.dimensions` of the renderer
 * `dispose()` released and throws `Cannot read properties of undefined
 * (reading 'dimensions')` from a frame callback, after its owner is gone.
 *
 * Every viewer therefore disposes its terminal through this function, the one
 * place the workaround lives: it waits until xterm has parsed what was
 * written before (a write may reset it), then for the next animation frame,
 * which runs after any frame xterm queued before it, and only then disposes.
 * The owner stops writing first. Drop this once xterm cancels the frame on
 * dispose.
 */

/** The xterm surface this needs. */
export interface DisposableTerminal {
  write(data: string, callback?: () => void): void;
  dispose(): void;
}

export function disposeTerminal(term: DisposableTerminal): void {
  const dispose = () => {
    try {
      term.dispose();
    } catch {
      /* already disposed */
    }
  };
  if (typeof requestAnimationFrame !== 'function') {
    dispose();
    return;
  }
  try {
    // Checked again when the write lands: the window may be gone by then (a
    // test environment torn down after the viewer unmounted).
    term.write('', () =>
      typeof requestAnimationFrame === 'function' ? requestAnimationFrame(dispose) : dispose(),
    );
  } catch {
    dispose();
  }
}
