/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The RAW LLM view's toolbar (specs/LLM-Traffic-Visualizer.md LTV-AREQ3,
 * LTV-AREQ8): one filter box in the sidebars' filter language, the two quick
 * chips (`!error`, `kind:other`) that toggle terms of the same query, the
 * live indicator with its Follow toggle, and an overflow menu on the shared
 * popup surface (export, columns, time format).
 */

import { createSignal, For, onCleanup, onMount, Show, type JSX } from 'solid-js';

import type { FilterCompletionLanguage } from '@agent-harbor/webui-shared/lib/history-completion';
import { emptyHistoryFacets } from '@agent-harbor/webui-shared/lib/history-completion';

import { HistorySearch } from '../task-details/HistorySearch';
import {
  hasTerm,
  TRAFFIC_COLUMNS,
  toggleTerm,
  type TrafficColumn,
} from '~/viewmodel/llm-traffic-table';

export const QUICK_CHIPS = [
  { term: '!error', label: 'errors', title: 'Only failed calls (e)' },
  { term: 'kind:other', label: 'non-inference', title: 'Include non-inference traffic (a)' },
] as const;

/** A menu on the shared popup surface, closed by a click outside or Esc. */
export function PopupMenu(props: {
  anchor: HTMLElement;
  onClose: () => void;
  children: JSX.Element;
  label: string;
  testId?: string;
  align?: 'left' | 'right';
  /** At a point (a context menu) instead of under the anchor. */
  at?: { x: number; y: number } | undefined;
  /** Opens upwards (an anchor near the bottom of the window). */
  above?: boolean;
  /** The surface's extra classes (width). */
  class?: string;
}): JSX.Element {
  let menu: HTMLDivElement | undefined;
  const box = props.anchor.getBoundingClientRect();
  onMount(() => {
    const away = (event: Event) => {
      if (
        menu &&
        !menu.contains(event.target as Node) &&
        !props.anchor.contains(event.target as Node)
      )
        props.onClose();
    };
    const key = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.stopPropagation();
        props.onClose();
        props.anchor.focus();
      }
    };
    document.addEventListener('pointerdown', away, true);
    document.addEventListener('keydown', key, true);
    // A menu at a point stays inside the window.
    if (props.at && menu) {
      const r = menu.getBoundingClientRect();
      if (r.right > window.innerWidth - 4)
        menu.style.left = `${Math.max(4, window.innerWidth - r.width - 4)}px`;
      if (r.bottom > window.innerHeight - 4)
        menu.style.top = `${Math.max(4, props.at.y - r.height)}px`;
    }
    // A radio menu opens on its current choice.
    (
      menu?.querySelector<HTMLElement>('[role="menuitemradio"][aria-checked="true"]') ??
      menu?.querySelector<HTMLElement>('[role^="menuitem"]')
    )?.focus();
    onCleanup(() => {
      document.removeEventListener('pointerdown', away, true);
      document.removeEventListener('keydown', key, true);
    });
  });
  const style = (): JSX.CSSProperties => {
    if (props.at) return { left: `${props.at.x}px`, top: `${props.at.y}px` };
    const vertical = props.above
      ? { bottom: `${Math.max(4, window.innerHeight - box.top + 4)}px` }
      : { top: `${box.bottom + 4}px` };
    return props.align === 'left'
      ? { left: `${box.left}px`, ...vertical }
      : { right: `${Math.max(4, window.innerWidth - box.right)}px`, ...vertical };
  };
  return (
    <div
      ref={menu}
      role="menu"
      aria-label={props.label}
      class={`popup-surface fixed z-50 min-w-[13rem] rounded-md border border-bdr-subtle py-1 text-xs shadow-lg ${props.class ?? ''}`}
      style={style()}
      data-testid={props.testId}
      onKeyDown={event => {
        const items = [...(menu?.querySelectorAll<HTMLElement>('[role^="menuitem"]') ?? [])];
        const at = items.indexOf(document.activeElement as HTMLElement);
        if (event.key === 'ArrowDown') {
          event.preventDefault();
          items[(at + 1) % items.length]?.focus();
        } else if (event.key === 'ArrowUp') {
          event.preventDefault();
          items[(at - 1 + items.length) % items.length]?.focus();
        }
      }}
    >
      {props.children}
    </div>
  );
}

export function MenuItem(props: {
  onSelect: () => void;
  children: JSX.Element;
  checked?: boolean;
  testId?: string;
  hint?: string;
}): JSX.Element {
  return (
    <button
      type="button"
      role={props.checked === undefined ? 'menuitem' : 'menuitemcheckbox'}
      aria-checked={props.checked}
      class="flex w-full items-center gap-2 px-3 py-1.5 text-left text-primary hover:bg-surface-overlay focus:bg-surface-overlay focus:outline-none"
      data-testid={props.testId}
      onClick={() => props.onSelect()}
    >
      <Show when={props.checked !== undefined}>
        <span class="w-3 flex-none text-brand" aria-hidden="true">
          {props.checked ? '✓' : ''}
        </span>
      </Show>
      <span class="flex-1">{props.children}</span>
      <Show when={props.hint}>
        <span class="font-mono text-[10px] text-muted">{props.hint}</span>
      </Show>
    </button>
  );
}

