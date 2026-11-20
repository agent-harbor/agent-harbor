/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The activity feed's verbosity knob (specs/Activity-Feed-Presentation.md,
 * AFP-AREQ4): Summary, Default, Detailed, Everything. `Alt+V` (`⌥V`) cycles
 * it. A change holds for this session's view; "Save as default" makes it the
 * user's `ui.activity.verbosity`.
 */

import { For, Show, type JSX } from 'solid-js';

import {
  VERBOSITY_LEVELS,
  nextVerbosity,
  type Verbosity,
} from '@agent-harbor/webui-shared/lib/activity-presentation';

/** Whether the browser runs on macOS (its keys read ⌥, not Alt). */
const onMac = () =>
  typeof navigator !== 'undefined' && /mac/i.test(navigator.platform || navigator.userAgent);

/** The knob's key as the bar and the help show it. */
export const verbosityKeyLabel = (): string => `${onMac() ? '⌥' : 'Alt+'}V`;

/** Whether a keydown is the knob's key (by its code: ⌥V types `√` on macOS). */
export const isVerbosityKey = (event: KeyboardEvent): boolean =>
  event.altKey && !event.ctrlKey && !event.metaKey && event.code === 'KeyV';

export { nextVerbosity };

export function VerbosityControl(props: {
  level: Verbosity;
  /** The user's saved level (`ui.activity.verbosity`). */
  saved: Verbosity;
  onChange: (level: Verbosity) => void;
  onSave: () => void;
}): JSX.Element {
  return (
    <div class="flex flex-none items-center gap-1" data-testid="activity-verbosity">
      <label class="sr-only" for="activity-verbosity-select">
        Activity verbosity
      </label>
      <select
        id="activity-verbosity-select"
        class="h-6 rounded-md border border-bdr-subtle bg-surface-page/70 px-1 text-xs text-secondary hover:text-primary focus:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400/50"
        title={`How much of the agent's activity the feed shows (${verbosityKeyLabel()} cycles)`}
        aria-keyshortcuts="Alt+V"
        data-testid="activity-verbosity-select"
        value={String(props.level)}
        onChange={event => props.onChange(Number(event.currentTarget.value) as Verbosity)}
      >
        <For each={VERBOSITY_LEVELS}>
          {level => <option value={String(level.level)}>{level.name}</option>}
        </For>
      </select>
      <Show when={props.level !== props.saved}>
        <button
          type="button"
          class="rounded px-1 text-[11px] text-muted hover:text-brand-primary focus:outline-none focus-visible:underline"
          data-testid="activity-verbosity-save"
          title="Use this level for every session (ui.activity.verbosity)"
          onClick={() => props.onSave()}
        >
          Save as default
        </button>
      </Show>
    </div>
  );
}
