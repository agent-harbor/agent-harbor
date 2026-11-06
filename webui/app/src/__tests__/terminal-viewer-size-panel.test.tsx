/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TDP-AREQ10 (specs/WebUI-Task-Details-Page.md): the terminal pane takes the
 * place of the activity column; when a sidebar opens or closes the column, the
 * panel keeps its font fixed ("the browser should not scale the font",
 * operator, 2026-11-05), computes the cols x rows its pane holds and reports
 * them as this viewer's size, on the terminal socket as a `viewer` report
 * (specs/WebUI-Terminal-Size.md, TSIZE-AREQ2). It never sends a resize to the
 * agent's pty: the server takes the minimum over the active viewers.
 *
 * This renders the REAL {@link TerminalPanel}. Mocks, and why: xterm.js (it
 * needs a canvas and real layout; the mock renders a screen element whose size
 * follows its grid at a 0.6 x 1.2 em cell, which is what a monospace font
 * does), ResizeObserver (jsdom has none; the test fires it, as a sidebar toggle
 * does) and the socket (nothing here may reach a network).
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { cleanup, render, screen, waitFor } from '@solidjs/testing-library';

import { TerminalPanel, type TerminalSocket } from '../components/task-details/TerminalPanel';

const xterm = vi.hoisted(() => ({
  term: undefined as undefined | { options: { fontSize: number } },
  fontWrites: 0,
}));

vi.mock('@xterm/xterm', () => ({
  Terminal: class {
    buffer = { active: { baseY: 0, cursorY: 0 } };
    cols: number;
    rows: number;
    declare font: number;
    options: { fontSize: number };
    constructor(options: { cols: number; rows: number; fontSize: number }) {
      this.cols = options.cols;
      this.rows = options.rows;
      const state = { font: options.fontSize };
      this.options = {
        get fontSize() {
          return state.font;
        },
        set fontSize(value: number) {
          xterm.fontWrites += 1;
          state.font = value;
        },
      };
      Object.defineProperty(this, 'font', { get: () => state.font });
      xterm.term = this;
    }
    open(host: HTMLElement) {
      const screenEl = document.createElement('div');
      screenEl.className = 'xterm-screen';
      Object.defineProperty(screenEl, 'offsetWidth', {
        get: () => Math.ceil(this.cols * this.font * 0.6),
      });
      Object.defineProperty(screenEl, 'offsetHeight', {
        get: () => Math.ceil(this.rows * this.font * 1.2),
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
  xterm.fontWrites = 0;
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

function fakeSocket(): TerminalSocket & { sent: string[]; open(): void } {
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
    open() {
      for (const handler of listeners.get('open') ?? []) handler({ data: '' });
    },
  } as unknown as TerminalSocket & { sent: string[]; open(): void };
}

/** The pane gets this content size, as the browser lays it out in the column. */
function sizePane(widthPx: number, heightPx: number) {
  const pane = screen.getByTestId('terminal-panel');
  Object.defineProperty(pane, 'clientWidth', { configurable: true, value: widthPx });
  Object.defineProperty(pane, 'clientHeight', { configurable: true, value: heightPx });
}

async function mountPanel(onViewerSize: (size: { cols: number; rows: number }) => void) {
  const socket = fakeSocket();
  render(() => (
    <TerminalPanel
      sessionId="s-1"
      wsUrl="ws://localhost/api/v1/sessions/s-1/terminal"
      initialCols={100}
      initialRows={30}
      createSocket={() => socket}
      onViewerSize={onViewerSize}
    />
  ));
  await waitFor(() => expect(xterm.term).toBeDefined());
  await waitFor(() => expect(observers.length).toBeGreaterThan(0));
  return socket;
}

describe('TDP-AREQ10: the terminal keeps its font and reports its size', () => {
  it('tdp_areq10_panel_reports_cols_and_rows_of_its_pane_and_keeps_the_font', async () => {
    const reports: Array<{ cols: number; rows: number }> = [];
    await mountPanel(size => reports.push(size));
    const fire = () => observers.forEach(callback => callback());

    // 13 px font: a cell is 7.8 x 15.6 px.
    sizePane(900, 700);
    fire();
    expect(reports.at(-1)).toEqual({ cols: 115, rows: 44 });

    // A sidebar opens and narrows the column: fewer columns, the same font.
    sizePane(560, 700);
    fire();
    expect(reports.at(-1)).toEqual({ cols: 71, rows: 44 });
    // ...and the pane says so, for anything that watches it (the e2e checks).
    expect(screen.getByTestId('terminal-panel').getAttribute('data-viewer-size')).toBe('71x44');

    // It closes again.
    sizePane(900, 700);
    fire();
    expect(reports.at(-1)).toEqual({ cols: 115, rows: 44 });

    expect(xterm.term!.options.fontSize, 'the font is never changed').toBe(13);
    expect(xterm.fontWrites, 'the font is never written').toBe(0);
  });

  it('tdp_areq10_panel_reports_only_when_the_size_changed_and_never_for_an_unmeasured_pane', async () => {
    const reports: Array<{ cols: number; rows: number }> = [];
    await mountPanel(size => reports.push(size));
    const fire = () => observers.forEach(callback => callback());
    // Hidden (a warm page): the pane has no size, so there is no viewer to report.
    sizePane(0, 0);
    fire();
    expect(reports).toEqual([]);
    sizePane(900, 700);
    fire();
    fire();
    expect(reports).toHaveLength(1);
  });

  it('tdp_areq10_sidebar_toggle_does_not_resize_agent_pty', async () => {
    const socket = await mountPanel(() => undefined);
    sizePane(900, 700);
    socket.open();
    sizePane(400, 300);
    observers.forEach(callback => callback());
    // Longer than the viewer report's 150 ms debounce.
    await new Promise(resolve => setTimeout(resolve, 200));
    // Only this viewer's reports go upstream, with the grid its pane holds;
    // the server decides the pty's size.
    expect(socket.sent.map(frame => JSON.parse(frame))).toEqual([
      { type: 'viewer', cols: 115, rows: 44, active: true },
      { type: 'viewer', cols: 51, rows: 19, active: true },
    ]);
  });
});
