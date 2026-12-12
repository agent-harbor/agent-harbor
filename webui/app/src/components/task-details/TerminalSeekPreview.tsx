/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The TUI view at a moment (specs/WebUI-Task-Details-Page.md, TDP-AREQ7, "the
 * timeline scrubs the TUI"): the terminal as it was then, read-only, over the
 * live or replayed terminal while the activity strip previews or seeks. It
 * asks for the nearest keyframe before the moment and the output after it
 * (`createKeyframeClient`, which keeps the screens it has seen), resets its
 * own terminal, writes the keyframe's screen and then the output. The latest
 * moment wins: an answer for a moment the pointer has left is dropped.
 *
 * `data-rendered-at` names the moment the terminal shows once it is written
 * (the budget test reads it), and "Back to live" returns to the live view.
 *
 * `bare`: the same painting without the bar, where the TUI view opens (the
 * latest state, shown over the terminal that catches up hidden underneath,
 * operator amendment 2026-11-21 to TDP-AREQ7).
 */

import { Show, createEffect, createSignal, onCleanup, onMount, type JSX } from 'solid-js';

import { format, t } from '@agent-harbor/webui-shared/l10n';
import type { TerminalAtMoment } from '@agent-harbor/webui-shared/lib/terminal-keyframes';

import { disposeTerminal } from '../../lib/terminal-dispose';
import { TERMINAL_FONT_PX } from '../../lib/terminal-layout';
import { followTerminalTheme, terminalThemeColors } from '../../lib/terminal-theme';

interface PreviewTerminal {
  write(data: string | Uint8Array, callback?: () => void): void;
  resize(cols: number, rows: number): void;
  reset(): void;
  open(container: HTMLElement): void;
  dispose(): void;
  options?: { theme?: Record<string, string> };
}

function bytes(base64: string): Uint8Array {
  return Uint8Array.from(atob(base64), c => c.charCodeAt(0));
}

export function TerminalSeekPreview(props: {
  /** The moment to show (Unix ms). */
  atMs: number;
  /** The terminal at a moment (the keyframe client). */
  load: (atMs: number) => Promise<TerminalAtMoment | undefined>;
  /** Whether the moment is a committed seek (the pill says "Back to live"). */
  committed?: boolean;
  onBackToLive?: () => void;
  /** No bar: the terminal alone, laid out as the TUI view's own terminal. */
  bare?: boolean;
  /** Written after the output (the recording's "[end of recording]" line). */
  trailer?: string;
}): JSX.Element {
  let host: HTMLDivElement | undefined;
  const [term, setTerm] = createSignal<PreviewTerminal>();
  const [renderedAt, setRenderedAt] = createSignal<number>();
  const [error, setError] = createSignal<string>();
  let generation = 0;

  let stopTheme = () => {};
  onMount(() => {
    let disposed = false;
    void (async () => {
      const xtermMod = await import('@xterm/xterm');
      await import('@xterm/xterm/css/xterm.css').catch(() => undefined);
      if (disposed || !host) return;
      const anyXterm = xtermMod as unknown as { Terminal?: unknown; default?: unknown };
      const TerminalCtor = (anyXterm.Terminal ??
        (anyXterm.default as { Terminal?: unknown } | undefined)?.Terminal ??
        anyXterm.default) as new (options: Record<string, unknown>) => PreviewTerminal;
      const instance = new TerminalCtor({
        cols: 80,
        rows: 24,
        cursorBlink: false,
        disableStdin: true,
        // A moment in the past: nobody types into it (VIEW-6).
        cursorInactiveStyle: 'none',
        fontFamily:
          'ui-monospace, SFMono-Regular, "SF Mono", Menlo, Consolas, "Liberation Mono", monospace',
        fontSize: TERMINAL_FONT_PX,
        theme: terminalThemeColors(),
      });
      instance.open(host);
      stopTheme = followTerminalTheme(instance);
      setTerm(instance);
    })();
    onCleanup(() => {
      disposed = true;
      stopTheme();
      // No answer still loading writes into it once it is gone.
      generation++;
      const instance = term();
      if (instance) disposeTerminal(instance);
    });
  });

  createEffect(() => {
    const instance = term();
    const at = props.atMs;
    if (!instance) return;
    const mine = ++generation;
    const started = performance.now();
    props
      .load(at)
      .then(moment => {
        if (mine !== generation) return;
        setError(undefined);
        if (!moment) {
          instance.reset();
          setRenderedAt(at);
          return;
        }
        instance.reset();
        instance.resize(moment.keyframe.cols, moment.keyframe.rows);
        instance.write(moment.screen);
        for (const output of moment.output) {
          if (output.kind === 'resize') instance.resize(output.cols, output.rows);
          else instance.write(bytes(output.dataBase64));
        }
        if (props.trailer) instance.write(props.trailer);
        // Rendered once xterm has parsed everything written before this.
        instance.write('', () => {
          if (mine !== generation) return;
          setRenderedAt(at);
          host?.setAttribute('data-render-ms', (performance.now() - started).toFixed(1));
        });
      })
      .catch((reason: unknown) => {
        if (mine === generation)
          setError(reason instanceof Error ? reason.message : String(reason));
      });
  });

  const clock = () =>
    new Date(props.atMs).toLocaleTimeString(undefined, {
      hour: '2-digit',
      minute: '2-digit',
      second: '2-digit',
    });
  /** The bar's caption: a committed seek or a preview, at the clock time. */
  const caption = () => {
    const time = clock();
    return props.committed
      ? format(
          t({
            comment: 'time is a clock time (HH:MM:SS) on the session timeline.',
          })`The terminal at ${time}`,
        )
      : format(
          t({
            comment: 'time is a clock time (HH:MM:SS) on the session timeline.',
          })`Preview of the terminal at ${time}`,
        );
  };

  return (
    <div
      class={`absolute inset-0 flex flex-col bg-terminal ${props.bare ? 'z-10' : 'z-20'}`}
      data-testid={props.bare ? 'terminal-latest-state' : 'terminal-seek-preview'}
      data-at={props.atMs}
      data-rendered-at={renderedAt()}
    >
      <Show when={!props.bare}>
        <div class="flex min-h-9 flex-none items-center gap-2 border-b border-terminal-frame bg-surface-section px-3 py-1 text-xs">
          <span class="tabular-nums text-secondary">{caption()}</span>
          <Show when={error()}>
            <span class="truncate text-status-error-text">{error()}</span>
          </Show>
          <button
            type="button"
            class="btn btn-secondary btn-sm ms-auto h-7"
            data-testid="terminal-back-to-live"
            onClick={() => props.onBackToLive?.()}
          >
            {format(t`Back to live`)}
          </button>
        </div>
      </Show>
      <div ref={host} class="min-h-0 flex-1 overflow-auto p-1.5" dir="ltr" />
    </div>
  );
}
