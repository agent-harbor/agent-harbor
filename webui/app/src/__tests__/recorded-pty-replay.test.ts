/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The TUI view's stand-in recording (`createRecordedPtySource`): it replays a
 * recorded `/pty` stream frame by frame, paced by the recorded timestamps with
 * every pause capped, then ends the stream as an `EventSource` reports it.
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { CODEX_ALL_EVENTS } from '../stories/fixtures/recorded';
import { createRecordedPtySource } from '../stories/pages/task-details-mock-services';

describe('createRecordedPtySource', () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  it('replays every recorded frame in order, then ends', () => {
    const frames = CODEX_ALL_EVENTS.ptyFrames;
    const source = createRecordedPtySource(frames, 400);
    const seen: string[] = [];
    let ended = 0;
    source.addEventListener('pty', event => seen.push(event.data));
    source.addEventListener('error', () => (ended += 1));
    vi.advanceTimersByTime(frames.length * 400 + 1);
    expect(seen).toEqual(frames.map(frame => JSON.stringify(frame)));
    expect(ended).toBe(1);
  });

  it('keeps the recorded pace, capped', () => {
    const frames = [
      { type: 'terminal_resize' as const, cols: 80, rows: 24, timestamp: 0 },
      { type: 'terminal' as const, encoding: 'base64' as const, data: 'YQ==', timestamp: 100 },
      { type: 'terminal' as const, encoding: 'base64' as const, data: 'Yg==', timestamp: 60_000 },
    ];
    const source = createRecordedPtySource(frames, 400);
    const seen: number[] = [];
    source.addEventListener('pty', () => seen.push(Date.now()));
    const start = Date.now();
    vi.advanceTimersByTime(1000);
    expect(seen.map(at => at - start)).toEqual([0, 100, 500]);
  });

  it('stops when the panel closes it', () => {
    const source = createRecordedPtySource(CODEX_ALL_EVENTS.ptyFrames, 400);
    let frames = 0;
    let ended = false;
    source.addEventListener('pty', () => (frames += 1));
    source.addEventListener('error', () => (ended = true));
    vi.advanceTimersByTime(0);
    source.close();
    vi.advanceTimersByTime(60_000);
    expect(frames).toBe(1);
    expect(ended).toBe(false);
  });
});