/** A menu item that downloads a link. */
export function MenuLink(props: {
  href: string;
  onSelect: () => void;
  children: JSX.Element;
  testId?: string;
}): JSX.Element {
  return (
    <a
      role="menuitem"
      href={props.href}
      download=""
      class="block w-full px-3 py-1.5 text-left text-primary no-underline hover:bg-surface-overlay focus:bg-surface-overlay focus:outline-none"
      data-testid={props.testId}
      onClick={() => props.onSelect()}
    >
      {props.children}
    </a>
  );
}

export const MenuSeparator = () => <div class="my-1 border-t border-bdr-subtle" role="separator" />;

export interface TrafficToolbarProps {
  query: string;
  onQuery: (query: string) => void;
  language: FilterCompletionLanguage;
  live: boolean;
  follow: boolean;
  onFollow: (follow: boolean) => void;
  harUrl: string;
  jsonlUrl: string;
  hiddenColumns: ReadonlySet<TrafficColumn>;
  onToggleColumn: (column: TrafficColumn) => void;
  absoluteTime: boolean;
  onToggleTime: () => void;
  /** The filter input, for `/`. */
  inputRef?: (input: HTMLInputElement) => void;
}

export function TrafficToolbar(props: TrafficToolbarProps): JSX.Element {
  let menuButton: HTMLButtonElement | undefined;
  const [menuOpen, setMenuOpen] = createSignal(false);
  return (
    <div
      class="flex flex-none flex-wrap items-center gap-1.5 border-b border-bdr-subtle px-2 py-1.5"
      data-testid="llm-traffic-toolbar"
    >
      <div class="min-w-[12rem] flex-1">
        <HistorySearch
          language={props.language}
          value={props.query}
          onChange={props.onQuery}
          facets={emptyHistoryFacets()}
          placeholder="Filter: #thread @model !error tool: prompt:>50k … (? for keys)"
          inputLabel="Filter the exchanges"
          testId="llm-traffic-filter"
          inputTestId="llm-traffic-filter-input"
          noAdvanced
          {...(props.inputRef ? { inputRef: props.inputRef } : {})}
        />
      </div>
      <For each={QUICK_CHIPS}>
        {chip => {
          const on = () => hasTerm(props.query, chip.term);
          return (
            <button
              type="button"
              aria-pressed={on()}
              title={chip.title}
              class="rounded-md px-2 py-1 font-mono text-[11px] transition-colors"
              classList={{
                'bg-brand/15 text-brand': on(),
                'text-secondary hover:bg-surface-hover hover:text-primary': !on(),
              }}
              data-testid={`llm-traffic-chip-${chip.term.replace(/[^a-z]/g, '')}`}
              onClick={() => props.onQuery(toggleTerm(props.query, chip.term))}
            >
              {chip.term}
            </button>
          );
        }}
      </For>
      <Show when={props.live}>
        <button
          type="button"
          aria-pressed={props.follow}
          title="Follow the newest exchange (f)"
          class="flex items-center gap-1 rounded-md px-2 py-1 text-[11px]"
          classList={{
            'bg-brand/15 text-brand': props.follow,
            'text-secondary hover:bg-surface-hover': !props.follow,
          }}
          data-testid="llm-traffic-follow"
          onClick={() => props.onFollow(!props.follow)}
        >
          <span class="text-status-success" aria-hidden="true">
            ●
          </span>
          live{props.follow ? ' · following' : ''}
        </button>
      </Show>
      <button
        ref={menuButton}
        type="button"
        aria-haspopup="menu"
        aria-expanded={menuOpen()}
        aria-label="More: export, columns"
        title="Export, columns, time"
        class="rounded-md px-1.5 py-1 text-secondary hover:bg-surface-hover hover:text-primary"
        data-testid="llm-traffic-overflow"
        onClick={() => setMenuOpen(open => !open)}
      >
        ⋮
      </button>
      <Show when={menuOpen() && menuButton}>
        <PopupMenu
          anchor={menuButton!}
          onClose={() => setMenuOpen(false)}
          label="Traffic options"
          testId="llm-traffic-menu"
        >
          <MenuLink
            href={props.harUrl}
            testId="llm-traffic-export-har"
            onSelect={() => setMenuOpen(false)}
          >
            Export HAR
          </MenuLink>
          <MenuLink
            href={props.jsonlUrl}
            testId="llm-traffic-export-jsonl"
            onSelect={() => setMenuOpen(false)}
          >
            Export JSONL (claude-trace)
          </MenuLink>
          <MenuSeparator />
          <MenuItem checked={props.absoluteTime} onSelect={props.onToggleTime}>
            Absolute times
          </MenuItem>
          <MenuSeparator />
          <div class="px-3 py-1 text-[10px] uppercase tracking-wide text-muted">Columns</div>
          <For each={TRAFFIC_COLUMNS.filter(column => column.priority > 6)}>
            {column => (
              <MenuItem
                checked={!props.hiddenColumns.has(column.id)}
                testId={`llm-traffic-column-${column.id}`}
                onSelect={() => props.onToggleColumn(column.id)}
              >
                {column.label === 'Δ' ? 'Δ prompt growth' : column.label}
              </MenuItem>
            )}
          </For>
        </PopupMenu>
      </Show>
    </div>
  );
}
