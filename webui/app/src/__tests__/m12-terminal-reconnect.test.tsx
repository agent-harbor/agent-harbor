/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Fleet-Connect M12: the terminal reconnects and repaints after a drop.
 *
 * A terminal that went dead on the first network blip would be useless on a
 * laptop. The server replays backlog on every attach, so what a reconnect has
 * to do is happen at all — and then the repaint comes for free.
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, render } from '@solidjs/testing-library';

import { TerminalPanel, type TerminalSocket } from '../components/task-details/TerminalPanel';

const xtermState = vi.hoisted(() => ({ written: [] as string[] }));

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
    onResize() {
      return { dispose() {} };
    }
    registerLinkProvider() {
      return { dispose() {} };
    }
    open() {}
    resize() {}
    focus() {}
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

/** A socket whose lifecycle the test drives. */
class FakeSocket {
  listeners: Record<string, ((event: unknown) => void)[]> = {};
  closed = false;

  addEventListener(kind: string, fn: (event: unknown) => void) {
    (this.listeners[kind] ??= []).push(fn);
  }
  send() {}
  close() {
    this.closed = true;
  }
  /** Deliver a server frame. */
  emit(payload: unknown) {
    for (const fn of this.listeners['message'] ?? []) fn({ data: JSON.stringify(payload) });
  }
  /** Sever the transport, as a dropped connection would. */
  drop() {
    for (const fn of this.listeners['close'] ?? []) fn({});
  }
}

/** The nth socket, asserted to exist — the tests await its creation first. */
function socketAt(sockets: FakeSocket[], index: number): FakeSocket {
  const socket = sockets[index];
  if (!socket) throw new Error(`expected a socket at index ${index}`);
  return socket;
}

afterEach(() => {
  cleanup();
  xtermState.written = [];
  vi.useRealTimers();
});

describe('Fleet-Connect M12 — transport loss', () => {
  it('the terminal panel replays backlog after a transport drop', async () => {
    vi.useFakeTimers();
    const sockets: FakeSocket[] = [];
    render(() => (
      <TerminalPanel
        sessionId="s-1"
        wsUrl="ws://localhost/api/v1/sessions/s-1/terminal"
        createSocket={() => {
          const socket = new FakeSocket();
          sockets.push(socket);
          return socket as unknown as TerminalSocket;
        }}
      />
    ));

    await vi.waitFor(() => expect(sockets).toHaveLength(1));

    // Live output before the drop.
    socketAt(sockets, 0).emit({ type: 'pty', data: btoa('before') });
    await vi.waitFor(() => expect(xtermState.written.join('')).toContain('before'));

    // The transport dies.
    socketAt(sockets, 0).drop();

    // A new socket is opened rather than the terminal going dead forever.
    await vi.advanceTimersByTimeAsync(1100);
    await vi.waitFor(() => expect(sockets).toHaveLength(2));

    // The server replays backlog on attach, so the repaint arrives on the new
    // connection — the panel does not have to ask for it.
    socketAt(sockets, 1).emit({ type: 'pty', data: btoa('repainted screen') });
    await vi.waitFor(() => expect(xtermState.written.join('')).toContain('repainted screen'));
  });

  it('backs off between attempts and stops growing', async () => {
    vi.useFakeTimers();
    const sockets: FakeSocket[] = [];
    render(() => (
      <TerminalPanel
        sessionId="s-2"
        wsUrl="ws://localhost/api/v1/sessions/s-2/terminal"
        createSocket={() => {
          const socket = new FakeSocket();
          sockets.push(socket);
          return socket as unknown as TerminalSocket;
        }}
      />
    ));
    await vi.waitFor(() => expect(sockets).toHaveLength(1));

    // Each failed attempt waits longer than the last: a server that is down
    // should not be hammered once a second by every open terminal.
    socketAt(sockets, 0).drop();
    await vi.advanceTimersByTimeAsync(999);
    expect(sockets, 'the first retry waits ~1s').toHaveLength(1);
    await vi.advanceTimersByTimeAsync(200);
    await vi.waitFor(() => expect(sockets).toHaveLength(2));

    socketAt(sockets, 1).drop();
    await vi.advanceTimersByTimeAsync(1500);
    expect(sockets, 'the second waits longer than the first').toHaveLength(2);
    await vi.advanceTimersByTimeAsync(1000);
    await vi.waitFor(() => expect(sockets).toHaveLength(3));
  });

  it('does not reconnect after the panel is torn down', async () => {
    vi.useFakeTimers();
    const sockets: FakeSocket[] = [];
    const { unmount } = render(() => (
      <TerminalPanel
        sessionId="s-3"
        wsUrl="ws://localhost/api/v1/sessions/s-3/terminal"
        createSocket={() => {
          const socket = new FakeSocket();
          sockets.push(socket);
          return socket as unknown as TerminalSocket;
        }}
      />
    ));
    await vi.waitFor(() => expect(sockets).toHaveLength(1));

    // Unmounting is an intentional teardown. A panel that resurrected its own
    // socket afterwards would leak a connection per navigation.
    unmount();
    socketAt(sockets, 0).drop();
    await vi.advanceTimersByTimeAsync(60_000);
    expect(sockets, 'a torn-down panel must not reconnect').toHaveLength(1);
  });
});
