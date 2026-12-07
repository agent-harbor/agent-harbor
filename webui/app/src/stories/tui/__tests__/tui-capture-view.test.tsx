/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * WTA-AREQ15: a TUI story draws the step it names from the capture of its
 * scenario, card style, theme and script, at the capture's size, in the palette the
 * toolbar picked ("auto": one matching the TUI theme's lightness).
 *
 * Mock justification: xterm.js needs a canvas, so the terminal is a recorder
 * of what is written into it and with which theme; the capture index is a
 * stand-in, because real captures come from the `ah` viewer on a build host
 * (the plugin's cache is tested in ah-tui-capture-plugin.test.ts).
 */

import { render, screen, waitFor } from '@solidjs/testing-library';
import { describe, expect, it, vi } from 'vitest';

import { frameData } from '../AnsiScreen';
import { TERMINAL_PALETTES } from '../terminal-palettes';
import { TuiCaptureView } from '../TuiCaptureView';

const terminals: { opts: Record<string, unknown>; written: string[]; theme: unknown }[] = [];
vi.mock('@xterm/xterm', () => ({
  Terminal: class {
    options: Record<string, unknown> = {};
    record: { opts: Record<string, unknown>; written: string[]; theme: unknown };
    constructor(opts: Record<string, unknown>) {
      this.record = { opts, written: [], theme: undefined };
      terminals.push(this.record);
    }
    open(): void {}
    write(data: string, done?: () => void): void {
      this.record.written.push(data);
      this.record.theme = this.options['theme'];
      done?.();
    }
    reset(): void {}
    resize(): void {}
    dispose(): void {}
  },
}));

vi.mock('ah-tui-capture:index', () => ({
  themes: ['catppuccin-mocha', 'terminal-light'],
  styles: ['bands', 'outlined'],
  scripts: ['default'],
  scenarios: ['demo'],
  loaders: {
    'demo/bands/terminal-light/default': () =>
      Promise.resolve({
        theme: 'terminal-light',
        ui: 'activity',
        cols: 100,
        rows: 30,
        ah: 'ah 1.0',
        steps: [
          { name: 'rest', keys: [], ansi: '\u001b[44mREST\u001b[0m\nrow 2', text: 'REST\nrow 2' },
          { name: 'open-one', keys: ['Enter'], ansi: 'OPEN', text: 'OPEN' },
        ],
      }),
  },
}));

describe('TuiCaptureView (WTA-AREQ15)', () => {
  it('draws the named step at the capture size in the auto palette', async () => {
    terminals.length = 0;
    render(() => (
      <TuiCaptureView
        scenario="demo"
        cardStyle="bands"
        theme="terminal-light"
        palette="auto"
        script="default"
        step="open-one"
      />
    ));
    await waitFor(() => expect(terminals[0]?.written.length).toBe(1), { timeout: 10_000 });
    expect(terminals[0]!.opts['cols']).toBe(100);
    expect(terminals[0]!.opts['rows']).toBe(30);
    expect(terminals[0]!.written[0]).toBe(frameData('OPEN'));
    // terminal-light: a light palette (Catppuccin Latte).
    expect((terminals[0]!.theme as { background: string }).background).toBe(
      TERMINAL_PALETTES['catppuccin-latte'].background,
    );
    expect(screen.getByTestId('tui-capture-caption').textContent).toContain('open-one');
  });

  it('a picked palette wins over auto', async () => {
    terminals.length = 0;
    render(() => (
      <TuiCaptureView
        scenario="demo"
        cardStyle="bands"
        theme="terminal-light"
        palette="solarized-light"
        script="default"
        step="rest"
      />
    ));
    await waitFor(() => expect(terminals[0]?.written.length).toBe(1), { timeout: 10_000 });
    expect((terminals[0]!.theme as { blue: string }).blue).toBe('#268bd2');
    expect(terminals[0]!.written[0]).toBe(frameData('\u001b[44mREST\u001b[0m\nrow 2'));
    expect(terminals[0]!.written[0]).toContain('REST\u001b[0m\r\nrow 2');
  });

  it('a step the capture lacks, and a capture that does not exist, say so', async () => {
    render(() => (
      <TuiCaptureView
        scenario="demo"
        cardStyle="bands"
        theme="terminal-light"
        palette="auto"
        script="default"
        step="full"
      />
    ));
    expect((await screen.findByTestId('tui-capture-no-step')).textContent).toContain(
      'rest, open-one',
    );
    render(() => (
      <TuiCaptureView
        scenario="demo"
        cardStyle="bands"
        theme="catppuccin-mocha"
        palette="auto"
        script="default"
        step="rest"
      />
    ));
    expect((await screen.findByTestId('tui-capture-failed')).textContent).toContain(
      'no TUI capture demo/bands/catppuccin-mocha/default',
    );
  });
});
