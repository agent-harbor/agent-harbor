/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Test justification (AGENTS.md "Mocks must be justified"):
 *
 * - The xterm `Terminal` is a stand-in, because xterm needs a real DOM canvas
 *   that jsdom does not provide. It keeps a minimal screen model (printable
 *   text, CUB `CSI n D`, ECH `CSI n X`, and ignores SGR) so the cursor column
 *   and the final screen are real, and every write is recorded. That is what
 *   the local-echo claims are about.
 * - The WebSocket is a fake, because the test scripts the server's echo at
 *   chosen times. The panel code under test is the real `TerminalPanel`.
 * - `performance.now` is driven by a test clock, because the predictor's
 *   round-trip measurement is a function of time and a wall clock would make
 *   the 30 ms boundary flaky.
 *
 * Milestone M2 verification: `config-default-on`, `viewer-toggle-off`,
 * `read-only-never-predicts` (specs/WebUI-PRD.md, LECHO-AREQ2 and AREQ6).
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen as dom, waitFor } from '@solidjs/testing-library';

import { TerminalPanel, type TerminalSocket } from '../components/task-details/TerminalPanel';

const DIM_ON = '\x1b[2m';
const DIM_OFF = '\x1b[22m';
const STORAGE_KEY = 'ah.terminal.localEcho';

