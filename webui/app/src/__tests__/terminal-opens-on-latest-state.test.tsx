/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The TUI view opens on the latest state, never as an animation (TDP-AREQ7,
 * operator amendment 2026-11-21: "I don't want to see it like an animation,
 * but rather to display the latest state when I switch"). The panel paints the
 * latest keyframe and the output after it at once, writes the backlog into
 * its terminal hidden, and swaps to that terminal once it has caught up (by
 * PTY byte offset) or the stream ended. Without keyframes it shows the
 * terminal once the backlog has drained. No frame of the backlog is ever
 * written into a visible terminal.
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, render, screen } from '@solidjs/testing-library';

import type { TerminalAtMoment } from '@agent-harbor/webui-shared/lib/terminal-keyframes';

import {
  TerminalPanel,
  type RecordingEventSource,
  type TerminalSocket,
} from '../components/task-details/TerminalPanel';
import { createCatchUpGate } from '../lib/terminal-catch-up';

interface Write {
  term: number;
  /** Written into the TUI view's own terminal (not the painted latest state). */
  panel: boolean;
  text: string;
  /** Whether the element the terminal was opened in was shown at the write. */
  visible: boolean;
}

const xterm = vi.hoisted(() => ({ writes: [] as Write[], count: 0 }));

/** Shown when neither it nor an ancestor is `visibility: hidden` (jsdom has no layout). */
function shown(element: HTMLElement | undefined): boolean {
  for (let node = element ?? null; node; node = node.parentElement) {
    if (node.style.visibility === 'hidden') return false;
  }
  return element !== undefined;
}

vi.mock('@xterm/xterm', () => ({
  Terminal: class {
    id = ++xterm.count;
    host: HTMLElement | undefined;
    buffer = { active: { baseY: 0, cursorY: 0 } };
    write(data: string | Uint8Array, cb?: () => void) {
      const text = typeof data === 'string' ? data : new TextDecoder().decode(data);
      if (text)
        xterm.writes.push({
          term: this.id,
          panel: this.host?.dataset['testid'] === 'terminal-panel',
          text,
          visible: shown(this.host),
        });
      cb?.();
    }
    onData() {
      return { dispose() {} };
    }
    registerLinkProvider() {
      return { dispose() {} };
    }
    open(host: HTMLElement) {
      this.host = host;
    }
    resize() {}
    reset() {}
    focus() {}
    dispose() {}
  },
}));

class FakeEventSource {
  listeners: Record<string, ((event: { data: string }) => void)[]> = {};
  addEventListener(kind: string, fn: (event: { data: string }) => void) {
    (this.listeners[kind] ??= []).push(fn);
  }
  close() {}
  emit(text: string) {
    const payload = { type: 'terminal', encoding: 'base64', data: btoa(text) };
    for (const fn of this.listeners['pty'] ?? []) fn({ data: JSON.stringify(payload) });
  }
  end() {
    for (const fn of this.listeners['error'] ?? []) fn({ data: '' });
  }
}

class FakeSocket {
  listeners: Record<string, ((event: { data: string }) => void)[]> = {};
  addEventListener(kind: string, fn: (event: { data: string }) => void) {
    (this.listeners[kind] ??= []).push(fn);
  }
  send() {}
  close() {}
  pty(text: string) {
    for (const fn of this.listeners['message'] ?? [])
      fn({ data: JSON.stringify({ type: 'pty', data: btoa(text) }) });
  }
}

/** The backlog: 40 lines, `line 00` … `line 39`. */
const BACKLOG = Array.from({ length: 40 }, (_, i) => `line ${String(i).padStart(2, '0')}\r\n`);
const BACKLOG_BYTES = BACKLOG.join('').length;

/** The latest state: a keyframe at line 30's byte and the ten lines after it. */
function latestMoment(): TerminalAtMoment {
  const keyframeAt = BACKLOG.slice(0, 30).join('').length;
  return {
    atMs: Number.MAX_SAFE_INTEGER,
    keyframe: { index: 3, tMs: 3000, byteOff: keyframeAt, cols: 80, rows: 24 },
    screen: 'LATEST-SCREEN',
    output: [
      {
        kind: 'data',
        tMs: 3900,
        byteOff: keyframeAt,
        dataBase64: btoa(BACKLOG.slice(30).join('')),
      },
    ],
  };
}

const backlogWrites = () => xterm.writes.filter(w => w.panel && w.text.includes('line'));
const panel = () => screen.getByTestId('terminal-panel');

afterEach(() => {
  cleanup();
  xterm.writes = [];
  xterm.count = 0;
});

