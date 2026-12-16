/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The priority light of the task details top bar (specs/WebUI-Task-Details-
 * Page.md, TDP-AREQ5). The operator, 2026-11-05: "The priority can be
 * visualized as some kind of light indicator (with multiple upward pointing
 * chevrons) to indicate the priority. Clicking on it brings a menu to set the
 * priority. This can be just in front of the task name in the top bar."
 *
 * Three chevrons in a row (horizontal since 2026-11-19), the lit ones showing
 * the level, between the progress ring and the task's title, drawn as the other
 * crumb icons are (monochrome, 14 px, the same hover and focus ring), with a
 * small dot in the level's colour as its only accent. A menu button (the WAI-ARIA menu button pattern,
 * https://www.w3.org/WAI/ARIA/apg/patterns/menu-button/): the button has
 * `aria-haspopup="menu"` and `aria-expanded`; the menu is a `menu` of
 * `menuitemradio` entries with the current level checked. ArrowUp/ArrowDown
 * move, Home/End jump, Enter or Space choose, Escape closes and returns focus
 * to the button, and focus leaving the menu or a press outside closes it.
 *
 * The component only draws and reports: `onChange` is async and may throw, in
 * which case the old level stays and the message is shown. Where the change
 * goes (the inbox context in the app) is the caller's.
 */

import { barIconButtonClass } from '@agent-harbor/webui-shared/components/task-details/bar-icon-button';
import { Present } from '@agent-harbor/webui-shared/components/common/Present';
import { For, Show, createSignal, onCleanup, createUniqueId, type JSX } from 'solid-js';

import type { SessionPriority } from '@agent-harbor/rest-client';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import {
  PRIORITY_LIGHT_LEVELS,
  priorityLevelName,
  priorityLight,
  type PriorityLightTone,
} from '../../viewmodel/priority-light-vm';

export interface PriorityLightProps {
  /** The session's level; none means `normal`. */
  priority: SessionPriority | undefined;
  /** Sets the level; resolves with the level the server confirmed. */
  onChange: (level: SessionPriority) => Promise<SessionPriority>;
  /** Disables the control, e.g. while a session is not known yet. */
  disabled?: boolean;
  /** 24 px tall, as the breadcrumb's small icons (share, open in IDE); 28 px otherwise. */
  compact?: boolean;
}

/**
 * The level's small colour accent: a dot at the glyph's corner. The glyph
 * itself is monochrome, like the other crumb icons (operator, 2026-11-18:
 * "The priority button still looks too different from the others").
 */
const ACCENT_CLASS: Record<PriorityLightTone, string> = {
  urgent: 'fill-status-error',
  high: 'fill-status-waiting',
  normal: 'fill-brand',
  low: 'fill-transparent',
};

/**
 * Three chevrons side by side, pointing right (the operator, 2026-11-19: "make
 * it horizontal instead of vertical … the individual chevrons would be a bit
 * bolder"), in the crumb icons' 14 px box with a 2.75 stroke; the lit ones
 * (from the left) in the icon's colour, the others faint, so the level reads
 * left to right as it rises.
 */
function PriorityGlyph(props: {
  lit: number;
  total: number;
  tone: PriorityLightTone;
}): JSX.Element {
  const columns = () => Array.from({ length: props.total }, (_, index) => index);
  const x = (index: number) => 3.5 + index * 6.5;
  return (
    <svg class="h-3.5 w-3.5" viewBox="0 0 24 24" fill="none" aria-hidden="true">
      <For each={columns()}>
        {index => (
          <path
            d={`M${x(index)} 8.5l4.5 5-4.5 5`}
            stroke="currentColor"
            stroke-width="2.75"
            stroke-linecap="round"
            stroke-linejoin="round"
            stroke-opacity={index < props.lit ? 1 : 0.3}
            data-chevron
            data-lit={index < props.lit ? 'true' : 'false'}
          />
        )}
      </For>
      <circle cx="20.5" cy="3.5" r="3" class={ACCENT_CLASS[props.tone]} data-accent={props.tone} />
    </svg>
  );
}