// The mock's classes and state live in `vi.hoisted`: the `vi.mock` factory runs
// before the module body, so it can only reach names declared there.
const xtermState = vi.hoisted(() => {
  /** Minimal screen: printable text, CUB and ECH. Everything else is ignored. */
  class MiniScreen {
    readonly cells: string[] = [];
    x = 0;

    write(data: string): void {
      // The sequences matched start with ESC, which is the point of the model.
      // eslint-disable-next-line no-control-regex
      for (const token of data.match(/\x1b\[[0-9;?]*[A-Za-z]|[\s\S]/g) ?? []) {
        // eslint-disable-next-line no-control-regex
        const csi = /^\x1b\[([0-9]*)([A-Za-z])$/.exec(token);
        if (csi) {
          const n = Math.max(1, Number(csi[1] || 1));
          if (csi[2] === 'D') this.x = Math.max(0, this.x - n);
          else if (csi[2] === 'X') for (let i = 0; i < n; i += 1) this.cells[this.x + i] = ' ';
          continue;
        }
        if (token === '\r') {
          this.x = 0;
          continue;
        }
        if (token === '\n') continue;
        this.cells[this.x] = token;
        this.x += 1;
      }
    }

    text(): string {
      return Array.from({ length: this.cells.length }, (_, i) => this.cells[i] ?? ' ')
        .join('')
        .trimEnd();
    }
  }

  /** A stand-in xterm `Terminal`: records writes and keeps a screen. */
  class FakeTerminal {
    cols = 80;
    rows = 24;
    readonly screen = new MiniScreen();
    readonly written: string[] = [];
    dataHandler?: (data: string) => void;
    readonly buffer: {
      active: {
        baseY: number;
        cursorY: number;
        readonly cursorX: number;
        getLine(row: number): {
          length: number;
          getCell(x: number): { getChars(): string } | undefined;
        };
      };
    };

    constructor() {
      const screen = this.screen;
      this.buffer = {
        active: {
          baseY: 0,
          cursorY: 0,
          get cursorX() {
            return screen.x;
          },
          getLine: () => ({
            length: 80,
            getCell: (x: number) => ({ getChars: () => screen.cells[x] ?? '' }),
          }),
        },
      };
      instances.push(this);
    }

    write(data: string | Uint8Array, cb?: () => void) {
      const text = typeof data === 'string' ? data : new TextDecoder().decode(data);
      this.written.push(text);
      this.screen.write(text);
      cb?.();
    }
    onData(handler: (data: string) => void) {
      this.dataHandler = handler;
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
  }

  /** Every Terminal the panel built, in creation order. */
  const instances: FakeTerminal[] = [];
  return { FakeTerminal, instances };
});

// Built on first use, not when the factory runs: the factory runs before this
// module's body, so it must not read the hoisted state directly.
vi.mock('@xterm/xterm', () => ({
  Terminal: function Terminal() {
    return new xtermState.FakeTerminal();
  },
}));

vi.mock('@xterm/addon-fit', () => ({
  FitAddon: class {
    fit() {}
    dispose() {}
  },
}));

interface FakeSocket extends TerminalSocket {
  sent: string[];
  emit(frame: unknown): void;
}

function fakeSocket(): FakeSocket {
  const sent: string[] = [];
  const listeners = new Map<string, Array<(event: unknown) => void>>();
  return {
    sent,
    addEventListener(type: string, handler: (event: unknown) => void) {
      listeners.set(type, [...(listeners.get(type) ?? []), handler]);
    },
    send(payload: string) {
      sent.push(payload);
    },
    close() {},
    emit(frame: unknown) {
      for (const handler of listeners.get('message') ?? []) {
        handler({ data: JSON.stringify(frame) });
      }
    },
  } as unknown as FakeSocket;
}

const b64 = (text: string) => btoa(text);

/** The panel's Terminal, once it exists. */
function term() {
  const t = xtermState.instances[xtermState.instances.length - 1];
  if (!t) throw new Error('no terminal was created');
  return t;
}

/** Type `text` through the real onData path. The server echoes each key after `latencyMs`. */
function typeAndEcho(
  socket: FakeSocket,
  clock: { now: number },
  text: string,
  latencyMs: number,
): void {
  for (const ch of text) {
    const sentAt = clock.now;
    term().dataHandler?.(ch);
    clock.now = sentAt + latencyMs;
    socket.emit({ type: 'pty', data: b64(ch) });
  }
}

let clock: { now: number };
let socket: FakeSocket;

beforeEach(() => {
  clock = { now: 0 };
  socket = fakeSocket();
  xtermState.instances.length = 0;
  window.localStorage.clear();
  vi.spyOn(performance, 'now').mockImplementation(() => clock.now);
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

function renderPanel(props: { readOnly?: boolean; recordingUrl?: string } = {}) {
  return render(() => (
    <TerminalPanel
      sessionId="s1"
      wsUrl="ws://test/terminal"
      createSocket={() => socket}
      {...props}
    />
  ));
}

describe('TerminalPanel predictive local echo (M2)', () => {
  it('config-default-on: a viewer with no stored choice has local echo on and predicts on a slow link', async () => {
    renderPanel();
    const toggle = await dom.findByTestId('terminal-local-echo-toggle');
    expect(toggle.getAttribute('aria-pressed')).toBe('true');
    expect(toggle.textContent).toContain('on');

    await waitFor(() => expect(term().dataHandler).toBeDefined());
    // Six keys echoed after 120 ms measure the link slow enough to predict.
    typeAndEcho(socket, clock, 'abcdef', 120);
    const before = term().written.length;
    term().dataHandler?.('z');

    expect(term().written.slice(before).join('')).toBe(`${DIM_ON}z${DIM_OFF}`);
  });

  it('viewer-toggle-off: a viewer who turns it off writes no prediction and keeps the choice in this browser', async () => {
    renderPanel();
    const toggle = await dom.findByTestId('terminal-local-echo-toggle');
    await waitFor(() => expect(term().dataHandler).toBeDefined());
    typeAndEcho(socket, clock, 'abcdef', 120);

    fireEvent.click(toggle);

    expect(toggle.getAttribute('aria-pressed')).toBe('false');
    expect(window.localStorage.getItem(STORAGE_KEY)).toBe('off');
    const before = term().written.length;
    term().dataHandler?.('z');
    expect(term().written.slice(before).join('')).toBe('');
    expect(term().screen.text()).toBe('abcdef');
  });

  it('a stored off choice is respected when the panel next opens', async () => {
    window.localStorage.setItem(STORAGE_KEY, 'off');
    renderPanel();
    const toggle = await dom.findByTestId('terminal-local-echo-toggle');

    expect(toggle.getAttribute('aria-pressed')).toBe('false');
  });

  it('read-only-never-predicts: an observer has no toggle and nothing typed is drawn or sent', async () => {
    renderPanel({ readOnly: true });
    await waitFor(() => expect(xtermState.instances.length).toBe(1));

    expect(dom.queryByTestId('terminal-local-echo-toggle')).toBeNull();
    // A read-only panel registers no keystroke handler at all.
    expect(term().dataHandler).toBeUndefined();
    typeAndEcho(socket, clock, 'abcdef', 120);
    const inputFrames = socket.sent.filter(frame => JSON.parse(frame).type === 'input');
    expect(inputFrames).toEqual([]);
    expect(term().written.some(text => text.includes(DIM_ON))).toBe(false);
  });

  it('draws nothing on a fast link, even with the choice on', async () => {
    renderPanel();
    await dom.findByTestId('terminal-local-echo-toggle');
    await waitFor(() => expect(term().dataHandler).toBeDefined());
    typeAndEcho(socket, clock, 'abcdefgh', 10);

    term().dataHandler?.('z');

    expect(term().written.some(text => text.includes(DIM_ON))).toBe(false);
  });

  it('rolls a wrong prediction back when the agent draws something else', async () => {
    renderPanel();
    await dom.findByTestId('terminal-local-echo-toggle');
    await waitFor(() => expect(term().dataHandler).toBeDefined());
    typeAndEcho(socket, clock, 'abcdef', 120);

    term().dataHandler?.('z');
    const beforeEcho = term().written.length;
    socket.emit({ type: 'pty', data: b64('q') });

    const written = term().written.slice(beforeEcho);
    expect(written[0]).toBe('\x1b[1D\x1b[1X'); // the dim 'z' is erased first
    expect(written[1]).toBe('q');
    expect(term().screen.text()).toBe('abcdefq');
  });

  it('rolls a drawn prediction back before the exit banner, then predicts nothing', async () => {
    // Regression (review): after the agent exits the banner moves the cursor off
    // the prompt line, so the rollback must come first; and no later keystroke
    // may be drawn while the page has not yet switched to read-only.
    renderPanel();
    await dom.findByTestId('terminal-local-echo-toggle');
    await waitFor(() => expect(term().dataHandler).toBeDefined());
    typeAndEcho(socket, clock, 'abcdef', 120);
    term().dataHandler?.('z');
    const beforeExit = term().written.length;

    socket.emit({ type: 'exit' });
    const written = term().written.slice(beforeExit);
    expect(written[0]).toBe('\x1b[1D\x1b[1X');
    expect(written[1]).toContain('[process exited]');

    const afterExit = term().written.length;
    term().dataHandler?.('q');
    expect(term().written.slice(afterExit).join('')).not.toContain(DIM_ON);
  });

  it('predicts nothing on a screen the attach snapshot shows is the alternate screen', async () => {
    // Regression (review): a panel that attaches to a full-screen program gets the
    // alternate-screen switch in the snapshot, not in a streamed chunk.
    renderPanel();
    await dom.findByTestId('terminal-local-echo-toggle');
    await waitFor(() => expect(term().dataHandler).toBeDefined());
    socket.emit({ type: 'pty', snapshot: true, offset: 0, data: b64('\x1b[?1049h\x1b[H> ') });

    const before = term().written.length;
    typeAndEcho(socket, clock, 'abcdefgh', 120);
    term().dataHandler?.('z');

    expect(term().written.slice(before).join('')).not.toContain(DIM_ON);
  });

  it('is absent for a recording, which never predicts', async () => {
    renderPanel({ recordingUrl: 'http://test/pty' });
    await waitFor(() => expect(xtermState.instances.length).toBe(1));

    expect(dom.queryByTestId('terminal-local-echo-toggle')).toBeNull();
  });
});
