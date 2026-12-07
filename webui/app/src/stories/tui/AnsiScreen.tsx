/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A terminal screen in a story: an ANSI frame (SGR colours and attributes,
 * rows separated by line breaks) written into the stories' read-only
 * terminal (story-terminal.ts) of exactly the frame's size, with no cursor.
 * The TUI stories (WTA-AREQ15) and the promotion monitor's TUI band draw
 * their frames with it.
 */

import { createEffect, createSignal, onCleanup, onMount } from 'solid-js';
import { disposeTerminal } from '../../lib/terminal-dispose';
import {
  HIDE_CURSOR,
  openStoryTerminal,
  storyTerminalTheme,
  type XtermLike,
} from './story-terminal';
import type { TerminalPalette } from './terminal-palettes';

export { HIDE_CURSOR };

export interface AnsiScreenProps {
  /** The frame, rows separated by `\n` (or `\r\n`). */
  ansi: string;
  cols: number;
  rows: number;
  /** The terminal's palette; absent: the design tokens' colours and xterm's 16. */
  palette?: TerminalPalette;
  testId?: string;
}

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

  onMount(async () => {
    const created = await openStoryTerminal(
      host,
      { cols: props.cols, rows: props.rows, palette: props.palette },
      () => disposed,
    );
    if (created) setTerm(created);
  });

  // The frame, the size and the palette follow the props (a picker changes
  // them without remounting the story).
  createEffect(() => {
    const current = term();
    if (!current) return;
    const data = frameData(props.ansi);
    current.options['theme'] = storyTerminalTheme(props.palette);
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
