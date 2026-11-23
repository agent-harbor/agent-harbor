/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The TUI view's stand-in recording (`createRecordedPtySource`,
 * `createRecordedTerminalSocket`): it delivers a recorded `/pty` stream as the
 * real server sends a backlog — every frame at once — and then ends it (an
 * ended session) or keeps the socket open (a running one). Pacing by the
 * recorded timestamps is a named option for a live-typing demo, off by
 * default (TDP-AREQ7, operator amendment 2026-11-21).
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { CODEX_ALL_EVENTS } from '../stories/fixtures/recorded';
import {
  createRecordedPtySource,
  createRecordedTerminalSocket,
} from '../stories/pages/task-details-mock-services';

const PACED_FRAMES = [
  { type: 'terminal_resize' as const, cols: 80, rows: 24, timestamp: 0 },
  { type: 'terminal' as const, encoding: 'base64' as const, data: 'YQ==', timestamp: 100 },
  { type: 'terminal' as const, encoding: 'base64' as const, data: 'Yg==', timestamp: 60_000 },
];

describe('createRecordedPtySource', () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  it('delivers every recorded frame at once, in order, then ends', () => {
    const frames = CODEX_ALL_EVENTS.ptyFrames;
    const source = createRecordedPtySource(frames);
    const seen: string[] = [];
    let ended = 0;
    source.addEventListener('pty', event => seen.push(event.data));
    source.addEventListener('error', () => (ended += 1));
    vi.advanceTimersByTime(0);
    expect(seen).toEqual(frames.map(frame => JSON.stringify(frame)));
    expect(ended).toBe(1);
  });

  it('keeps the recorded pace, capped, only when a live-typing demo asks', () => {
    const source = createRecordedPtySource(PACED_FRAMES, { liveTyping: { maxGapMs: 400 } });
    const seen: number[] = [];
    source.addEventListener('pty', () => seen.push(Date.now()));
    const start = Date.now();
    vi.advanceTimersByTime(1000);
    expect(seen.map(at => at - start)).toEqual([0, 100, 500]);
  });

  it('stops when the panel closes it', () => {
    const source = createRecordedPtySource(CODEX_ALL_EVENTS.ptyFrames);
    let frames = 0;
    let ended = false;
    source.addEventListener('pty', () => (frames += 1));
    source.addEventListener('error', () => (ended = true));
    source.close();
    vi.advanceTimersByTime(60_000);
    expect(frames).toBe(0);
    expect(ended).toBe(false);
  });
});

describe('createRecordedTerminalSocket', () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  it('opens, sends the whole recording at once, and stays open', () => {
    const socket = createRecordedTerminalSocket(PACED_FRAMES);
    const events: string[] = [];
    let closedBySocket = false;
    socket.addEventListener('open', () => events.push('open'));
    socket.addEventListener('message', event => events.push(event.data));
    socket.addEventListener('close', () => (closedBySocket = true));
    vi.advanceTimersByTime(0);
    expect(events).toEqual([
      'open',
      JSON.stringify({ type: 'resize', cols: 80, rows: 24 }),
      JSON.stringify({ type: 'pty', data: 'YQ==' }),
      JSON.stringify({ type: 'pty', data: 'Yg==' }),
    ]);
    vi.advanceTimersByTime(120_000);
    expect(events).toHaveLength(4);
    expect(closedBySocket).toBe(false);
  });
});
