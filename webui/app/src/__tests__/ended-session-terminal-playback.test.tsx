/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * An ended session's terminal tab plays back its recording.
 *
 * specs/REST-Service/API.md § "Attach Session Terminal" makes the terminal
 * WebSocket answer `409 no_live_execution` for an ended session ("the session
 * has ended; use the recording replay endpoints"). A browser WebSocket never
 * sees that status — only a failed connection — so the panel kept redialling a
 * socket that is refused by design and showed nothing, for exactly the sessions
 * whose whole terminal is on disk. The panel must play the session's `/pty`
 * stream (which replays `recording.ahr` and ends) instead, and must not replay
 * it again when the stream ends.
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, render } from '@solidjs/testing-library';

import {
  TerminalPanel,
  sessionPtyUrlFromEventsUrl,
  type RecordingEventSource,
  type TerminalSocket,
} from '../components/task-details/TerminalPanel';

const xtermState = vi.hoisted(() => ({
  written: [] as string[],
  resized: [] as [number, number][],
}));

vi.mock('@xterm/xterm', () => ({
  Terminal: class {
    buffer = { active: { baseY: 0, cursorY: 0 } };
    write(data: string | Uint8Array, cb?: () => void) {
      xtermState.written.push(typeof data === 'string' ? data : new TextDecoder().decode(data));
      cb?.();
    }
    onData() {
      return { dispose() {} };
    }
    registerLinkProvider() {
      return { dispose() {} };
    }
    open() {}
    resize(cols: number, rows: number) {
      xtermState.resized.push([cols, rows]);
    }
    dispose() {}
    loadAddon() {}
  },
}));

vi.mock('@xterm/addon-fit', () => ({
  FitAddon: class {
    fit() {}
    dispose() {}
  },
}));

/** An SSE source whose events the test delivers. */
class FakeEventSource {
  listeners: Record<string, ((event: { data: string }) => void)[]> = {};
  closed = false;
  constructor(readonly url: string) {}
  addEventListener(kind: string, fn: (event: { data: string }) => void) {
    (this.listeners[kind] ??= []).push(fn);
  }
  close() {
    this.closed = true;
  }
  emit(payload: unknown) {
    for (const fn of this.listeners['pty'] ?? []) fn({ data: JSON.stringify(payload) });
  }
  /** The server ended the stream (an EventSource reports it as an error). */
  end() {
    for (const fn of this.listeners['error'] ?? []) fn({ data: '' });
  }
}

afterEach(() => {
  cleanup();
  xtermState.written = [];
  xtermState.resized = [];
});

describe('ended session terminal', () => {
  it('plays the recorded terminal from /pty instead of dialling the refused socket', async () => {
    const sources: FakeEventSource[] = [];
    const sockets: TerminalSocket[] = [];
    const grids: { cols: number; rows: number }[] = [];
    render(() => (
      <TerminalPanel
        sessionId="ended-1"
        wsUrl="ws://localhost/api/v1/sessions/ended-1/terminal?mode=observer"
        recordingUrl="/api/v1/sessions/ended-1/pty"
        readOnly
        onGrid={grid => grids.push(grid)}
        createSocket={() => {
          const socket = {
            send() {},
            close() {},
            addEventListener() {},
          } as unknown as TerminalSocket;
          sockets.push(socket);
          return socket;
        }}
        createEventSource={url => {
          const source = new FakeEventSource(url);
          sources.push(source);
          return source as unknown as RecordingEventSource;
        }}
      />
    ));

    await vi.waitFor(() => expect(sources).toHaveLength(1));
    const source = sources[0]!;
    expect(source.url).toBe('/api/v1/sessions/ended-1/pty');

    source.emit({ type: 'terminal_resize', cols: 100, rows: 30 });
    source.emit({ type: 'terminal', encoding: 'base64', data: btoa('recorded-marker-7f') });
    await vi.waitFor(() => expect(xtermState.written.join('')).toContain('recorded-marker-7f'));
    expect(xtermState.resized).toContainEqual([100, 30]);
    expect(grids).toContainEqual({ cols: 100, rows: 30 });

    // The replay ends; it is not dialled again, and the live socket never was.
    source.end();
    expect(source.closed).toBe(true);
    expect(xtermState.written.join('')).toContain('[end of recording]');
    await new Promise(resolve => setTimeout(resolve, 50));
    expect(sources).toHaveLength(1);
    expect(sockets, 'an ended session must not dial the terminal WebSocket').toHaveLength(0);
  });

  it('derives /pty from the events URL, keeping its scoping', () => {
    expect(sessionPtyUrlFromEventsUrl('/api/v1/sessions/s-1/events')).toBe(
      '/api/v1/sessions/s-1/pty',
    );
    expect(sessionPtyUrlFromEventsUrl('https://h/api/v1/sessions/s-1/events?team=t-1')).toBe(
      'https://h/api/v1/sessions/s-1/pty?team=t-1',
    );
  });
});