export function PriorityLight(props: PriorityLightProps): JSX.Element {
  const [open, setOpen] = createSignal(false);
  const [error, setError] = createSignal<string | null>(null);
  const [pending, setPending] = createSignal(false);
  const menuId = `priority-menu-${createUniqueId()}`;
  let root: HTMLDivElement | undefined;
  let button: HTMLButtonElement | undefined;
  let menu: HTMLDivElement | undefined;

  const light = () => priorityLight(props.priority);
  const buttonTitle = () => {
    const label = light().label;
    return format(
      t({
        comment: 'Tooltip of the priority light; label is its whole label, as in "Priority: high"',
      })`${label} (click to change)`,
    );
  };
  const changeError = (message: string) =>
    format(
      t({
        comment: "A failed priority change; message is the server's reason",
      })`Could not change the priority: ${message}`,
    );
  const items = (): HTMLElement[] =>
    menu ? Array.from(menu.querySelectorAll<HTMLElement>('[role="menuitemradio"]')) : [];

  const onDocumentPointerDown = (event: PointerEvent) => {
    if (root && event.target instanceof Node && !root.contains(event.target)) close();
  };

  const openMenu = () => {
    if (open() || props.disabled) return;
    setError(null);
    setOpen(true);
    document.addEventListener('pointerdown', onDocumentPointerDown);
    // The menu renders synchronously; focus the checked entry.
    const all = items();
    (all.find(item => item.getAttribute('aria-checked') === 'true') ?? all[0])?.focus();
  };

  const close = (options: { focusButton?: boolean } = {}) => {
    if (open()) {
      setOpen(false);
      document.removeEventListener('pointerdown', onDocumentPointerDown);
    }
    if (options.focusButton) button?.focus();
  };

  onCleanup(() => document.removeEventListener('pointerdown', onDocumentPointerDown));

  const focusItem = (index: number) => {
    const all = items();
    if (all.length === 0) return;
    all[((index % all.length) + all.length) % all.length]!.focus();
  };

  const choose = async (level: SessionPriority) => {
    if (level === light().level || pending()) {
      close({ focusButton: true });
      return;
    }
    setPending(true);
    setError(null);
    try {
      await props.onChange(level);
      close({ focusButton: true });
    } catch (cause) {
      // The old level stays; the menu stays open so the viewer can retry.
      setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setPending(false);
    }
  };

  const onMenuKeyDown = (event: KeyboardEvent) => {
    const all = items();
    const current = all.indexOf(document.activeElement as HTMLElement);
    switch (event.key) {
      case 'ArrowDown':
        event.preventDefault();
        focusItem(current + 1);
        break;
      case 'ArrowUp':
        event.preventDefault();
        focusItem(current < 0 ? -1 : current - 1);
        break;
      case 'Home':
        event.preventDefault();
        focusItem(0);
        break;
      case 'End':
        event.preventDefault();
        focusItem(-1);
        break;
      case 'Escape':
        event.preventDefault();
        close({ focusButton: true });
        break;
      case 'Enter':
      case ' ': {
        event.preventDefault();
        const level = PRIORITY_LIGHT_LEVELS[current]?.level;
        if (level) void choose(level);
        break;
      }
    }
  };

  const onFocusOut = (event: FocusEvent) => {
    const next = event.relatedTarget;
    if (next instanceof Node && root?.contains(next)) return;
    if (next === null) return;
    close();
  };

  return (
    <div class="relative flex-none" ref={root} onFocusOut={onFocusOut}>
      <button
        ref={button}
        type="button"
        // The bar's trigger look: its pressed fill while the menu is open (POP-13).
        class={`${barIconButtonClass({ size: props.compact ? 'sm' : 'md', on: open() })} disabled:opacity-50`}
        aria-label={light().label}
        title={buttonTitle()}
        aria-haspopup="menu"
        aria-expanded={open()}
        aria-controls={menuId}
        disabled={props.disabled}
        data-testid="priority-light"
        data-tone={light().tone}
        data-priority={light().level}
        onClick={() => (open() ? close() : openMenu())}
        onKeyDown={event => {
          if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
            event.preventDefault();
            openMenu();
          }
        }}
      >
        <PriorityGlyph lit={light().lit} total={light().total} tone={light().tone} />
      </button>

      <Show when={open()}>
        <div
          ref={menu}
          id={menuId}
          role="menu"
          aria-label={format(t`Priority`)}
          class="popup-surface popup-list absolute start-0 top-full z-50 mt-1 w-40"
          data-testid="priority-light-menu"
          onKeyDown={onMenuKeyDown}
        >
          <For each={PRIORITY_LIGHT_LEVELS}>
            {entry => (
              <div
                role="menuitemradio"
                aria-checked={entry.level === light().level}
                tabindex="-1"
                class="popup-item cursor-pointer justify-between focus:outline-none"
                data-testid={`priority-light-option-${entry.level}`}
                onClick={() => void choose(entry.level)}
              >
                <span class="flex items-center gap-1.5">
                  <span class="w-3 text-brand" aria-hidden="true">
                    {entry.level === light().level ? '✓' : ''}
                  </span>
                  {priorityLevelName(entry.level)}
                </span>
                <kbd class="kbd">{entry.key}</kbd>
              </div>
            )}
          </For>
          <Present when={error()}>
            {message => (
              <p class="popup-item-meta px-2.5 py-1 text-status-error" role="alert">
                {changeError(message())}
              </p>
            )}
          </Present>
        </div>
      </Show>
    </div>
  );
}
