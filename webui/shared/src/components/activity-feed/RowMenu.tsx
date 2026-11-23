/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The feed style's row actions (activity-feed-gui.md FST-B-12, FST-B-27,
 * FEED-47): no hover toolbar — the row's context menu (right click, or the
 * context-menu key / Shift+F10 on a focused entry) on the shared popup
 * surface offers "Open in LLM" (`data-af-raw-llm` on that item), and
 * the prototype's toast stands in for the jump to LLM ("Would open
 * exchange <id> in LLM").
 */

import { For, Show, createSignal, onCleanup, onMount } from 'solid-js';
import { Portal } from 'solid-js/web';

import type { FeedItem } from '../../lib/activity-feed/feed-items.js';

export interface MenuItem {
  label: string;
  hint?: string;
  run: () => void;
  rawLlm?: boolean;
}

export interface RowMenuState {
  x: number;
  y: number;
  items: MenuItem[];
  /** Focus returns here on close. */
  returnTo?: HTMLElement | null;
}

export interface RowActionsApi {
  /** The exchange an entry came from, or undefined (not from an LLM exchange). */
  exchangeOf(item: FeedItem): string | undefined;
  openExchange(id: string): void;
  /** The context menu of a row at a point (client coordinates). */
  openMenu(item: FeedItem, x: number, y: number, returnTo?: HTMLElement | null): void;
}

export const RawLlmIcon = () => (
  <svg
    width="14"
    height="14"
    viewBox="0 0 16 16"
    fill="none"
    stroke="currentColor"
    aria-hidden="true"
  >
    <path
      d="M6.5 3.5h-3v9h9v-3"
      stroke-width="1.4"
      stroke-linecap="round"
      stroke-linejoin="round"
    />
    <path
      d="M9 2.5h4.5V7M13.5 2.5 7.5 8.5"
      stroke-width="1.4"
      stroke-linecap="round"
      stroke-linejoin="round"
    />
  </svg>
);

/** The row context menu (one at a time), on the popup surface. */
export function RowMenu(props: { state: RowMenuState | undefined; onClose: () => void }) {
  let menu: HTMLDivElement | undefined;
  const close = (restore = true) => {
    const back = props.state?.returnTo;
    props.onClose();
    if (restore) back?.focus();
  };
  const onDocPointer = (event: PointerEvent) => {
    if (props.state && menu && !menu.contains(event.target as Node)) close(false);
  };
  onMount(() => document.addEventListener('pointerdown', onDocPointer, true));
  onCleanup(() => document.removeEventListener('pointerdown', onDocPointer, true));
  const focusItem = (delta: number) => {
    const items = [...(menu?.querySelectorAll<HTMLElement>('[role=menuitem]') ?? [])];
    const i = items.indexOf(document.activeElement as HTMLElement);
    items[(i + delta + items.length) % items.length]?.focus();
  };
  return (
    <Show when={props.state}>
      {state => (
        <Portal>
          <div
            ref={el => {
              menu = el;
              queueMicrotask(() => el.querySelector<HTMLElement>('[role=menuitem]')?.focus());
            }}
            role="menu"
            class="af-menu"
            data-af-menu
            style={{
              left: `${Math.max(8, Math.min(state().x - 220, window.innerWidth - 228))}px`,
              top: `${Math.min(state().y, window.innerHeight - 16 - state().items.length * 32)}px`,
            }}
            onKeyDown={event => {
              if (event.key === 'Escape') {
                event.preventDefault();
                close();
              } else if (event.key === 'ArrowDown') {
                event.preventDefault();
                focusItem(1);
              } else if (event.key === 'ArrowUp') {
                event.preventDefault();
                focusItem(-1);
              } else if (event.key === 'Tab') close(false);
            }}
          >
            <For each={state().items}>
              {entry => (
                <button
                  type="button"
                  role="menuitem"
                  class="af-menu-item"
                  data-af-raw-llm={entry.rawLlm ? (entry.hint ?? '') : undefined}
                  onClick={() => {
                    close();
                    entry.run();
                  }}
                >
                  <span class="af-menu-icon">{entry.rawLlm ? <RawLlmIcon /> : null}</span>
                  <span class="min-w-0 flex-1 truncate">{entry.label}</span>
                  <Show when={entry.hint}>
                    <span class="af-menu-hint">{entry.hint}</span>
                  </Show>
                </button>
              )}
            </For>
          </div>
        </Portal>
      )}
    </Show>
  );
}

/** The prototype's stand-in for the jump to LLM: a short-lived toast (no console output). */
export function createToast() {
  const [text, setText] = createSignal('');
  let timer: ReturnType<typeof setTimeout> | undefined;
  const show = (message: string) => {
    setText(message);
    if (timer) clearTimeout(timer);
    timer = setTimeout(() => setText(''), 3200);
  };
  onCleanup(() => timer && clearTimeout(timer));
  const Toast = () => (
    <Portal>
      <div class="af-toast-host" role="status" aria-live="polite">
        <Show when={text()}>
          <div class="af-toast" data-af-toast>
            <span class="af-toast-icon">
              <RawLlmIcon />
            </span>
            {text()}
          </div>
        </Show>
      </div>
    </Portal>
  );
  return { show, Toast };
}
