/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The LLM view's toolbar (specs/LLM-Traffic-Visualizer.md LTV-AREQ3,
 * LTV-AREQ8): one filter box in the sidebars' filter language, the two quick
 * chips (`!error`, `kind:other`) that toggle terms of the same query, the
 * live indicator with its Follow toggle, and an overflow menu on the shared
 * popup surface (export, columns, time format).
 */

import { createSignal, For, onCleanup, onMount, Show, type JSX } from 'solid-js';

import { format, t, type Msg } from '@agent-harbor/webui-shared/l10n';
import type { FilterCompletionLanguage } from '@agent-harbor/webui-shared/lib/history-completion';
import { emptyHistoryFacets } from '@agent-harbor/webui-shared/lib/history-completion';

import { barIconButtonClass } from '@agent-harbor/webui-shared/components/task-details/bar-icon-button';

import { HistorySearch } from '@agent-harbor/webui-shared/components/task-details/HistorySearch';
import {
  hasTerm,
  TRAFFIC_COLUMNS,
  toggleTerm,
  type TrafficColumn,
} from '~/viewmodel/llm-traffic-table';

/** A pressed toggle chip: the segmented control's selected look (brand tint and edge). */
const TOGGLE_ON = 'border-brand-primary bg-brand/15 text-heading';

/** The quick chips: each shows its filter term as typed (filter syntax, not translated). */
export const QUICK_CHIPS: readonly { term: string; label: Msg; title: Msg }[] = [
  { term: '!error', label: t`errors`, title: t`Only failed calls (e)` },
  { term: 'kind:other', label: t`non-inference`, title: t`Include non-inference traffic (a)` },
];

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
      class={`popup-surface popup-list fixed z-50 min-w-[13rem] ${props.class ?? ''}`}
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
      class="popup-item"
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
        <kbd class="kbd" dir="ltr">
          {props.hint}
        </kbd>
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
      class="popup-item no-underline"
      data-testid={props.testId}
      onClick={() => props.onSelect()}
    >
      {props.children}
    </a>
  );
}

export const MenuSeparator = () => <div class="popup-divider mx-0" role="separator" />;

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
    <div class="flex flex-none flex-col" data-testid="llm-traffic-toolbar">
      {/* Two rows as the sidebars have them (VIEW-21, VIEW-47): a 42 px bar
          (the quick chips, live, the menu), then the filter box, so the
          three filter boxes line up across the columns. Both rows take the
          centre column's 12 px gutter, the composer's below them (VIEW-21);
          the filter row has no rule of its own: the table's header row
          follows it, and a rule 8 px under the box doubled its edge. */}
      <div class="flex min-h-[42px] flex-none items-center gap-1.5 border-b border-bdr px-3">
        <For each={QUICK_CHIPS}>
          {chip => {
            const on = () => hasTerm(props.query, chip.term);
            return (
              <button
                type="button"
                aria-pressed={on()}
                title={format(chip.title)}
                class={`btn btn-secondary btn-sm font-mono ${on() ? TOGGLE_ON : ''}`}
                data-testid={`llm-traffic-chip-${chip.term.replace(/[^a-z]/g, '')}`}
                onClick={() => props.onQuery(toggleTerm(props.query, chip.term))}
              >
                <span dir="ltr">{chip.term}</span>
              </button>
            );
          }}
        </For>
        <span class="flex-1" />
        <Show when={props.live}>
          <button
            type="button"
            aria-pressed={props.follow}
            title={format(t`Follow the newest exchange (f)`)}
            class={`btn btn-secondary btn-sm ${props.follow ? TOGGLE_ON : ''}`}
            data-testid="llm-traffic-follow"
            onClick={() => props.onFollow(!props.follow)}
          >
            <span class="text-status-success" aria-hidden="true">
              ●
            </span>
            {props.follow
              ? format(t({ ctx: 'live traffic' })`live · following`)
              : format(t({ ctx: 'live traffic' })`live`)}
          </button>
        </Show>
        <button
          ref={menuButton}
          type="button"
          aria-haspopup="menu"
          aria-expanded={menuOpen()}
          aria-label={format(t`More: export, columns`)}
          title={format(t`Export, columns, time`)}
          class={barIconButtonClass({ size: 'md', on: menuOpen() })}
          data-testid="llm-traffic-overflow"
          onClick={() => setMenuOpen(open => !open)}
        >
          ⋮
        </button>
      </div>
      <div class="flex-none px-3 py-2">
        <HistorySearch
          language={props.language}
          value={props.query}
          onChange={props.onQuery}
          facets={emptyHistoryFacets()}
          placeholder={format(
            t({
              comment: 'the terms after Filter: are filter syntax and stay as typed',
            })`Filter: #thread @model !error tool: prompt:>50k … (? for keys)`,
          )}
          inputLabel={format(t`Filter the exchanges`)}
          testId="llm-traffic-filter"
          inputTestId="llm-traffic-filter-input"
          noAdvanced
          {...(props.inputRef ? { inputRef: props.inputRef } : {})}
        />
      </div>
      <Show when={menuOpen() && menuButton}>
        <PopupMenu
          anchor={menuButton!}
          onClose={() => setMenuOpen(false)}
          label={format(t`Traffic options`)}
          testId="llm-traffic-menu"
        >
          <MenuLink
            href={props.harUrl}
            testId="llm-traffic-export-har"
            onSelect={() => setMenuOpen(false)}
          >
            {format(t`Export HAR`)}
          </MenuLink>
          <MenuLink
            href={props.jsonlUrl}
            testId="llm-traffic-export-jsonl"
            onSelect={() => setMenuOpen(false)}
          >
            {format(t`Export JSONL (claude-trace)`)}
          </MenuLink>
          <MenuSeparator />
          <MenuItem checked={props.absoluteTime} onSelect={props.onToggleTime}>
            {format(t`Absolute times`)}
          </MenuItem>
          <MenuSeparator />
          <div class="popup-section-label">{format(t`Columns`)}</div>
          <For each={TRAFFIC_COLUMNS.filter(column => column.priority > 6)}>
            {column => (
              <MenuItem
                checked={!props.hiddenColumns.has(column.id)}
                testId={`llm-traffic-column-${column.id}`}
                onSelect={() => props.onToggleColumn(column.id)}
              >
                {column.label === 'Δ' ? format(t`Δ prompt growth`) : column.label}
              </MenuItem>
            )}
          </For>
        </PopupMenu>
      </Show>
    </div>
  );
}
