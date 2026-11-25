/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Fleet-Connect M12: a read-only terminal says WHY.
 *
 * Without the reason, a viewer meets a terminal that silently swallows every
 * keystroke — which reads as broken rather than as restricted. This renders
 * the REAL {@link TerminalPanel} with a fake socket and asserts both halves:
 * the explanation is shown, and nothing the user types leaves the browser.
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, render, screen, waitFor } from '@solidjs/testing-library';

import { TerminalPanel, type TerminalSocket } from '../components/task-details/TerminalPanel';

// A mock xterm that records whether input was wired up at all.
const xtermState = vi.hoisted(() => ({
  disableStdin: undefined as boolean | undefined,
  onDataRegistered: false,
}));

vi.mock('@xterm/xterm', () => ({
  Terminal: class {
    buffer = { active: { baseY: 0, cursorY: 0 } };
    constructor(options: { disableStdin?: boolean }) {
      xtermState.disableStdin = options.disableStdin;
    }
    write(_data: string | Uint8Array, cb?: () => void) {
      cb?.();
    }
    onData() {
      xtermState.onDataRegistered = true;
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

function fakeSocket(): TerminalSocket & { sent: unknown[] } {
  const sent: unknown[] = [];
  const listeners = new Map<string, Array<(event: unknown) => void>>();
  return {
    sent,
    addEventListener(type: string, handler: (event: unknown) => void) {
      const list = listeners.get(type) ?? [];
      list.push(handler);
      listeners.set(type, list);
    },
    send(payload: unknown) {
      sent.push(payload);
    },
    close() {},
  } as unknown as TerminalSocket & { sent: unknown[] };
}

afterEach(() => {
  cleanup();
  xtermState.disableStdin = undefined;
  xtermState.onDataRegistered = false;
});

describe('Fleet-Connect M12 — read-only terminal', () => {
  it('renders the reason rather than an unresponsive terminal', async () => {
    const socket = fakeSocket();
    render(() => (
      <TerminalPanel
        sessionId="s-1"
        wsUrl="ws://localhost/api/v1/sessions/s-1/terminal"
        readOnly
        readOnlyReason="You can watch this session but not type into it (executor.attach_terminal)."
        createSocket={() => socket}
      />
    ));

    // The explanation is on screen, and names the permission — a user who sees
    // it knows what to ask for rather than filing a bug about a dead terminal.
    const banner = await screen.findByTestId('terminal-readonly-reason');
    expect(banner.textContent).toContain('watch');
    expect(banner.textContent).toContain('executor.attach_terminal');

    // And the terminal really is read-only: stdin is disabled and no input
    // handler was wired, so there is no path from a keystroke to the socket.
    expect(screen.getByTestId('terminal-panel').getAttribute('data-readonly')).toBe('true');
    // The terminal is constructed inside an async mount (xterm is imported
    // dynamically), so the wiring is asserted once that has settled.
    await waitFor(() => expect(xtermState.disableStdin).toBe(true));
    expect(
      xtermState.onDataRegistered,
      'a read-only panel must not subscribe to typed input at all',
    ).toBe(false);
    expect(socket.sent, 'nothing may be sent upstream from a viewer').toHaveLength(0);
  });

  it('shows no banner when the terminal is interactive', async () => {
    render(() => (
      <TerminalPanel
        sessionId="s-2"
        wsUrl="ws://localhost/api/v1/sessions/s-2/terminal"
        createSocket={() => fakeSocket()}
      />
    ));

    await screen.findByTestId('terminal-panel');
    // A writable terminal needs no explanation, and a banner there would be
    // noise on the common path.
    expect(screen.queryByTestId('terminal-readonly-reason')).toBeNull();
    await waitFor(() => expect(xtermState.onDataRegistered).toBe(true));
  });

  it('says it is watching only when read-only and the caller gave no reason', async () => {
    render(() => (
      <TerminalPanel
        sessionId="s-3"
        wsUrl="ws://localhost/api/v1/sessions/s-3/terminal"
        readOnly
        createSocket={() => fakeSocket()}
      />
    ));

    await screen.findByTestId('terminal-panel');
    // The state in words (VIEW-8), without inventing why: the panel does not
    // know the reason, only that nothing typed is sent.
    const banner = await screen.findByTestId('terminal-readonly-reason');
    expect(banner.textContent).toBe('Watching only: what you type is not sent.');
    await waitFor(() => expect(xtermState.disableStdin).toBe(true));
  });
});
