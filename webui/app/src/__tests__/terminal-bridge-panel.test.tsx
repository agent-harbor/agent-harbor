/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The terminal bridge, at the panel (specs/WebUI-PRD.md, "Terminal bridge
 * decisions"): the server's `hello` decides whether the panel may type, the
 * terminal takes focus when it opens interactive, "Fit agent to window" sends
 * exactly one resize, and a recording without terminal output says so.
 *
 * Mocks, justified: xterm.js needs a canvas/DOM measurement jsdom does not
 * provide, so a recording stand-in replaces it; the socket and event source
 * are fakes the test drives, standing in for the server whose side of these
 * frames is covered by the Rust integration tests
 * (`crates/ah-rest-server/tests/terminal_ws.rs`) and the real-session browser
 * test (`webui/e2e-tests/webui-term/`).
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';

import {
  TerminalPanel,
  parseHelloFrame,
  type RecordingEventSource,
  type TerminalSocket,
} from '../components/task-details/TerminalPanel';

const xtermState = vi.hoisted(() => ({
  onData: undefined as ((data: string) => void) | undefined,
  focused: 0,
  written: [] as string[],
}));

vi.mock('@xterm/xterm', () => ({
  Terminal: class {
    buffer = { active: { baseY: 0, cursorY: 0 } };
    write(data: string | Uint8Array, cb?: () => void) {
      xtermState.written.push(typeof data === 'string' ? data : new TextDecoder().decode(data));
      cb?.();
    }
    onData(handler: (data: string) => void) {
      xtermState.onData = handler;
      return { dispose() {} };
    }
    registerLinkProvider() {
      return { dispose() {} };
    }
    open() {}
    resize() {}
    focus() {
      xtermState.focused += 1;
    }
    dispose() {}
    loadAddon() {}
  },
}));

vi.mock('@xterm/addon-fit', () => ({
  FitAddon: class {
    fit() {}
    proposeDimensions() {
      return { cols: 132, rows: 43 };
    }
    dispose() {}
  },
}));

/** A socket the test feeds server frames into. */
function fakeSocket(): TerminalSocket & { sent: string[]; deliver(frame: unknown): void } {
  const sent: string[] = [];
  const listeners = new Map<string, Array<(event: { data: string }) => void>>();
  return {
    sent,
    addEventListener(type: string, handler: (event: { data: string }) => void) {
      listeners.set(type, [...(listeners.get(type) ?? []), handler]);
    },
    send(payload: string) {
      sent.push(payload);
    },
    close() {},
    deliver(frame: unknown) {
      for (const handler of listeners.get('message') ?? []) {
        handler({ data: JSON.stringify(frame) });
      }
    },
  } as TerminalSocket & { sent: string[]; deliver(frame: unknown): void };
}

afterEach(() => {
  cleanup();
  xtermState.onData = undefined;
  xtermState.focused = 0;
  xtermState.written = [];
});

describe('terminal bridge — panel', () => {
  it('parses the hello frame', () => {
    expect(parseHelloFrame({ type: 'hello', mode: 'rw' })).toEqual({ readOnly: false });
    expect(parseHelloFrame({ type: 'hello', mode: 'ro', reason: 'why' })).toEqual({
      readOnly: true,
      reason: 'why',
    });
    expect(parseHelloFrame({ type: 'pty', data: '' })).toBeNull();
  });

  it('becomes read-only, and says why, when the server grants only watching', async () => {
    const socket = fakeSocket();
    render(() => (
      <TerminalPanel
        sessionId="s-auto"
        wsUrl="ws://localhost/api/v1/sessions/s-auto/terminal?mode=auto"
        createSocket={() => socket}
      />
    ));
    await waitFor(() => expect(xtermState.onData).toBeDefined());

    // Granted read-write: typing is sent.
    socket.deliver({ type: 'hello', mode: 'rw' });
    xtermState.onData?.('a');
    expect(socket.sent).toHaveLength(1);
    expect(JSON.parse(socket.sent[0]!)).toMatchObject({ type: 'input', encoding: 'base64' });

    // A reconnect granted only watching: nothing more is sent, and the reason shows.
    socket.deliver({ type: 'hello', mode: 'ro', reason: 'You can watch this session.' });
    const banner = await screen.findByTestId('terminal-readonly-reason');
    expect(banner.textContent).toContain('You can watch this session.');
    expect(screen.getByTestId('terminal-panel').getAttribute('data-readonly')).toBe('true');
    xtermState.onData?.('b');
    expect(socket.sent).toHaveLength(1);
    expect(screen.queryByTestId('terminal-fit-agent')).toBeNull();
  });

  it('sends a paste as one input frame, verbatim', async () => {
    const socket = fakeSocket();
    render(() => (
      <TerminalPanel sessionId="s-paste" wsUrl="ws://x/terminal" createSocket={() => socket} />
    ));
    await waitFor(() => expect(xtermState.onData).toBeDefined());
    // xterm.js hands a paste over as one string, wrapped in bracketed-paste
    // markers when the agent enabled the mode.
    const paste = '\x1b[200~line one\nline two\x1b[201~';
    xtermState.onData?.(paste);
    expect(socket.sent).toHaveLength(1);
    const frame = JSON.parse(socket.sent[0]!) as { data: string };
    const bytes = Uint8Array.from(atob(frame.data), c => c.charCodeAt(0));
    expect(new TextDecoder().decode(bytes)).toBe(paste);
  });

  it('takes focus when it opens interactive, and not when read-only', async () => {
    render(() => (
      <TerminalPanel sessionId="s-focus" wsUrl="ws://x/terminal" createSocket={fakeSocket} />
    ));
    await waitFor(() => expect(xtermState.focused).toBe(1));
    cleanup();
    xtermState.focused = 0;

    render(() => (
      <TerminalPanel sessionId="s-ro" wsUrl="ws://x/terminal" readOnly createSocket={fakeSocket} />
    ));
    await screen.findByTestId('terminal-panel');
    await new Promise(resolve => setTimeout(resolve, 50));
    expect(xtermState.focused).toBe(0);
  });

  it('"Fit agent to window" sends exactly one resize of the fitting grid', async () => {
    const socket = fakeSocket();
    render(() => (
      <TerminalPanel sessionId="s-fit" wsUrl="ws://x/terminal" createSocket={() => socket} />
    ));
    const fit = await screen.findByTestId('terminal-fit-agent');
    expect(socket.sent, 'nothing is resized until asked').toHaveLength(0);
    fireEvent.click(fit);
    expect(socket.sent.map(frame => JSON.parse(frame))).toEqual([
      { type: 'resize', cols: 132, rows: 43 },
    ]);
  });

  it('reports a recording that held no terminal output', async () => {
    let source: (RecordingEventSource & { end(): void }) | undefined;
    const onEmpty = vi.fn();
    render(() => (
      <TerminalPanel
        sessionId="s-empty"
        wsUrl=""
        recordingUrl="http://x/api/v1/sessions/s-empty/pty"
        readOnly
        onRecordingWithoutTerminal={onEmpty}
        createEventSource={() => {
          const listeners: Record<string, Array<() => void>> = {};
          source = {
            close() {},
            addEventListener(type: string, handler: () => void) {
              (listeners[type] ??= []).push(handler);
            },
            end() {
              for (const handler of listeners['error'] ?? []) handler();
            },
          } as RecordingEventSource & { end(): void };
          return source;
        }}
      />
    ));
    await waitFor(() => expect(source).toBeDefined());
    source?.end();
    expect(onEmpty).toHaveBeenCalledTimes(1);
  });
});
