/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * One step of a TUI capture (WTA-AREQ15): loads `<scenario>/<style>/<theme>/<script>`
 * from the `ah-tui-capture` plugin (capturing it once first when it is not
 * cached) and draws the step's screen at the capture's size, in the palette
 * the toolbar picked.
 */

import { Match, Show, Switch, createResource, type JSX } from 'solid-js';
import { loaders } from 'ah-tui-capture:index';

import { AnsiScreen } from './AnsiScreen';
import { TERMINAL_PALETTES, autoPalette, type TerminalPaletteId } from './terminal-palettes';
import type { TuiCapture } from './types';

export interface TuiCaptureViewProps {
  scenario: string;
  /** The card style (the `tuiCardStyle` global; AAT-AREQ3). */
  cardStyle: string;
  /** The TUI theme (the `tuiTheme` global). */
  theme: string;
  /** The terminal palette (the `terminalPalette` global), or `auto`. */
  palette: string;
  /** The key script's name. */
  script: string;
  /** The step to show. */
  step: string;
}

export function paletteFor(theme: string, palette: string) {
  const id = (palette in TERMINAL_PALETTES ? palette : autoPalette(theme)) as TerminalPaletteId;
  return TERMINAL_PALETTES[id];
}

export function TuiCaptureView(props: TuiCaptureViewProps): JSX.Element {
  const ref = () => `${props.scenario}/${props.cardStyle}/${props.theme}/${props.script}`;
  const [capture] = createResource(ref, async (key): Promise<TuiCapture> => {
    const load = loaders[key];
    if (!load) throw new Error(`no TUI capture ${key} (ah-tui-capture:index lists them)`);
    return load();
  });
  const step = () => {
    const current = capture.state === 'ready' ? capture() : undefined;
    return current?.steps.find(candidate => candidate.name === props.step);
  };
  return (
    <div class="min-h-screen bg-surface-page p-6 text-primary">
      <Switch>
        <Match when={capture.state === 'ready' && capture()}>
          {current => (
            <Show
              when={step()}
              fallback={
                <p class="font-mono text-xs text-status-error" data-testid="tui-capture-no-step">
                  The capture has no step {props.step} (it has{' '}
                  {current()
                    .steps.map(candidate => candidate.name)
                    .join(', ')}
                  ).
                </p>
              }
            >
              {shown => (
                <>
                  <p class="mb-2 text-xs text-muted" data-testid="tui-capture-caption">
                    {props.scenario} · {props.cardStyle} · {props.theme} · {shown().name} ·{' '}
                    {current().cols}×{current().rows} · {current().ah}
                  </p>
                  <AnsiScreen
                    ansi={shown().ansi}
                    cols={current().cols}
                    rows={current().rows}
                    palette={paletteFor(props.theme, props.palette)}
                    testId="tui-capture-screen"
                  />
                </>
              )}
            </Show>
          )}
        </Match>
        <Match when={capture.error as unknown}>
          <p
            class="max-w-3xl whitespace-pre-wrap font-mono text-xs text-status-error"
            data-testid="tui-capture-failed"
          >
            {String((capture.error as Error)?.message ?? capture.error)}
          </p>
        </Match>
        <Match when={true}>
          <p class="text-sm text-primary" role="status" data-testid="tui-capture-loading">
            Capturing {ref()}… (once; cached under target/tui-captures/)
          </p>
        </Match>
      </Switch>
    </div>
  );
}
