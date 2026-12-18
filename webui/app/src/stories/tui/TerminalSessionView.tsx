/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * One recorded scenario played back over time in the UI the toolbar picked
 * (WTA-AREQ16): the agent's own TUI (`native`), its non-interactive mode
 * (`native-print`), or the Agent Harbor TUI replaying the session
 * (`ah-activity`, `ah-native`). A UI that has no recording for the scenario
 * yet says so and names how it is made; nothing is drawn by hand.
 */

import { Match, Switch, createResource, type JSX } from 'solid-js';
import { loaders, scenarios } from 'ah-recording:index';

import { CastPlayer } from './CastPlayer';
import { castFromPtyFrames, compressIdle, type TermCast } from './cast';
import { sessionMarks } from './session-marks';
import { paletteFor } from './TuiCaptureView';

export { SESSION_UIS, type SessionUi } from './session-uis';

export interface TerminalSessionViewProps {
  scenario: string;
  ui: string;
  /** The TUI theme (the `tuiTheme` global), for the palette's `auto`. */
  theme: string;
  /** The terminal palette (the `terminalPalette` global), or `auto`. */
  palette: string;
}

/** The pause the player cuts longer gaps to, in seconds. */
const IDLE_LIMIT = 2;

async function loadCast(scenario: string, ui: string): Promise<TermCast> {
  const load = loaders[scenario];
  if (!load) {
    throw new Error(
      `no recordable scenario ${scenario} (${scenarios.map(entry => entry.name).join(', ')})`,
    );
  }
  if (ui !== 'native') {
    throw new Error(
      `${scenario}: no ${ui} recording yet. It is made on a build host ` +
        '(WTA-AREQ16; ah agent record in non-interactive mode, or the Agent Harbor TUI ' +
        'replaying the session in a PTY).',
    );
  }
  const recording = await load();
  const cast = castFromPtyFrames(recording.ptyFrames);
  const start = recording.ptyFrames[0]?.timestamp ?? 0;
  return compressIdle({ ...cast, marks: sessionMarks(recording.feedEvents, start) }, IDLE_LIMIT);
}

export function TerminalSessionView(props: TerminalSessionViewProps): JSX.Element {
  const source = () => ({ scenario: props.scenario, ui: props.ui });
  const [cast] = createResource(source, ({ scenario, ui }) => loadCast(scenario, ui));
  const agent = () => scenarios.find(entry => entry.name === props.scenario)?.agent ?? '?';
  return (
    <div class="min-h-screen bg-surface-page p-6 text-primary">
      <p class="mb-2 text-xs text-muted" data-testid="session-caption">
        {props.scenario} · {agent()} · {props.ui}
      </p>
      <Switch>
        <Match when={cast.state === 'ready' && cast()}>
          {current => (
            <CastPlayer
              cast={current()}
              palette={paletteFor(props.theme, props.palette)}
              testId="session-player"
            />
          )}
        </Match>
        <Match when={cast.error as unknown}>
          <p
            class="max-w-3xl whitespace-pre-wrap font-mono text-xs text-status-error"
            data-testid="session-missing"
          >
            {String((cast.error as Error)?.message ?? cast.error)}
          </p>
        </Match>
        <Match when={true}>
          <p class="text-sm text-primary" role="status" data-testid="session-loading">
            Loading {props.scenario}…
          </p>
        </Match>
      </Switch>
    </div>
  );
}
