/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The scenario picker of the page stories that show a whole session
 * (specs/WebUI-Testing-Architecture.md, WTA-AREQ13, amendment of 2026-11-19:
 * "Having a scenario picker in some stories is also a possibility"): a
 * Storybook control listing every recordable scenario (`ah-recording:index`,
 * built by the plugin). Choosing one re-renders the page from its recording.
 * A recorded scenario loads at once; one not recorded yet is recorded once
 * (about a minute) while the page says so, and a recorder that cannot run says why.
 */

import { Match, Show, Switch, createMemo, createResource, type JSX } from 'solid-js';
import { loaders, scenarios } from 'ah-recording:index';

import type { RecordedFixture } from '../fixtures/recorded';

/** The story's args: the scenario whose recording the page serves. */
export interface ScenarioArgs {
  scenario: string;
}

/** `args` and `argTypes` of a story with the picker, opening on `initial`. */
export function scenarioPicker(initial: RecordedFixture) {
  return {
    args: { scenario: initial.meta.name },
    argTypes: {
      scenario: {
        name: 'Scenario',
        description:
          'The recorded scenario the page serves (tests/scenarios/webui-state/ and the session-format parity scenarios). One not recorded yet is recorded once.',
        control: { type: 'select' as const },
        options: scenarios.map(scenario => scenario.name),
        labels: Object.fromEntries(
          scenarios.map(scenario => [
            scenario.name,
            `${scenario.name} (${scenario.agent}${scenario.recorded ? '' : ', not recorded yet'})`,
          ]),
        ),
      },
    },
  };
}

/**
 * The page over the chosen scenario's recording: `initial` at once, another
 * through its loader (recording it first when it is not cached).
 */
export function RecordedScenario(props: {
  scenario: string | undefined;
  initial: RecordedFixture;
  children: (recording: RecordedFixture) => JSX.Element;
}): JSX.Element {
  const name = () => props.scenario ?? props.initial.meta.name;
  const ready = createMemo(() => (name() === props.initial.meta.name ? props.initial : undefined));
  const [loaded] = createResource(
    () => (ready() ? false : name()),
    async scenario => {
      const load = loaders[scenario];
      if (!load) throw new Error(`no recordable scenario ${scenario}`);
      return load();
    },
  );
  const recording = () => ready() ?? (loaded.state === 'ready' ? loaded() : undefined);
  const recordedAlready = () => scenarios.find(scenario => scenario.name === name())?.recorded;
  return (
    <Switch>
      <Match when={recording()}>
        {/* Keyed: a new recording is a new page (a new view model). */}
        <Show when={recording()} keyed>
          {current => props.children(current)}
        </Show>
      </Match>
      <Match when={loaded.error as unknown}>
        <div
          class="flex h-screen items-center justify-center bg-surface-page p-6"
          data-testid="scenario-recording-failed"
        >
          <p class="max-w-2xl whitespace-pre-wrap font-mono text-xs text-status-error">
            {String((loaded.error as Error)?.message ?? loaded.error)}
          </p>
        </div>
      </Match>
      <Match when={true}>
        <div
          class="flex h-screen flex-col items-center justify-center gap-2 bg-surface-page"
          role="status"
          data-testid="scenario-recording"
        >
          <span class="text-sm text-primary">
            {recordedAlready() ? 'Loading' : 'Recording'} the scenario {name()}…
          </span>
          <Show when={!recordedAlready()}>
            <span class="text-xs text-muted">
              It is recorded once (about a minute) and cached under target/webui-recordings/.
            </span>
          </Show>
        </div>
      </Match>
    </Switch>
  );
}
