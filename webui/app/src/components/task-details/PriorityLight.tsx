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
 * Three upward chevrons, the lit ones showing the level, with a glow in the
 * level's tone, stacked inside a button as tall as the bar's other icon
 * buttons (28 px; operator, 2026-11-18: it was taller than the others). A menu button (the WAI-ARIA menu button pattern,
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

import { Present } from '../../lib/Present';
import { For, Show, createSignal, onCleanup, createUniqueId, type JSX } from 'solid-js';

import type { SessionPriority } from '@agent-harbor/rest-client';
import {
  PRIORITY_LIGHT_LEVELS,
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
  /** 24 px tall, as the breadcrumb's small icons (the copy-branch button); 28 px otherwise. */
  compact?: boolean;
}

const TONE_CLASS: Record<PriorityLightTone, string> = {
  urgent: 'text-red-300 drop-shadow-[0_0_4px_rgba(248,113,113,0.7)]',
  high: 'text-amber-300 drop-shadow-[0_0_4px_rgba(252,211,77,0.55)]',
  normal: 'text-cyan-300',
  low: 'text-muted',
};

/** One upward chevron; `lit` chevrons use the tone, the others are dim. */
function Chevron(props: { lit: boolean; class: string }): JSX.Element {
  return (
    <svg
      viewBox="0 0 12 8"
      class="-my-px h-[7px] w-3"
      classList={{ [props.class]: props.lit, 'text-muted/30': !props.lit }}
      fill="none"
      stroke="currentColor"
      stroke-width="2"
      stroke-linecap="round"
      stroke-linejoin="round"
      aria-hidden="true"
      data-chevron
      data-lit={props.lit ? 'true' : 'false'}
    >
      <path d="M1 7l5-5 5 5" />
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
        class={`flex ${props.compact ? 'h-6 w-6' : 'h-7 w-7'} flex-none flex-col items-center justify-center rounded-md transition-colors hover:bg-surface-hover focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400 disabled:cursor-not-allowed disabled:opacity-50`}
        aria-label={light().label}
        title={`${light().label} (click to change)`}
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
        {/* Drawn top to bottom, so the lit chevrons are the lower ones and read as a rising level. */}
        <For each={Array.from({ length: light().total }, (_, index) => index)}>
          {index => (
            <Chevron lit={light().total - index <= light().lit} class={TONE_CLASS[light().tone]} />
          )}
        </For>
      </button>

      <Show when={open()}>
        <div
          ref={menu}
          id={menuId}
          role="menu"
          aria-label="Priority"
          class="absolute left-0 top-full z-50 mt-1 w-40 rounded-lg border border-bdr-subtle bg-surface-page py-1 shadow-lg"
          data-testid="priority-light-menu"
          onKeyDown={onMenuKeyDown}
        >
          <For each={PRIORITY_LIGHT_LEVELS}>
            {entry => (
              <div
                role="menuitemradio"
                aria-checked={entry.level === light().level}
                tabindex="-1"
                class="flex cursor-pointer items-center justify-between gap-2 px-3 py-1.5 text-xs text-secondary hover:bg-surface-hover/50 hover:text-heading focus:bg-surface-hover focus:text-heading focus:outline-none"
                data-testid={`priority-light-option-${entry.level}`}
                onClick={() => void choose(entry.level)}
              >
                <span>
                  <span aria-hidden="true">{entry.level === light().level ? '✓ ' : '  '}</span>
                  {entry.name}
                </span>
                <kbd class="font-mono text-[10px] text-muted">{entry.key}</kbd>
              </div>
            )}
          </For>
          <Present when={error()}>
            {message => (
              <p class="px-3 py-1 text-[11px] text-red-300" role="alert">
                Could not change the priority: {message()}
              </p>
            )}
          </Present>
        </div>
      </Show>
    </div>
  );
}
