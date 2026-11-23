/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The activity feed's verbosity knob (specs/Activity-Feed-Presentation.md,
 * AFP-AREQ4): Summary, Default, Detailed, Everything. It is a popup menu
 * opened from a small level glyph beside the view switch's GUI choice (the
 * operator, 2026-11-21: "the verbosity picker can be shown as a popup menu
 * that can be opened by clicking at appropriate control/symbol within the GUI
 * choice"). `Alt+V` (`⌥V`) cycles it. A change holds for this session's view;
 * "Save as default" makes it the user's `ui.activity.verbosity`.
 */

import { createSignal, For, Show, type JSX } from 'solid-js';

import {
  VERBOSITY_LEVELS,
  nextVerbosity,
  type Verbosity,
} from '@agent-harbor/webui-shared/lib/activity-presentation';

import { PopupMenu } from '../llm-traffic/TrafficToolbar';

/** Whether the browser runs on macOS (its keys read ⌥, not Alt). */
const onMac = () =>
  typeof navigator !== 'undefined' && /mac/i.test(navigator.platform || navigator.userAgent);

/** The knob's key as the bar and the help show it. */
export const verbosityKeyLabel = (): string => `${onMac() ? '⌥' : 'Alt+'}V`;

/** Whether a keydown is the knob's key (by its code: ⌥V types `√` on macOS). */
export const isVerbosityKey = (event: KeyboardEvent): boolean =>
  event.altKey && !event.ctrlKey && !event.metaKey && event.code === 'KeyV';

export { nextVerbosity };

/** What each level shows, in a line (AFP-AREQ4's table). */
export const VERBOSITY_DESCRIPTIONS: Record<Verbosity, string> = {
  0: 'Messages only; each turn’s tool work in one line',
  1: 'Messages, grouped tool runs, short outputs',
  2: 'Every tool call on its own row, longer outputs',
  3: 'Technical events too, full outputs',
};

/** The level glyph: one to four bars, as many as the level shows. */
function LevelGlyph(props: { level: Verbosity }): JSX.Element {
  return (
    <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true">
      <For each={[0, 1, 2, 3]}>
        {bar => (
          <rect
            x={bar * 2.6}
            y={7 - bar * 2}
            width="1.8"
            height={3 + bar * 2}
            rx="0.5"
            fill="currentColor"
            opacity={bar <= props.level ? 1 : 0.28}
          />
        )}
      </For>
    </svg>
  );
}

export interface VerbosityMenuButtonProps {
  level: Verbosity;
  /** The user's saved level (`ui.activity.verbosity`). */
  saved: Verbosity;
  onChange: (level: Verbosity) => void;
  onSave: () => void;
  /** Whether GUI is the view shown (choosing a level otherwise switches to it). */
  guiShown: boolean;
  onShowGui: () => void;
  /** The look of the switch's segment, as selected or not. */
  class?: string;
}

/**
 * The GUI choice's verbosity affordance: a level glyph and a chevron that
 * open the menu. The GUI choice itself still switches views.
 */
export function VerbosityMenuButton(props: VerbosityMenuButtonProps): JSX.Element {
  let button: HTMLButtonElement | undefined;
  const [open, setOpen] = createSignal(false);
  const name = () => VERBOSITY_LEVELS[props.level]?.name ?? String(props.level);
  const choose = (level: Verbosity) => {
    props.onChange(level);
    if (!props.guiShown) props.onShowGui();
    setOpen(false);
    button?.focus();
  };
  return (
    <>
      <button
        ref={button}
        type="button"
        class={`flex h-full items-center gap-0.5 rounded px-1 py-1 focus:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400/50 ${props.class ?? ''}`}
        aria-haspopup="menu"
        aria-expanded={open()}
        aria-label={`Activity verbosity: ${name()} (${verbosityKeyLabel()} cycles)`}
        aria-keyshortcuts="Alt+V"
        title={`How much of the agent's activity the feed shows: ${name()} (${verbosityKeyLabel()} cycles)`}
        data-testid="activity-verbosity"
        data-level={props.level}
        onClick={() => setOpen(value => !value)}
        onKeyDown={event => {
          if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
            event.preventDefault();
            setOpen(true);
          }
        }}
      >
        <LevelGlyph level={props.level} />
        <span class="text-[9px] leading-none" aria-hidden="true">
          ▾
        </span>
      </button>
      <Show when={open() && button}>
        <PopupMenu
          anchor={button!}
          onClose={() => setOpen(false)}
          label="Activity verbosity"
          testId="activity-verbosity-menu"
          align="left"
          above
          class="w-[19rem]"
        >
          <div class="flex items-center justify-between px-3 pb-1 pt-0.5 text-[10px] uppercase tracking-wide text-muted">
            <span>Activity verbosity</span>
            <kbd class="font-mono normal-case" data-testid="activity-verbosity-key">
              {verbosityKeyLabel()} cycles
            </kbd>
          </div>
          <For each={VERBOSITY_LEVELS}>
            {level => (
              <button
                type="button"
                role="menuitemradio"
                aria-checked={props.level === level.level}
                class="flex w-full items-start gap-2 px-3 py-1.5 text-left text-primary hover:bg-surface-overlay focus:bg-surface-overlay focus:outline-none"
                data-testid={`activity-verbosity-level-${level.level}`}
                onClick={() => choose(level.level)}
              >
                <span class="mt-px w-3 flex-none text-brand" aria-hidden="true">
                  {props.level === level.level ? '●' : ''}
                </span>
                <span class="flex min-w-0 flex-1 flex-col">
                  <span class="flex items-center gap-1.5">
                    {level.name}
                    <Show when={props.saved === level.level}>
                      <span class="text-[10px] text-muted">(your default)</span>
                    </Show>
                  </span>
                  <span class="text-[11px] text-muted">{VERBOSITY_DESCRIPTIONS[level.level]}</span>
                </span>
              </button>
            )}
          </For>
          <div class="my-1 h-px bg-bdr-subtle" role="separator" />
          <button
            type="button"
            role="menuitem"
            aria-disabled={props.level === props.saved}
            class="flex w-full items-center gap-2 px-3 py-1.5 text-left hover:bg-surface-overlay focus:bg-surface-overlay focus:outline-none aria-disabled:text-muted"
            classList={{ 'text-primary': props.level !== props.saved }}
            data-testid="activity-verbosity-save"
            title="Use this level for every session (ui.activity.verbosity)"
            onClick={() => {
              if (props.level === props.saved) return;
              props.onSave();
              setOpen(false);
              button?.focus();
            }}
          >
            <span class="w-3 flex-none" />
            {props.level === props.saved ? 'Saved as default' : 'Save as default'}
          </button>
        </PopupMenu>
      </Show>
    </>
  );
}
