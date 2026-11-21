/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * When the TUI view's terminal may be shown (specs/WebUI-Task-Details-Page.md,
 * TDP-AREQ7, operator amendment 2026-11-21: "display the latest state when I
 * switch", never an animation). The terminal writes its backlog hidden, while
 * the panel paints the latest keyframe and the output after it. The gate says
 * when the hidden terminal has caught up and may replace that painting:
 *
 *  - the latest state's PTY offset is known (`target`) and the terminal has
 *    written that many bytes (a live terminal; a recording waits for its end,
 *    so the "[end of recording]" line is there before the swap too);
 *  - or the stream ended;
 *  - without the latest state (no keyframes: an old server, a 404), when the
 *    backlog has drained: no new data for one animation frame after a burst;
 *  - and, so a stalled stream never leaves the view blank, after a quiet
 *    `stallMs` with the latest state painted, or `idleMs` while the latest
 *    state is still on its way (or there is nothing to show).
 *
 * Every reveal waits until the terminal has parsed what was written (`drain`).
 */

export interface CatchUpGateOptions {
  /** Show the real terminal (and drop the painted latest state). */
  reveal(): void;
  /** Calls `done` once the terminal has parsed everything written so far. */
  drain(done: () => void): void;
  /** Reaching `target` alone does not reveal: wait for the end (a recording). */
  untilEnd?: boolean;
  /** With the latest state painted, how long a silent stream waits before revealing anyway. */
  stallMs?: number;
  /** While the latest state is on its way (or there is none and nothing came), how long to wait. */
  idleMs?: number;
  /** Runs `fn` at the next animation frame; returns its cancel. */
  nextFrame?(fn: () => void): () => void;
}

export interface CatchUpGate {
  /** `bytes` PTY bytes were written to the terminal. */
  wrote(bytes: number): void;
  /** A screen snapshot put the terminal at PTY offset `offset`. */
  snapshotAt(offset: number | undefined): void;
  /**
   * The latest state's PTY offset (`null`: unavailable, so reveal once the
   * backlog drains).
   */
  target(offset: number | null): void;
  /** The stream ended. */
  end(): void;
  revealed(): boolean;
  dispose(): void;
}

function defaultNextFrame(fn: () => void): () => void {
  if (typeof requestAnimationFrame === 'function') {
    const id = requestAnimationFrame(() => fn());
    return () => cancelAnimationFrame(id);
  }
  const id = setTimeout(fn, 16);
  return () => clearTimeout(id);
}

export function createCatchUpGate(options: CatchUpGateOptions): CatchUpGate {
  const stallMs = options.stallMs ?? 1500;
  const idleMs = options.idleMs ?? 1000;
  const nextFrame = options.nextFrame ?? defaultNextFrame;
  let offset = 0;
  let wroteAny = false;
  let target: number | null | undefined;
  let ended = false;
  let revealing = false;
  let revealed = false;
  let disposed = false;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let cancelFrame: (() => void) | undefined;

  const clear = () => {
    if (timer !== undefined) clearTimeout(timer);
    timer = undefined;
    cancelFrame?.();
    cancelFrame = undefined;
  };
  const finish = () => {
    if (revealing || disposed) return;
    revealing = true;
    clear();
    options.drain(() => {
      if (disposed || revealed) return;
      revealed = true;
      options.reveal();
    });
  };
  const evaluate = () => {
    if (revealing || disposed) return;
    if (ended) return finish();
    if (typeof target === 'number' && offset >= target && !options.untilEnd) return finish();
    clear();
    if (typeof target === 'number') timer = setTimeout(finish, stallMs);
    // No latest state: reveal once the backlog has drained.
    else if (target === null && wroteAny) cancelFrame = nextFrame(finish);
    // Nothing yet, or the latest state still on its way: wait for it, a while.
    else timer = setTimeout(finish, idleMs);
  };
  evaluate();

  return {
    wrote(bytes) {
      offset += bytes;
      if (bytes > 0) wroteAny = true;
      evaluate();
    },
    snapshotAt(at) {
      if (at !== undefined) offset = at;
      wroteAny = true;
      evaluate();
    },
    target(next) {
      if (target !== undefined) return;
      target = next;
      evaluate();
    },
    end() {
      ended = true;
      evaluate();
    },
    revealed: () => revealed,
    dispose() {
      disposed = true;
      clear();
    },
  };
}
