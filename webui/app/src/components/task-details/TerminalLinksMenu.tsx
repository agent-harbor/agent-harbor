/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The terminal's link menu (specs/WebUI-Terminal-Links.md, TLINK-AREQ3 and
 * TLINK-AREQ5): the keyboard list of the links on the visible screen, and the
 * choice among the files a path matches.
 *
 * A WAI-ARIA menu (https://www.w3.org/WAI/ARIA/apg/patterns/menu/): it takes
 * focus on its first item when it opens, arrow keys, Home and End move, Enter
 * or a click chooses, and Escape or a click outside closes it. Closing hands
 * focus back through `onClose`, so the panel can return it to the terminal.
 */

import { For, Show, onCleanup, onMount, type JSX } from 'solid-js';

import { format, t } from '@agent-harbor/webui-shared/l10n';

export interface TerminalLinksMenuItem {
  /** The text the link covers in the terminal. */
  label: string;
  /** What choosing it does (`describeTerminalLink`). */
  description: string;
  choose: () => void;
}

export interface TerminalLinksMenuProps {
  title: string;
  items: TerminalLinksMenuItem[];
  /** Where to open, relative to the panel; the top-right corner when absent. */
  anchor?: { x: number; y: number } | undefined;
  /** Shown when there are no items. */
  emptyText?: string;
  onClose: () => void;
}

export function TerminalLinksMenu(props: TerminalLinksMenuProps): JSX.Element {
  let menu: HTMLDivElement | undefined;
  const buttons = () =>
    Array.from(menu?.querySelectorAll<HTMLButtonElement>('[role="menuitem"]') ?? []);

  const move = (delta: number | 'first' | 'last') => {
    const items = buttons();
    if (items.length === 0) return;
    const current = items.indexOf(document.activeElement as HTMLButtonElement);
    const next =
      delta === 'first'
        ? 0
        : delta === 'last'
          ? items.length - 1
          : (current + delta + items.length) % items.length;
    items[next]?.focus();
  };

  const onKeyDown = (event: KeyboardEvent) => {
    const handled = (() => {
      switch (event.key) {
        case 'ArrowDown':
          move(1);
          return true;
        case 'ArrowUp':
          move(-1);
          return true;
        case 'Home':
          move('first');
          return true;
        case 'End':
          move('last');
          return true;
        case 'Escape':
          props.onClose();
          return true;
        case 'Tab':
          // A menu is left with Escape or a choice, not tabbed through.
          return true;
        default:
          return false;
      }
    })();
    if (handled) {
      event.preventDefault();
      // Keys meant for the menu never reach the page (Escape would leave it).
      event.stopPropagation();
    }
  };

  onMount(() => {
    move('first');
    if (buttons().length === 0) menu?.focus();
    const onPointerDown = (event: PointerEvent) => {
      if (menu && !menu.contains(event.target as Node)) props.onClose();
    };
    document.addEventListener('pointerdown', onPointerDown, true);
    onCleanup(() => document.removeEventListener('pointerdown', onPointerDown, true));
  });

  return (
    <div
      ref={menu}
      role="menu"
      tabindex="-1"
      aria-label={props.title}
      data-testid="terminal-links-menu"
      onKeyDown={onKeyDown}
      class={`
        absolute z-50 max-h-80 min-w-[16rem] max-w-[min(32rem,calc(100vw-1rem))] overflow-y-auto popup-surface
      `}
      style={
        props.anchor
          ? { left: `${props.anchor.x}px`, top: `${props.anchor.y}px` }
          : { right: '0.5rem', top: '0.5rem' }
      }
    >
      <div class="popup-section-label border-b border-bdr-subtle pb-1.5">{props.title}</div>
      <Show
        when={props.items.length > 0}
        fallback={
          <div class="popup-item-meta px-3 py-1.5">
            {props.emptyText ?? format(t`Nothing here`)}
          </div>
        }
      >
        <For each={props.items}>
          {item => (
            <button
              type="button"
              role="menuitem"
              data-testid="terminal-links-menu-item"
              title={item.description}
              class="popup-item flex-col items-start gap-0"
              onClick={event => {
                event.preventDefault();
                event.stopPropagation();
                props.onClose();
                item.choose();
              }}
            >
              <span class="block w-full truncate font-mono text-xs text-heading" dir="ltr">
                {item.label}
              </span>
              <span class="popup-item-meta block w-full truncate">{item.description}</span>
            </button>
          )}
        </For>
      </Show>
    </div>
  );
}

export default TerminalLinksMenu;
