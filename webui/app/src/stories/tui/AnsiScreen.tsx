/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A terminal screen in a story: an ANSI frame (SGR colours and attributes,
 * rows separated by line breaks) written into an `@xterm/xterm` terminal of
 * exactly the frame's size, read-only, with no cursor. The TUI stories
 * (WTA-AREQ15) and the promotion monitor's TUI band draw their frames with it.
 *
 * Without a palette the terminal takes its background, foreground and font
 * from the WebUI's design tokens and keeps xterm's standard 16 colours; with
 * one (the "Terminal palette" picker) it draws as a terminal with that
 * palette would.
 */

import { createEffect, createSignal, onCleanup, onMount } from 'solid-js';
import { disposeTerminal } from '../../lib/terminal-dispose';
import { xtermTheme, type TerminalPalette } from './terminal-palettes';

/** Hide the cursor (DECTCEM reset): nobody types into a frame. */
export const HIDE_CURSOR = '\u001b[?25l';

export interface AnsiScreenProps {
  /** The frame, rows separated by `\n` (or `\r\n`). */
  ansi: string;
  cols: number;
  rows: number;
  /** The terminal's palette; absent: the design tokens' colours and xterm's 16. */
  palette?: TerminalPalette;
  testId?: string;
}

/** Minimal surface of xterm's `Terminal` this component uses. */
interface XtermLike {
  open(el: HTMLElement): void;
  write(data: string, callback?: () => void): void;
  reset(): void;
  resize(cols: number, rows: number): void;
  options: Record<string, unknown>;
  dispose(): void;
}

type XtermCtor = new (opts: Record<string, unknown>) => XtermLike;

/** The frame as xterm takes it: every row break a CR LF, from the home position. */
export function frameData(ansi: string): string {
  return `${HIDE_CURSOR}\u001b[H${ansi.replace(/\r?\n/g, '\r\n')}`;
}

export function AnsiScreen(props: AnsiScreenProps) {
  let host!: HTMLDivElement;
  const [term, setTerm] = createSignal<XtermLike>();
  let disposed = false;
  // Until the frame is written the screen is marked `data-story-loading`,
  // which the screenshot capture waits on.
  const [drawn, setDrawn] = createSignal(false);

  const theme = (): Record<string, unknown> => {
    if (props.palette) return xtermTheme(props.palette);
    const css = getComputedStyle(document.documentElement);
    const token = (name: string): string => css.getPropertyValue(name).trim();
    return { background: token('--surface-inset'), foreground: token('--text-primary') };
  };

  onMount(async () => {
    // xterm is CommonJS: import it on the client only and accept either the
    // named or the default export (as TerminalPanel does).
    const mod = (await import('@xterm/xterm')) as unknown as {
      Terminal?: XtermCtor;
      default?: { Terminal?: XtermCtor };
    };
    await import('@xterm/xterm/css/xterm.css').catch(() => undefined);
    const Terminal = mod.Terminal ?? mod.default?.Terminal;
    if (!Terminal || disposed) return;
    const css = getComputedStyle(document.documentElement);
    const created = new Terminal({
      cols: props.cols,
      rows: props.rows,
      disableStdin: true,
      cursorBlink: false,
      scrollback: 0,
      fontFamily: css.getPropertyValue('--font-mono').trim() || undefined,
      theme: theme(),
    });
    created.open(host);
    setTerm(created);
  });

  // The frame, the size and the palette follow the props (a picker changes
  // them without remounting the story).
  createEffect(() => {
    const current = term();
    if (!current) return;
    const data = frameData(props.ansi);
    current.options['theme'] = theme();
    current.resize(props.cols, props.rows);
    current.reset();
    setDrawn(false);
    current.write(data, () => setDrawn(true));
  });

  onCleanup(() => {
    disposed = true;
    const current = term();
    if (current) disposeTerminal(current);
  });

  return (
    <div
      ref={host}
      class="inline-block"
      data-testid={props.testId ?? 'ansi-screen'}
      data-cols={props.cols}
      data-rows={props.rows}
      data-story-loading={drawn() ? undefined : 'true'}
    />
  );
}
