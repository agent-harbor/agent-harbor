/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * PROTOTYPE-ONLY: the `[GUI [E]]` control of feed-styles.md FST-B-25. The In
 * Page chat stories put it in `GuiChoiceTriggerOverrideContext`, so the view
 * switch's GUI choice reads "GUI" (`[data-gui-switch]`, which still switches
 * views) followed by a nested, smaller frameless box on a slightly different background (`[data-gui-style-button]`)
 * holding the GUI style's initial: E Executive, C Compact, D Detailed, F Full.
 * The box opens the style popup on production's popup surface (`PopupMenu`,
 * the verbosity menu of commit 47718ca7e3 in its look): the styles as radio
 * items, a separator, Save as default, `Alt+V`.
 *
 * The page's own verbosity stays the knob's state underneath: choosing a
 * style sets it (Executive 0 … Full 3), and `Alt+V` (the page cycles it)
 * moves the style along, so the two never disagree.
 */

import { createEffect, createSignal, For, on, onMount, Show, type Component } from 'solid-js';

import { PopupMenu } from '../../../components/llm-traffic/TrafficToolbar';
import {
  verbosityKeyLabel,
  type VerbosityMenuButtonProps,
} from '../../../components/task-details/VerbosityControl';
import {
  GUI_STYLE_IDS,
  GUI_STYLES,
  STYLE_FOR_VERBOSITY,
  VERBOSITY_FOR_STYLE,
  type GuiStyle,
} from './gui-style';
import './gui-style-control.css';

/** The story's GUI style: what the box shows and the feed renders. */
export interface GuiStyleStore {
  style: () => GuiStyle;
  setStyle: (style: GuiStyle) => void;
}

function GuiStyleButton(props: VerbosityMenuButtonProps & { store: GuiStyleStore }) {
  let button!: HTMLButtonElement;
  const [open, setOpen] = createSignal(false);
  const info = () => GUI_STYLES[props.store.style()];
  const savedStyle = () => STYLE_FOR_VERBOSITY[props.saved];
  const choose = (style: GuiStyle) => {
    props.store.setStyle(style);
    props.onChange(VERBOSITY_FOR_STYLE[style]);
    if (!props.guiShown) props.onShowGui();
    setOpen(false);
    button.focus();
  };
  onMount(() => {
    // The production "GUI" tab is the choice's view switch.
    button
      .closest('[role="presentation"]')
      ?.querySelector('[data-testid="center-view-tab-activity"]')
      ?.setAttribute('data-gui-switch', '');
    // The story's style sets the page's level once…
    const level = VERBOSITY_FOR_STYLE[props.store.style()];
    if (props.level !== level) props.onChange(level);
  });
  // …and the page's level (Alt+V cycles it) moves the style.
  createEffect(
    on(
      () => props.level,
      level => {
        if (VERBOSITY_FOR_STYLE[props.store.style()] !== level)
          props.store.setStyle(STYLE_FOR_VERBOSITY[level]);
      },
      { defer: true },
    ),
  );
  return (
    <>
      <button
        ref={button}
        type="button"
        class="gsc-button"
        classList={{ 'gsc-shown': props.guiShown }}
        data-gui-style-button
        data-gui-style={props.store.style()}
        data-testid="activity-verbosity"
        data-level={props.level}
        aria-haspopup="menu"
        aria-expanded={open()}
        aria-label={`GUI style: ${info().label}`}
        aria-keyshortcuts="Alt+V"
        title={`GUI style: ${info().label} (${verbosityKeyLabel()} cycles)`}
        onClick={() => setOpen(value => !value)}
        onKeyDown={event => {
          if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
            event.preventDefault();
            setOpen(true);
          }
        }}
      >
        <span class="gsc-box" aria-hidden="true">
          {info().initial}
        </span>
      </button>
      <Show when={open()}>
        <PopupMenu
          anchor={button}
          onClose={() => setOpen(false)}
          label="GUI style"
          testId="gui-style-menu"
          align="left"
          above
          class="gsc-menu w-[27rem]"
        >
          <div class="flex items-center justify-between px-3 pb-1 pt-0.5 text-[11px] uppercase tracking-wide text-muted">
            <span>GUI style</span>
            <kbd class="font-mono normal-case">{verbosityKeyLabel()} cycles</kbd>
          </div>
          <For each={GUI_STYLE_IDS}>
            {id => {
              const style = GUI_STYLES[id];
              const checked = () => props.store.style() === id;
              return (
                <button
                  type="button"
                  role="menuitemradio"
                  aria-checked={checked()}
                  class="gsc-item flex w-full items-start gap-2.5 px-3 py-1.5 text-left text-primary hover:bg-surface-overlay focus:bg-surface-overlay focus:outline-none"
                  data-gui-style-item={id}
                  onClick={() => choose(id)}
                >
                  <span class="gsc-box gsc-item-box" aria-hidden="true">
                    {style.initial}
                  </span>
                  <span class="flex min-w-0 flex-1 flex-col gap-0.5">
                    <span class="flex items-baseline gap-1.5 whitespace-nowrap">
                      <span class="font-medium">{style.label}</span>
                      <Show when={style.qualifier}>
                        <span class="text-[11px] text-secondary">({style.qualifier})</span>
                      </Show>
                      <Show when={savedStyle() === id}>
                        <span class="ml-auto text-[11px] text-muted">your default</span>
                      </Show>
                    </span>
                    <span class="truncate text-[11px] text-secondary" title={style.description}>
                      {style.description}
                    </span>
                  </span>
                  <span class="gsc-check" aria-hidden="true">
                    {checked() ? '✓' : ''}
                  </span>
                </button>
              );
            }}
          </For>
          <div class="my-1 h-px bg-bdr-subtle" role="separator" />
          <button
            type="button"
            role="menuitem"
            aria-disabled={props.level === props.saved}
            class="flex w-full items-center gap-2.5 px-3 py-1.5 text-left hover:bg-surface-overlay focus:bg-surface-overlay focus:outline-none aria-disabled:text-muted"
            classList={{ 'text-primary': props.level !== props.saved }}
            title="Use this style for every session (ui.activity.verbosity)"
            onClick={() => {
              if (props.level === props.saved) return;
              props.onSave();
              setOpen(false);
              button.focus();
            }}
          >
            <span class="w-[18px] flex-none text-center" aria-hidden="true">
              {props.level === props.saved ? '✓' : ''}
            </span>
            {props.level === props.saved ? 'Saved as default' : 'Save as default'}
          </button>
        </PopupMenu>
      </Show>
    </>
  );
}

/** The trigger the page renders beside "GUI", over the story's style. */
export function guiStyleTrigger(store: GuiStyleStore): Component<VerbosityMenuButtonProps> {
  return props => <GuiStyleButton {...props} store={store} />;
}