describe('the TUI view opens on the latest state', () => {
  it('paints the latest state first, writes the recording hidden, and swaps at its end', async () => {
    const sources: FakeEventSource[] = [];
    render(() => (
      <TerminalPanel
        sessionId="ended-1"
        wsUrl="ws://localhost/terminal"
        recordingUrl="/api/v1/sessions/ended-1/pty"
        readOnly
        createEventSource={() => {
          const source = new FakeEventSource();
          sources.push(source);
          return source as unknown as RecordingEventSource;
        }}
        loadLatest={async () => latestMoment()}
      />
    ));
    await vi.waitFor(() => expect(sources).toHaveLength(1));
    // The latest state is on screen before any of the backlog is written.
    await vi.waitFor(() => expect(screen.getByTestId('terminal-latest-state')).toBeTruthy());
    await vi.waitFor(() =>
      expect(xterm.writes.some(w => w.text === 'LATEST-SCREEN' && w.visible && !w.panel)).toBe(
        true,
      ),
    );
    expect(panel().dataset['caughtUp']).toBe('false');

    for (const line of BACKLOG) sources[0]!.emit(line);
    await new Promise(resolve => setTimeout(resolve, 50));
    // Caught up by offset, but a recording waits for its end (its last line).
    expect(panel().dataset['caughtUp']).toBe('false');
    sources[0]!.end();

    await vi.waitFor(() => expect(panel().dataset['caughtUp']).toBe('true'));
    expect(screen.queryByTestId('terminal-latest-state')).toBeNull();
    expect(backlogWrites().length).toBeGreaterThan(0);
    expect(
      backlogWrites().every(w => !w.visible),
      'a backlog frame was written in view',
    ).toBe(true);
    // Written in large batches, not frame by frame.
    expect(
      backlogWrites()
        .map(w => w.text)
        .join(''),
    ).toBe(BACKLOG.join(''));
    // The painting ends as the terminal does.
    expect(xterm.writes.some(w => w.text.includes('[end of recording]') && !w.panel)).toBe(true);
  });

  it('swaps a live terminal once it has written up to the latest state', async () => {
    const sockets: FakeSocket[] = [];
    render(() => (
      <TerminalPanel
        sessionId="live-1"
        wsUrl="ws://localhost/terminal"
        createSocket={() => {
          const socket = new FakeSocket();
          sockets.push(socket);
          return socket as unknown as TerminalSocket;
        }}
        loadLatest={async () => latestMoment()}
      />
    ));
    await vi.waitFor(() => expect(sockets).toHaveLength(1));
    await vi.waitFor(() => expect(screen.getByTestId('terminal-latest-state')).toBeTruthy());
    for (const line of BACKLOG.slice(0, 39)) sockets[0]!.pty(line);
    await new Promise(resolve => setTimeout(resolve, 50));
    expect(panel().dataset['caughtUp']).toBe('false');
    sockets[0]!.pty(BACKLOG[39]!);
    await vi.waitFor(() => expect(panel().dataset['caughtUp']).toBe('true'));
    expect(screen.queryByTestId('terminal-latest-state')).toBeNull();
    expect(backlogWrites().every(w => !w.visible)).toBe(true);
    // Live output after the swap is written in view.
    sockets[0]!.pty('line after\r\n');
    expect(xterm.writes.at(-1)).toMatchObject({ text: 'line after\r\n', visible: true });
  });

  it('without keyframes, shows the terminal once the backlog has drained', async () => {
    const sockets: FakeSocket[] = [];
    render(() => (
      <TerminalPanel
        sessionId="old-server"
        wsUrl="ws://localhost/terminal"
        createSocket={() => {
          const socket = new FakeSocket();
          sockets.push(socket);
          return socket as unknown as TerminalSocket;
        }}
        loadLatest={() => Promise.reject(new Error('recording/keyframes: 404'))}
      />
    ));
    await vi.waitFor(() => expect(sockets).toHaveLength(1));
    await new Promise(resolve => setTimeout(resolve, 0));
    for (const line of BACKLOG) sockets[0]!.pty(line);
    expect(panel().dataset['caughtUp']).toBe('false');
    await vi.waitFor(() => expect(panel().dataset['caughtUp']).toBe('true'));
    expect(screen.queryByTestId('terminal-latest-state')).toBeNull();
    expect(backlogWrites()).toHaveLength(BACKLOG.length);
    expect(backlogWrites().every(w => !w.visible)).toBe(true);
    expect(BACKLOG_BYTES).toBeGreaterThan(0);
  });
});

describe('createCatchUpGate', () => {
  const gate = (options: { untilEnd?: boolean } = {}) => {
    const log: string[] = [];
    let frame: (() => void) | undefined;
    const g = createCatchUpGate({
      reveal: () => log.push('reveal'),
      drain: done => done(),
      nextFrame: fn => {
        frame = fn;
        return () => (frame = undefined);
      },
      stallMs: 1000,
      idleMs: 1000,
      ...options,
    });
    return { g, log, runFrame: () => frame?.() };
  };

  it('reveals at the target offset, counting from a snapshot', () => {
    const { g, log } = gate();
    g.target(100);
    g.wrote(60);
    expect(log).toEqual([]);
    g.snapshotAt(120);
    expect(log).toEqual(['reveal']);
  });

  it('waits for the end when asked, and reveals once', () => {
    const { g, log } = gate({ untilEnd: true });
    g.target(10);
    g.wrote(10);
    expect(log).toEqual([]);
    g.end();
    g.end();
    expect(log).toEqual(['reveal']);
  });

  it('without a target, reveals one frame after the last write', () => {
    const { g, log, runFrame } = gate();
    g.target(null);
    g.wrote(5);
    g.wrote(5);
    expect(log).toEqual([]);
    runFrame();
    expect(log).toEqual(['reveal']);
  });

  it('a snapshot without its offset is caught up', () => {
    const { g, log } = gate();
    g.target(1000);
    g.snapshotAt(undefined);
    expect(log).toEqual(['reveal']);
  });

  it('a live stream that never reaches the target nor goes quiet is revealed at the deadline', () => {
    vi.useFakeTimers();
    try {
      const { g, log } = gate();
      g.target(1_000_000);
      for (let ms = 0; ms < 3900; ms += 100) {
        g.wrote(10);
        vi.advanceTimersByTime(100);
      }
      expect(log).toEqual([]);
      g.wrote(10);
      vi.advanceTimersByTime(100);
      expect(log).toEqual(['reveal']);
    } finally {
      vi.useRealTimers();
    }
  });

  it('a stalled stream is revealed anyway', () => {
    vi.useFakeTimers();
    try {
      const { g, log } = gate();
      g.target(1000);
      g.wrote(10);
      vi.advanceTimersByTime(999);
      expect(log).toEqual([]);
      vi.advanceTimersByTime(1);
      expect(log).toEqual(['reveal']);
    } finally {
      vi.useRealTimers();
    }
  });
});
