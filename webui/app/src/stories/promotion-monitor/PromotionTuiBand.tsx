/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The promotion-monitor TUI panel: the plugin's own `renderTui` ANSI frame,
 * written into an `@xterm/xterm` terminal exactly the size of the box the TUI
 * gives the panel in its Analytics band (`crates/ah-tui/src/view/
 * analytics_view.rs`: 7 rows, the first the container's tab strip, so 6 rows
 * of content by the band's width).
 *
 * The terminal takes its background, foreground and font from the WebUI's
 * design tokens, so it follows the theme; the 16 ANSI colours the frame uses
 * stay xterm's standard palette, as in a real terminal.
 */

import { createSignal, onCleanup, onMount } from 'solid-js';
import { renderTui } from '../../../../../js-libs/plugin-host/plugins/promotion-monitor/render-tui.mjs';
import type { PanelState } from './fixtures';
import { disposeTerminal } from '../../lib/terminal-dispose';

/** Hide the cursor (DECTCEM reset): the TUI compositor draws none in a panel. */
export const HIDE_CURSOR = '\u001b[?25l';

export interface PromotionTuiBandProps {
  state: PanelState;
  /** The box width in cells. */
  cols: number;
  /** The box height in cells. */
  rows: number;
  /** What the size stands for, shown above the terminal. */
  caption: string;
}

/** Minimal surface of xterm's `Terminal` this component uses. */
interface XtermLike {
  open(el: HTMLElement): void;
  write(data: string, callback?: () => void): void;
  dispose(): void;
}

type XtermCtor = new (opts: Record<string, unknown>) => XtermLike;

export function PromotionTuiBand(props: PromotionTuiBandProps) {
  let host!: HTMLDivElement;
  let term: XtermLike | undefined;
  let disposed = false;
  // Until the frame is written the band is marked `data-story-loading`, which
  // the screenshot capture waits on.
  const [drawn, setDrawn] = createSignal(false);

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
    const token = (name: string): string => css.getPropertyValue(name).trim();
    term = new Terminal({
      cols: props.cols,
      rows: props.rows,
      disableStdin: true,
      cursorBlink: false,
      fontFamily: token('--font-mono') || undefined,
      theme: {
        background: token('--surface-inset'),
        foreground: token('--text-primary'),
      },
    });
    term.open(host);
    term.write(HIDE_CURSOR + renderTui(props.state, { cols: props.cols, rows: props.rows }));
    setDrawn(true);
  });

  onCleanup(() => {
    disposed = true;
    if (term) disposeTerminal(term);
  });

  return (
    <div
      class="min-h-screen bg-surface-page p-6 text-primary"
      data-story-loading={drawn() ? undefined : 'true'}
    >
      <p class="mb-2 text-xs text-muted" data-testid="tui-band-caption">
        {props.caption}
      </p>
      <div
        class="inline-block rounded border border-bdr bg-surface-inset p-1"
        data-testid="tui-band"
        data-cols={props.cols}
        data-rows={props.rows}
      >
        <div ref={host} />
      </div>
    </div>
  );
}
