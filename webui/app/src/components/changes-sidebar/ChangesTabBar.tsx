/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The changes sidebar's tab bar (right-sidebar.md RSB-1, RSB-3): one row,
 * `--spacing-sidebar-header` tall, so the filter box under it lines up with
 * the left sidebar's. Three forms, by the room the sidebar has:
 *
 * - wide (the bar is 560 px or more): the tabs with their full labels;
 * - narrower: the same tabs with their short labels ("Reqs", "Impl.");
 * - where even the short labels do not fit: a compact select, the current
 *   category's name, its count and a chevron, which opens a listbox of every
 *   category with its count (the operator, 2026-11-24: "I don't like how it
 *   becomes horizontally scrollable in the end. It can switch to a
 *   combo-box perhaps").
 *
 * The row never scrolls sideways. The tabs are a `tablist` with roving focus
 * (←/→, Home, End select a tab); the compact form is a button with
 * `aria-haspopup="listbox"` whose listbox marks the current category
 * (`aria-selected`), driven by ↑/↓, Home, End, Enter, Space and Escape.
 */

import { For, Show, createEffect, createSignal, onCleanup, onMount, type JSX } from 'solid-js';
import { Portal } from 'solid-js/web';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import {
  anchoredPopupPosition,
  anchoredPopupStyle,
  followAnchor,
  type AnchoredPopupPosition,
} from '@agent-harbor/webui-shared/lib/popup-position';

import type { SidebarTab, SidebarTabId } from './changes-vm';

/** The bar's width from which the tabs take their full labels (its `@[560px]` queries). */
export const TAB_FULL_LABELS_MIN_PX = 560;
/** Below this the filter box's placeholder takes its short noun too (RSB-6). */
export const TAB_BAR_NARROW_PX = 420;
/** The compact select's listbox width (POP-7's 256 px step). */
const LISTBOX_WIDTH_PX = 256;

export interface ChangesTabBarProps {
  tabs: readonly SidebarTab[];
  current: SidebarTabId;
  /** A category's count under its own filter (0: no badge). */
  count: (id: SidebarTabId) => number;
  onSelect: (id: SidebarTabId) => void;
  /** Called with whether the bar is narrower than {@link TAB_BAR_NARROW_PX}. */
  onNarrow?: (narrow: boolean) => void;
}

/** The tab element's id, for the tab panel's `aria-labelledby`. */
export const changesTabId = (id: SidebarTabId) => `changes-tab-${id}`;

function TabCount(props: { id: SidebarTabId; count: number }): JSX.Element {
  // The Requirements count is what waits on the operator: brand-tinted.
  return (
    <Show when={props.count > 0}>
      <span
        class={`rounded px-1 text-[11px] leading-4 font-medium tabular-nums ${
          props.id === 'areqs' ? 'bg-brand/15 text-brand' : 'bg-surface-hover text-secondary'
        }`}
      >
        {props.count}
      </span>
    </Show>
  );
}

export function ChangesTabBar(props: ChangesTabBarProps): JSX.Element {
  let bar: HTMLDivElement | undefined;
  let tabList: HTMLDivElement | undefined;
  // Whether even the short labels overflow the row: the compact select then
  // replaces the tabs. The tablist stays laid out (hidden) to be measured.
  const [compact, setCompact] = createSignal(false);
  const measure = () => {
    if (!bar || !tabList) return;
    props.onNarrow?.(bar.clientWidth < TAB_BAR_NARROW_PX);
    setCompact(tabList.scrollWidth > tabList.clientWidth + 0.5);
  };
  onMount(() => {
    measure();
    if (!bar || !tabList || typeof ResizeObserver === 'undefined') return;
    // The bar and each tab: a count that appears or a web font that loads
    // changes the row's width too.
    const observer = new ResizeObserver(measure);
    observer.observe(bar);
    for (const tab of Array.from(tabList.children)) observer.observe(tab);
    void document.fonts?.ready.then(measure);
    onCleanup(() => observer.disconnect());
  });

  const tabRefs: Partial<Record<SidebarTabId, HTMLButtonElement>> = {};
  const select = (id: SidebarTabId, focus: boolean) => {
    props.onSelect(id);
    if (focus) tabRefs[id]?.focus();
  };
  const onTabKey = (e: KeyboardEvent) => {
    const ids = props.tabs.map(tab => tab.id);
    const at = ids.indexOf(props.current);
    let next: number | undefined;
    if (e.key === 'ArrowRight') next = (at + 1) % ids.length;
    else if (e.key === 'ArrowLeft') next = (at - 1 + ids.length) % ids.length;
    else if (e.key === 'Home') next = 0;
    else if (e.key === 'End') next = ids.length - 1;
    if (next === undefined) return;
    e.preventDefault();
    select(ids[next]!, true);
  };

  return (
    <div
      ref={bar}
      class="@container relative flex h-sidebar-header flex-none items-end border-b border-bdr px-inset-panel"
      data-testid="changes-tab-bar"
      data-form={compact() ? 'compact' : 'tabs'}
    >
      {/* The tabs; hidden (but laid out, to measure) in the compact form.
          Tabs are as wide as their labels, not stretched across a wide
          sidebar. */}
      <div
        ref={tabList}
        role="tablist"
        aria-label={format(t({ ctx: 'changes sidebar tabs' })`Changes`)}
        aria-hidden={compact() ? 'true' : undefined}
        inert={compact() || undefined}
        class={`-mb-px flex w-full min-w-0 flex-nowrap gap-x-0.5 overflow-hidden @[560px]:gap-x-1 ${
          compact() ? 'pointer-events-none invisible absolute inset-x-inset-panel bottom-0' : ''
        }`}
        onKeyDown={onTabKey}
      >
        <For each={props.tabs}>
          {tab => (
            <button
              ref={el => (tabRefs[tab.id] = el)}
              type="button"
              role="tab"
              id={changesTabId(tab.id)}
              aria-selected={props.current === tab.id}
              tabIndex={props.current === tab.id ? 0 : -1}
              aria-label={tab.label}
              title={tab.label}
              data-testid={`changes-tab-${tab.id}`}
              class="tab px-1.5 @[560px]:px-2"
              onClick={() => select(tab.id, false)}
            >
              <Show when={tab.short !== tab.label} fallback={tab.label}>
                <span class="hidden @[560px]:inline">{tab.label}</span>
                <span class="@[560px]:hidden">{tab.short}</span>
              </Show>
              <TabCount id={tab.id} count={props.count(tab.id)} />
            </button>
          )}
        </For>
      </div>
      <Show when={compact()}>
        <TabSelect {...props} />
      </Show>
    </div>
  );
}

/** The compact form: the current category as a select that opens a listbox. */
function TabSelect(props: ChangesTabBarProps): JSX.Element {
  let button: HTMLButtonElement | undefined;
  let list: HTMLDivElement | undefined;
  const [open, setOpen] = createSignal(false);
  const [highlighted, setHighlighted] = createSignal(0);
  const [position, setPosition] = createSignal<AnchoredPopupPosition>();
  const currentTab = () => props.tabs.find(tab => tab.id === props.current) ?? props.tabs[0]!;
  const place = (height?: number) => {
    if (!button) return;
    setPosition(
      anchoredPopupPosition(button, LISTBOX_WIDTH_PX, {
        side: 'below',
        ...(height === undefined ? {} : { height }),
      }),
    );
  };
  const show = (at?: number) => {
    place();
    setHighlighted(at ?? Math.max(0, props.tabs.indexOf(currentTab())));
    setOpen(true);
  };
  const close = (refocus: boolean) => {
    setOpen(false);
    if (refocus) button?.focus();
  };
  const choose = (index: number) => {
    const tab = props.tabs[index];
    if (tab) props.onSelect(tab.id);
    close(true);
  };
  createEffect(() => {
    if (!open()) return;
    onCleanup(
      followAnchor(
        () => button,
        place,
        () => list,
      ),
    );
    // The listbox takes the focus; its active option is aria-activedescendant.
    queueMicrotask(() => list?.focus());
    const onPointer = (e: PointerEvent) => {
      const target = e.target as Node;
      if (!list?.contains(target) && !button?.contains(target)) close(false);
    };
    document.addEventListener('pointerdown', onPointer);
    onCleanup(() => document.removeEventListener('pointerdown', onPointer));
  });
  const onButtonKey = (e: KeyboardEvent) => {
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      show();
    }
  };
  const onListKey = (e: KeyboardEvent) => {
    const last = props.tabs.length - 1;
    switch (e.key) {
      case 'ArrowDown':
        setHighlighted(i => Math.min(last, i + 1));
        break;
      case 'ArrowUp':
        setHighlighted(i => Math.max(0, i - 1));
        break;
      case 'Home':
        setHighlighted(0);
        break;
      case 'End':
        setHighlighted(last);
        break;
      case 'Enter':
      case ' ':
        choose(highlighted());
        break;
      case 'Escape':
        close(true);
        break;
      case 'Tab':
        close(false);
        return;
      default:
        return;
    }
    // Consumed here, so a page-level Escape (a sidebar overlay's close) does
    // not also act on the same press.
    e.preventDefault();
    e.stopPropagation();
  };
  const optionId = (id: SidebarTabId) => `changes-tab-option-${id}`;
  return (
    <>
      <button
        ref={button}
        type="button"
        class="flex h-7 min-w-0 max-w-full items-center self-center gap-1.5 rounded-md border border-bdr-interactive bg-surface-inset px-2 text-xs font-medium text-heading hover:bg-surface-hover focus-ring"
        aria-haspopup="listbox"
        aria-expanded={open()}
        aria-label={(() => {
          const category = currentTab().label;
          return format(
            t({ comment: 'category: a changes tab label' })`Changes category: ${category}`,
          );
        })()}
        title={currentTab().label}
        data-testid="changes-tab-select"
        onClick={() => (open() ? close(false) : show())}
        onKeyDown={onButtonKey}
      >
        <span class="truncate">{currentTab().label}</span>
        <TabCount id={currentTab().id} count={props.count(currentTab().id)} />
        <svg
          class="h-3 w-3 flex-none text-secondary"
          fill="none"
          stroke="currentColor"
          viewBox="0 0 24 24"
          aria-hidden="true"
        >
          <path
            stroke-linecap="round"
            stroke-linejoin="round"
            stroke-width="2.5"
            d="M19 9l-7 7-7-7"
          />
        </svg>
      </button>
      <Show when={open()}>
        <Portal>
          <div
            ref={list}
            role="listbox"
            // Focusable (it takes the focus on open): a scrolling region must be.
            tabIndex={0}
            aria-label={format(t`Changes categories`)}
            aria-activedescendant={optionId(props.tabs[highlighted()]?.id ?? props.current)}
            class="popup-surface popup-list popup-scroll fixed z-50 outline-none"
            style={(() => {
              const p = position();
              return p ? anchoredPopupStyle(p) : undefined;
            })()}
            data-testid="changes-tab-listbox"
            onKeyDown={onListKey}
          >
            <For each={props.tabs}>
              {(tab, i) => (
                <div
                  id={optionId(tab.id)}
                  role="option"
                  aria-selected={props.current === tab.id}
                  class="popup-item cursor-pointer justify-between"
                  data-highlighted={highlighted() === i() ? '' : undefined}
                  data-testid={`changes-tab-option-${tab.id}`}
                  onPointerMove={() => setHighlighted(i())}
                  onClick={() => choose(i())}
                >
                  <span class="flex items-center gap-1.5">
                    <span class="w-3 text-brand" aria-hidden="true">
                      {props.current === tab.id ? '✓' : ''}
                    </span>
                    {tab.label}
                  </span>
                  <TabCount id={tab.id} count={props.count(tab.id)} />
                </div>
              )}
            </For>
          </div>
        </Portal>
      </Show>
    </>
  );
}
