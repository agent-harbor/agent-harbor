/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The `[[E] GUI]` control (activity-feed-gui.md FST-B-25, FST-B-43): the
 * view switch's GUI choice reads, in front of "GUI" (which switches views), a
 * nested, smaller frameless box on a slightly different background
 * (`[data-gui-style-button]`) holding the GUI style's initial: E Executive,
 * C Compact, D Detailed, F Full. The box opens the style popup on the shared
 * popup surface: the styles as radio items, a separator, Save as default,
 * `Alt+V`.
 *
 * The page's verbosity is the control's state: a style is a level
 * (Executive 0 … Full 3, gui-style.ts), `Alt+V` cycles it, and Save as
 * default saves it (`ui.activity.verbosity`).
 */

import { createSignal, For, onMount, Show } from 'solid-js';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import { PopupMenu } from '../llm-traffic/TrafficToolbar';
import { verbosityKeyLabel, type VerbosityMenuButtonProps } from './VerbosityControl';
import {
  GUI_STYLE_IDS,
  GUI_STYLES,
  STYLE_FOR_VERBOSITY,
  VERBOSITY_FOR_STYLE,
  type GuiStyle,
} from '@agent-harbor/webui-shared/lib/activity-feed/gui-style';

/** The GUI style control beside "GUI" in the centre view switch. */
export function GuiStyleMenuButton(props: VerbosityMenuButtonProps) {
  let button!: HTMLButtonElement;
  const [open, setOpen] = createSignal(false);
  const style = (): GuiStyle => STYLE_FOR_VERBOSITY[props.level];
  const info = () => GUI_STYLES[style()];
  const savedStyle = () => STYLE_FOR_VERBOSITY[props.saved];
  const buttonLabel = () => {
    const name = info().label;
    return format(
      t({
        comment: 'Name of the GUI style control; name is the current style, e.g. Executive',
      })`GUI style: ${name}`,
    );
  };
  const buttonTitle = () => {
    const name = info().label;
    const key = verbosityKeyLabel();
    return format(
      t({
        comment:
          'Tooltip of the GUI style control; name is the current style, key the shortcut (Alt+V)',
      })`GUI style: ${name} (${key} cycles)`,
    );
  };
  const choose = (next: GuiStyle) => {
    props.onChange(VERBOSITY_FOR_STYLE[next]);
    if (!props.guiShown) props.onShowGui();
    setOpen(false);
    button.focus();
  };
  onMount(() => {
    // The "GUI" tab beside it is the choice's view switch (in any session
    // view switch: the centre column's or a question's embedded view's).
    button
      .closest('[role="presentation"]')
      ?.querySelector('[role="tab"]')
      ?.setAttribute('data-gui-switch', '');
  });
  return (
    <>
      <button
        ref={button}
        type="button"
        class="gsc-button"
        classList={{ 'gsc-shown': props.guiShown }}
        data-gui-style-button
        data-gui-style={style()}
        data-testid="activity-verbosity"
        data-level={props.level}
        aria-haspopup="menu"
        aria-expanded={open()}
        aria-label={buttonLabel()}
        aria-keyshortcuts="Alt+V"
        title={buttonTitle()}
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
          label={format(t`GUI style`)}
          testId="gui-style-menu"
          align="left"
          above
          class="gsc-menu w-[27rem]"
        >
          <div class="flex items-center justify-between px-3 pb-1 pt-0.5 text-[11px] uppercase tracking-wide text-muted">
            <span>{format(t`GUI style`)}</span>
            <span class="flex items-center gap-1 normal-case tracking-normal">
              <kbd class="kbd">{verbosityKeyLabel()}</kbd>{' '}
              {format(
                t({
                  comment:
                    'Follows the shortcut key (Alt+V) shown before it: the key cycles the styles',
                })`cycles`,
              )}
            </span>
          </div>
          <For each={GUI_STYLE_IDS}>
            {id => {
              const entry = GUI_STYLES[id];
              const checked = () => style() === id;
              return (
                <button
                  type="button"
                  role="menuitemradio"
                  aria-checked={checked()}
                  class="gsc-item flex w-full items-start gap-2.5 px-3 py-1.5 text-start text-primary hover:bg-surface-overlay focus:bg-surface-overlay focus:outline-none"
                  data-gui-style-item={id}
                  onClick={() => choose(id)}
                >
                  <span class="gsc-box gsc-item-box" aria-hidden="true">
                    {entry.initial}
                  </span>
                  <span class="flex min-w-0 flex-1 flex-col gap-0.5">
                    <span class="flex items-baseline gap-1.5 whitespace-nowrap">
                      <span class="font-medium">{entry.label}</span>
                      <Show when={entry.qualifier}>
                        <span class="text-[11px] text-secondary">({entry.qualifier})</span>
                      </Show>
                      <Show when={savedStyle() === id}>
                        <span class="ms-auto text-[11px] text-muted">
                          {format(t`your default`)}
                        </span>
                      </Show>
                    </span>
                    <span class="truncate text-[11px] text-secondary" title={entry.description}>
                      {entry.description}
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
            class="flex w-full items-center gap-2.5 px-3 py-1.5 text-start hover:bg-surface-overlay focus:bg-surface-overlay focus:outline-none aria-disabled:text-muted"
            classList={{ 'text-primary': props.level !== props.saved }}
            title={format(t`Use this style for every session (ui.activity.verbosity)`)}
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
            {props.level === props.saved ? format(t`Saved as default`) : format(t`Save as default`)}
          </button>
        </PopupMenu>
      </Show>
    </>
  );
}
