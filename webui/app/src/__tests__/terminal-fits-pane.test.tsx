/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TDP-AREQ10 (specs/WebUI-Task-Details-Page.md): the terminal pane takes the
 * place of the activity column; when a sidebar opens or closes the column, and
 * so the pane, changes width, no part of the agent's grid is clipped. The
 * panel re-fits its font to the pane on every resize of the pane and never
 * sends a resize to the agent's pty.
 *
 * This renders the REAL {@link TerminalPanel}. Mocks, and why: xterm.js (it
 * needs a canvas and real layout; the mock renders a screen element whose size
 * follows its font size at 0.6 x 1.2 em per cell, which is what a monospace
 * font does), ResizeObserver (jsdom has none; the test fires it, as a sidebar
 * toggle does) and the socket (nothing here may reach a network).
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { cleanup, render, screen, waitFor } from '@solidjs/testing-library';

import { TerminalPanel, type TerminalSocket } from '../components/task-details/TerminalPanel';

const xterm = vi.hoisted(() => ({
  term: undefined as undefined | { options: { fontSize: number } },
}));

vi.mock('@xterm/xterm', () => ({
  Terminal: class {
    buffer = { active: { baseY: 0, cursorY: 0 } };
    cols: number;
    rows: number;
    options: { fontSize: number };
    constructor(options: { cols: number; rows: number; fontSize: number }) {
      this.cols = options.cols;
      this.rows = options.rows;
      this.options = { fontSize: options.fontSize };
      xterm.term = this;
    }
    open(host: HTMLElement) {
      const screenEl = document.createElement('div');
      screenEl.className = 'xterm-screen';
      Object.defineProperty(screenEl, 'offsetWidth', {
        get: () => Math.ceil(this.cols * this.options.fontSize * 0.6),
      });
      Object.defineProperty(screenEl, 'offsetHeight', {
        get: () => Math.ceil(this.rows * this.options.fontSize * 1.2),
      });
      host.appendChild(screenEl);
    }
    write(_data: string | Uint8Array, cb?: () => void) {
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

const observers: Array<() => void> = [];
beforeEach(() => {
  observers.length = 0;
  vi.stubGlobal(
    'ResizeObserver',
    class {
      constructor(callback: () => void) {
        observers.push(callback);
      }
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  // Run animation frames at once: the test drives time by firing the observer.
  vi.stubGlobal('requestAnimationFrame', (callback: () => void) => {
    callback();
    return 0;
  });
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  xterm.term = undefined;
});

function fakeSocket(): TerminalSocket & { sent: unknown[] } {
  const sent: unknown[] = [];
  return {
    sent,
    addEventListener() {},
    send(payload: unknown) {
      sent.push(payload);
    },
    close() {},
  } as unknown as TerminalSocket & { sent: unknown[] };
}

/** The pane gets this content size, as the browser lays it out in the column. */
function sizePane(widthPx: number, heightPx: number) {
  const pane = screen.getByTestId('terminal-panel');
  Object.defineProperty(pane, 'clientWidth', { configurable: true, value: widthPx });
  Object.defineProperty(pane, 'clientHeight', { configurable: true, value: heightPx });
}

describe('TDP-AREQ10: the terminal fits its pane', () => {
  it('tdp_areq10_panel_refits_its_font_when_the_pane_resizes', async () => {
    const socket = fakeSocket();
    render(() => (
      <TerminalPanel
        sessionId="s-1"
        wsUrl="ws://localhost/api/v1/sessions/s-1/terminal"
        initialCols={100}
        initialRows={30}
        createSocket={() => socket}
      />
    ));
    await waitFor(() => expect(xterm.term).toBeDefined());
    await waitFor(() => expect(observers.length).toBeGreaterThan(0));
    const fire = () => observers.forEach(callback => callback());

    // No sidebar open: the column is wide, the grid is shown at the normal font.
    sizePane(900, 700);
    fire();
    expect(xterm.term!.options.fontSize).toBe(13);

    // A sidebar opens and narrows the column: the grid shrinks into what remains.
    sizePane(560, 700);
    fire();
    const narrowed = xterm.term!.options.fontSize;
    expect(narrowed).toBeLessThan(13);
    expect(100 * narrowed * 0.6, 'every column inside the pane').toBeLessThanOrEqual(560);
    expect(30 * narrowed * 1.2, 'every row inside the pane').toBeLessThanOrEqual(700);

    // It closes again: the font comes back.
    sizePane(900, 700);
    fire();
    expect(xterm.term!.options.fontSize).toBe(13);
  });

  it('tdp_areq10_sidebar_toggle_does_not_resize_agent_pty', async () => {
    const socket = fakeSocket();
    render(() => (
      <TerminalPanel
        sessionId="s-2"
        wsUrl="ws://localhost/api/v1/sessions/s-2/terminal"
        initialCols={100}
        initialRows={30}
        createSocket={() => socket}
      />
    ));
    await waitFor(() => expect(xterm.term).toBeDefined());
    await waitFor(() => expect(observers.length).toBeGreaterThan(0));
    sizePane(400, 300);
    observers.forEach(callback => callback());
    expect(socket.sent, 'nothing is sent upstream when the pane changes size').toHaveLength(0);
  });
});
