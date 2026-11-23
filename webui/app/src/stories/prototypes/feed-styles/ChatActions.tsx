/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The chat style's row actions (feed-styles.md FST-B-12, FEED-46/47): a
 * quiet hover / focus toolbar with "Open in RAW LLM" (`data-fd-raw-llm`)
 * and `⋯` (the row's context menu, also on right click), the menu itself
 * on the shared popup surface, and the prototype's toast standing in for
 * the jump to RAW LLM ("Would open exchange <id> in RAW LLM").
 */

import { For, Show, createSignal, onCleanup, onMount } from 'solid-js';
import { Portal } from 'solid-js/web';

import type { FeedItem } from './model';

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

export interface ChatActionsApi {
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

const Dots = () => (
  <svg width="14" height="14" viewBox="0 0 16 16" aria-hidden="true" fill="currentColor">
    <circle cx="3.5" cy="8" r="1.3" />
    <circle cx="8" cy="8" r="1.3" />
    <circle cx="12.5" cy="8" r="1.3" />
  </svg>
);

/** The hover / focus toolbar of a row (absolute; no layout of its own). */
export function RowActions(props: { item: FeedItem; api: ChatActionsApi; class?: string }) {
  const exchange = () => props.api.exchangeOf(props.item);
  return (
    <Show when={exchange()}>
      {id => (
        <span class={`cr-actions${props.class ? ` ${props.class}` : ''}`}>
          <button
            type="button"
            class="cr-action"
            data-fd-raw-llm={id()}
            aria-label={`Open in RAW LLM (exchange ${id()})`}
            title={`Open in RAW LLM${props.item.timeLabel ? ` · ${props.item.timeLabel}` : ''}`}
            onClick={event => {
              event.stopPropagation();
              props.api.openExchange(id());
            }}
          >
            <RawLlmIcon />
          </button>
          <button
            type="button"
            class="cr-action"
            data-fd-menu
            aria-haspopup="menu"
            aria-label="More actions"
            title="More actions"
            onClick={event => {
              event.stopPropagation();
              const r = (event.currentTarget as HTMLElement).getBoundingClientRect();
              props.api.openMenu(props.item, r.right, r.bottom + 4, event.currentTarget);
            }}
          >
            <Dots />
          </button>
        </span>
      )}
    </Show>
  );
}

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
            class="cr-menu"
            data-chat-menu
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
                  class="cr-menu-item"
                  data-fd-raw-llm-item={entry.rawLlm ? '' : undefined}
                  onClick={() => {
                    close();
                    entry.run();
                  }}
                >
                  <span class="cr-menu-icon">{entry.rawLlm ? <RawLlmIcon /> : null}</span>
                  <span class="min-w-0 flex-1 truncate">{entry.label}</span>
                  <Show when={entry.hint}>
                    <span class="cr-menu-hint">{entry.hint}</span>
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

/** The prototype's stand-in for the jump to RAW LLM: a short-lived toast (no console output). */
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
      <div class="cr-toast-host" role="status" aria-live="polite">
        <Show when={text()}>
          <div class="cr-toast" data-chat-toast>
            <span class="cr-toast-icon">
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
