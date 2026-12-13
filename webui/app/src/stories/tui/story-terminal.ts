/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The read-only xterm.js terminal the TUI stories draw into (WTA-AREQ15,
 * WTA-AREQ16): `AnsiScreen` writes one frame into it, `CastPlayer` a session
 * over time. Without a palette it takes its background, foreground and font
 * from the WebUI's design tokens and keeps xterm's standard 16 colours; with
 * one (the "Terminal palette" picker) it draws as a terminal with that
 * palette would.
 */

import { xtermTheme, type TerminalPalette } from './terminal-palettes';

/** Hide the cursor (DECTCEM reset): nobody types into a story's terminal. */
export const HIDE_CURSOR = '\u001b[?25l';

/** Minimal surface of xterm's `Terminal` the stories use. */
export interface XtermLike {
  open(el: HTMLElement): void;
  write(data: string, callback?: () => void): void;
  reset(): void;
  resize(cols: number, rows: number): void;
  options: Record<string, unknown>;
  dispose(): void;
}

type XtermCtor = new (opts: Record<string, unknown>) => XtermLike;

/** The xterm theme for `palette`, or the design tokens' colours without one. */
export function storyTerminalTheme(palette?: TerminalPalette): Record<string, unknown> {
  if (palette) return xtermTheme(palette);
  const css = getComputedStyle(document.documentElement);
  const token = (name: string): string => css.getPropertyValue(name).trim();
  return { background: token('--surface-inset'), foreground: token('--text-primary') };
}

/**
 * Opens a read-only terminal of `cols`×`rows` in `host`; `undefined` when
 * xterm cannot load or `cancelled()` became true meanwhile.
 */
export async function openStoryTerminal(
  host: HTMLElement,
  opts: { cols: number; rows: number; palette?: TerminalPalette | undefined },
  cancelled: () => boolean,
): Promise<XtermLike | undefined> {
  // xterm is CommonJS: import it on the client only and accept either the
  // named or the default export (as TerminalPanel does).
  const mod = (await import('@xterm/xterm')) as unknown as {
    Terminal?: XtermCtor;
    default?: { Terminal?: XtermCtor };
  };
  await import('@xterm/xterm/css/xterm.css').catch(() => undefined);
  const Terminal = mod.Terminal ?? mod.default?.Terminal;
  if (!Terminal || cancelled()) return undefined;
  const css = getComputedStyle(document.documentElement);
  const term = new Terminal({
    cols: opts.cols,
    rows: opts.rows,
    disableStdin: true,
    cursorBlink: false,
    // Never focused (stdin disabled): no cursor, without writing DECTCEM into the stream.
    cursorInactiveStyle: 'none',
    scrollback: 0,
    fontFamily: css.getPropertyValue('--font-mono').trim() || undefined,
    theme: storyTerminalTheme(opts.palette),
  });
  term.open(host);
  return term;
}
