/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TDP-AREQ1 (specs/WebUI-Task-Details-Page.md): a warm page keeps its terminal
 * attached, so switching to it shows a live screen at once. Until the page is
 * shown the terminal is a follower: it draws what the agent prints but forwards
 * no keystroke and takes no focus. Showing the page enables input on the SAME
 * terminal and socket (no remount, no reconnect).
 *
 * This renders the REAL {@link TerminalPanel}. Mocks, and why: xterm.js (needs a
 * canvas and layout; the mock records focus calls and hands the test the input
 * handler, as a keystroke would) and the socket (nothing here may reach a
 * network; it records what is sent and how often it is created).
 */

import { createSignal } from 'solid-js';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, render, waitFor } from '@solidjs/testing-library';

import { TerminalPanel, type TerminalSocket } from '../components/task-details/TerminalPanel';

const xterm = vi.hoisted(() => ({
  focusCalls: 0,
  constructed: 0,
  onData: undefined as undefined | ((data: string) => void),
}));

vi.mock('@xterm/xterm', () => ({
  Terminal: class {
    buffer = { active: { baseY: 0, cursorY: 0 } };
    constructor() {
      xterm.constructed += 1;
    }
    open() {}
    write(_data: string | Uint8Array, cb?: () => void) {
      cb?.();
    }
    onData(handler: (data: string) => void) {
      xterm.onData = handler;
      return { dispose() {} };
    }
    onResize() {
      return { dispose() {} };
    }
    registerLinkProvider() {
      return { dispose() {} };
    }
    resize() {}
    focus() {
      xterm.focusCalls += 1;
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

afterEach(() => {
  cleanup();
  xterm.focusCalls = 0;
  xterm.constructed = 0;
  xterm.onData = undefined;
});

describe('TDP-AREQ1: a warm terminal follows and does not type', () => {
  it('tdp_areq1_warm_terminal_drops_keystrokes_takes_no_focus_and_is_upgraded_in_place', async () => {
    const sent: string[] = [];
    let sockets = 0;
    const socket = {
      addEventListener() {},
      send(payload: string) {
        sent.push(payload);
      },
      close() {},
    } as unknown as TerminalSocket;
    const [enabled, setEnabled] = createSignal(false);
    render(() => (
      <TerminalPanel
        sessionId="s-1"
        wsUrl="ws://localhost/api/v1/sessions/s-1/terminal"
        inputEnabled={enabled()}
        createSocket={() => {
          sockets += 1;
          return socket;
        }}
      />
    ));
    await waitFor(() => expect(xterm.onData).toBeDefined());

    // Warm: attached (a socket exists, so the screen is live), but silent.
    expect(sockets).toBe(1);
    expect(xterm.focusCalls, 'a warm terminal never takes focus').toBe(0);
    xterm.onData!('ls\r');
    expect(sent, 'keystrokes to a warm terminal are dropped').toEqual([]);

    // Shown: the same terminal and socket start taking input and focus.
    setEnabled(true);
    await waitFor(() => expect(xterm.focusCalls).toBe(1));
    xterm.onData!('ls\r');
    expect(sent).toHaveLength(1);
    expect(JSON.parse(sent[0]!)).toMatchObject({ type: 'input' });
    expect(xterm.constructed, 'no second terminal was built').toBe(1);
    expect(sockets, 'no second socket was opened').toBe(1);
  });
});
