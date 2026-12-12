/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * HistoryAdvancedSearchPanel — one control per key of the history filter
 * language, editing the same query text as the search box.
 *
 * Implements "Advanced search panel" of
 * `specs/Encrypted-Chat-History-Database.md`, section "Filter language and
 * advanced search in the history sidebar": multi-selects for provider,
 * account, profile and model (from the facets, with counts), include/exclude
 * per provider, segmented controls for kind and origin, two date fields and
 * `has` checkboxes, and a Clear action that removes every filter term but
 * keeps the free text.
 *
 * Two-way by construction: every control *reads* the parsed text and
 * *writes* through `rewriteHistoryQuery`, which rewrites only the terms of
 * the key that changed. There is no panel state to fall out of sync.
 */

import { modelLabel } from '../../lib/model-display-name.js';
import { For, Show, createMemo, type JSX } from 'solid-js';

import type { HistoryFacets, HistoryScopedFacetValue } from '../../lib/history-completion.js';
import {
  parseHistoryQuery,
  type HistoryFilters,
  type HistoryQueryParseOptions,
} from '../../lib/history-query.js';
import {
  clearHistoryQueryFilters,
  historyProviderState,
  rewriteHistoryQuery,
  setHistoryProviderState,
  toggleHistoryFilterValue,
  type HistoryProviderState,
} from '../../lib/history-query-edit.js';
// The sidebars' one card surface (raised above the section, never sunken).
import { SESSION_CARD_SURFACE } from '../task-feed/session/SessionCardView.js';
import { format, t } from '../../l10n';

/** "Advanced search": the panel's name and the search box's toggle (HistorySearch). */
export const advancedSearchLabel = (): string => format(t`Advanced search`);

/** A list of the panel with no values yet. */
const noValuesText = (): string => format(t`No values yet`);

export interface HistoryAdvancedSearchPanelProps {
  id?: string;
  value: string;
  onChange: (value: string) => void;
  facets: HistoryFacets;
  parseOptions?: HistoryQueryParseOptions;
}

interface Option {
  value: string;
  count?: number;
  detail?: string;
  /** What the option shows, when not its value (a model's name; the value is the tooltip). */
  label?: string;
}

/**
 * The options of a multi-select: the facet values, then values present in
 * the query but not in the facets (so a typed value shows as selected).
 */
function withSelected(
  facetOptions: Option[],
  selected: readonly string[],
  ignoreCase: boolean,
): Option[] {
  const norm = (v: string) => (ignoreCase ? v.toLowerCase() : v);
  const seen = new Set(facetOptions.map(o => norm(o.value)));
  return [...facetOptions, ...selected.filter(v => !seen.has(norm(v))).map(value => ({ value }))];
}

/** Accounts and profiles, one option per value with its providers beside it. */
function scopedOptions(entries: readonly HistoryScopedFacetValue[]): Option[] {
  const byValue = new Map<string, Option & { providers: string[] }>();
  for (const e of entries) {
    const key = e.value.toLowerCase();
    const existing = byValue.get(key);
    if (existing) {
      existing.count = (existing.count ?? 0) + e.count;
      if (!existing.providers.includes(e.provider)) existing.providers.push(e.provider);
    } else {
      byValue.set(key, { value: e.value, count: e.count, providers: [e.provider] });
    }
  }
  return [...byValue.values()].map(({ providers, ...o }) => ({
    ...o,
    detail: providers.join(', '),
  }));
}

/** `YYYY-MM-DD` of an RFC 3339 instant in the viewer's zone (for `<input type="date">`). */
function localDateOf(instant: string, timeZone: string | undefined): string {
  const date = new Date(instant);
  if (Number.isNaN(date.getTime())) return '';
  return new Intl.DateTimeFormat('en-CA', {
    timeZone,
    year: 'numeric',
    month: '2-digit',
    day: '2-digit',
  }).format(date);
}

/**
 * The frame, section, segmented control and Clear button of a filter box's
 * advanced panel: the left sidebar's history panel and the changes sidebar's
 * panel are one design (uppercase section labels, segmented controls for a
 * few choices, a full-width select for an open list, a full-width Clear).
 */
export const ADVANCED_PANEL_FRAME = `space-y-2.5 rounded-lg border ${SESSION_CARD_SURFACE} p-2`;

/** A list with no values yet, and a value's count: sans, 12 and 11 px (WUI-HF-2/3). */
const PANEL_EMPTY = 'text-xs text-muted';
const PANEL_COUNT = 'ms-auto flex-shrink-0 text-[11px] text-muted tabular-nums';

export function AdvancedPanelSection(props: { title: string; children: JSX.Element }): JSX.Element {
  return (
    <div class="space-y-1">
      <div class="popup-section-label px-0 pt-0">{props.title}</div>
      {props.children}
    </div>
  );
}

export function AdvancedPanelSegmented<T extends string>(props: {
  name: string;
  options: readonly { value: T; label: string }[];
  selected: T;
  onSelect: (value: T) => void;
  /** The buttons' test id prefix (default `history-panel-<name>`). */
  testIdPrefix?: string;
}): JSX.Element {
  return (
    <div class="segmented flex w-full" role="group" aria-label={props.name}>
      <For each={props.options}>
        {option => (
          <button
            type="button"
            aria-pressed={props.selected === option.value}
            data-testid={`${props.testIdPrefix ?? `history-panel-${props.name}`}-${option.value}`}
            onClick={() => props.onSelect(option.value)}
            class="segmented-item"
          >
            {option.label}
          </button>
        )}
      </For>
    </div>
  );
}

export function AdvancedPanelClear(props: {
  disabled?: boolean;
  testId: string;
  onClick: () => void;
}): JSX.Element {
  return (
    <button
      type="button"
      data-testid={props.testId}
      disabled={props.disabled}
      onClick={() => props.onClick()}
      class="btn btn-secondary btn-sm w-full"
    >
      {format(t`Clear filters`)}
    </button>
  );
}

function CheckList(props: {
  name: string;
  options: Option[];
  isSelected: (value: string) => boolean;
  onToggle: (value: string, selected: boolean) => void;
}): JSX.Element {
  return (
    <Show
      when={props.options.length > 0}
      fallback={<div class={PANEL_EMPTY}>{noValuesText()}</div>}
    >
      <div class="max-h-28 space-y-0.5 overflow-y-auto">
        <For each={props.options}>
          {option => (
            <label class="flex min-h-6 min-w-0 cursor-pointer items-center gap-1.5 text-xs text-secondary hover:text-primary">
              <input
                type="checkbox"
                checked={props.isSelected(option.value)}
                data-testid={`history-panel-${props.name}-${option.value}`}
                onChange={event => props.onToggle(option.value, event.currentTarget.checked)}
              />
              <span class="truncate" title={option.label ? option.value : undefined}>
                {option.label ?? option.value}
              </span>
              <Show when={option.detail}>
                <span class="truncate text-[11px] text-muted">{option.detail}</span>
              </Show>
              <Show when={option.count !== undefined}>
                <span class={PANEL_COUNT}>{option.count}</span>
              </Show>
            </label>
          )}
        </For>
      </div>
    </Show>
  );
}

export function HistoryAdvancedSearchPanel(props: HistoryAdvancedSearchPanelProps): JSX.Element {
  const options = () => props.parseOptions ?? {};
  const filters = createMemo(() => parseHistoryQuery(props.value, options()).filters);
  const edit = (change: (f: HistoryFilters) => void) =>
    props.onChange(rewriteHistoryQuery(props.value, change, options()));

  const providers = createMemo(() => {
    const f = filters();
    return withSelected(
      props.facets.providers.map(p => ({ value: p.value.toLowerCase(), count: p.count })),
      [...f.provider, ...f.notProvider],
      false,
    );
  });
  const accounts = createMemo(() =>
    withSelected(scopedOptions(props.facets.accounts), filters().account, true),
  );
  const profiles = createMemo(() =>
    withSelected(scopedOptions(props.facets.profiles), filters().profile, true),
  );
  // A model by its name, the id (the filter's value) in the tooltip.
  const models = createMemo(() =>
    withSelected(
      props.facets.models.map(m => ({ value: m.value, count: m.count })),
      filters().model,
      false,
    ).map(option => ({ ...option, label: modelLabel(option.value) })),
  );
  const includesIgnoringCase = (list: readonly string[], v: string) =>
    list.some(x => x.toLowerCase() === v.toLowerCase());

  const providerButton = (provider: string, state: Exclude<HistoryProviderState, 'none'>) => {
    const active = () => historyProviderState(filters(), provider) === state;
    return (
      <button
        type="button"
        aria-pressed={active()}
        aria-label={
          state === 'include'
            ? format(t({ comment: 'provider: the agent provider name' })`Include ${provider}`)
            : format(t({ comment: 'provider: the agent provider name' })`Exclude ${provider}`)
        }
        title={
          state === 'include'
            ? format(t({ ctx: 'verb' })`Include`)
            : format(t({ ctx: 'verb' })`Exclude`)
        }
        data-testid={`history-panel-provider-${state}-${provider}`}
        onClick={() => edit(f => setHistoryProviderState(f, provider, active() ? 'none' : state))}
        class={`flex h-6 w-6 flex-none items-center justify-center rounded-md border text-xs font-semibold transition-colors ${
          active()
            ? state === 'include'
              ? 'border-brand bg-brand/15 text-brand'
              : 'border-status-error bg-status-error/15 text-status-error-text'
            : 'border-transparent text-secondary hover:border-bdr-interactive hover:text-primary'
        }`}
      >
        {state === 'include' ? '+' : '−'}
      </button>
    );
  };

  const dateField = (key: 'after' | 'before', label: string) => (
    <label class="flex min-w-0 flex-1 flex-col gap-1 text-[11px] font-medium text-secondary">
      {label}
      <input
        type="date"
        value={(() => {
          const bound = filters()[key];
          return bound ? localDateOf(bound.instant, options().timeZone) : '';
        })()}
        data-testid={`history-panel-${key}`}
        onChange={event => {
          const value = event.currentTarget.value;
          edit(f => {
            if (value !== '') f[key] = { value, instant: '' };
            else if (key === 'after') delete f.after;
            else delete f.before;
          });
        }}
        class="h-7 min-w-0 rounded-md border border-bdr-interactive bg-surface-input px-2 text-xs font-normal text-primary focus:border-brand focus:outline-none"
      />
    </label>
  );

  return (
    <div
      id={props.id}
      class={ADVANCED_PANEL_FRAME}
      data-testid="history-advanced-panel"
      role="region"
      aria-label={advancedSearchLabel()}
    >
      <AdvancedPanelSection title={format(t({ ctx: 'history filter' })`Kind`)}>
        <AdvancedPanelSegmented
          name={format(t({ ctx: 'history filter' })`kind`)}
          testIdPrefix="history-panel-kind"
          options={[
            { value: 'any', label: format(t({ ctx: 'filter value' })`Any`) },
            { value: 'coding', label: format(t({ ctx: 'history kind' })`Coding`) },
            { value: 'chat', label: format(t({ ctx: 'history kind' })`Chat`) },
          ]}
          selected={filters().kind.length === 1 ? (filters().kind[0] ?? 'any') : 'any'}
          onSelect={v =>
            edit(f => {
              f.kind = v === 'any' ? [] : [v];
            })
          }
        />
      </AdvancedPanelSection>
      <AdvancedPanelSection title={format(t({ ctx: 'history filter' })`Origin`)}>
        <AdvancedPanelSegmented
          name={format(t({ ctx: 'history filter' })`origin`)}
          testIdPrefix="history-panel-origin"
          options={[
            { value: 'any', label: format(t({ ctx: 'filter value' })`Any`) },
            { value: 'human', label: format(t({ ctx: 'history origin' })`Human`) },
            { value: 'ask', label: format(t({ ctx: 'history origin' })`Ask`) },
          ]}
          selected={filters().origin.length === 1 ? (filters().origin[0] ?? 'any') : 'any'}
          onSelect={v =>
            edit(f => {
              f.origin = v === 'any' ? [] : [v];
            })
          }
        />
      </AdvancedPanelSection>
      <AdvancedPanelSection title={format(t({ ctx: 'history filter' })`Provider`)}>
        <Show
          when={providers().length > 0}
          fallback={<div class={PANEL_EMPTY}>{noValuesText()}</div>}
        >
          <div class="max-h-28 space-y-0.5 overflow-y-auto">
            <For each={providers()}>
              {provider => (
                <div
                  class="flex items-center gap-1 text-xs text-secondary"
                  data-testid={`history-panel-provider-${provider.value}`}
                  data-state={historyProviderState(filters(), provider.value)}
                >
                  {providerButton(provider.value, 'include')}
                  {providerButton(provider.value, 'exclude')}
                  <span class="truncate">{provider.value}</span>
                  <Show when={provider.count !== undefined}>
                    <span class={PANEL_COUNT}>{provider.count}</span>
                  </Show>
                </div>
              )}
            </For>
          </div>
        </Show>
      </AdvancedPanelSection>
      <AdvancedPanelSection title={format(t({ ctx: 'history filter' })`Account`)}>
        <CheckList
          name="account"
          options={accounts()}
          isSelected={v => includesIgnoringCase(filters().account, v)}
          onToggle={(v, on) => edit(f => toggleHistoryFilterValue(f.account, v, on, true))}
        />
      </AdvancedPanelSection>
      <AdvancedPanelSection title={format(t({ ctx: 'history filter' })`Profile`)}>
        <CheckList
          name="profile"
          options={profiles()}
          isSelected={v => includesIgnoringCase(filters().profile, v)}
          onToggle={(v, on) => edit(f => toggleHistoryFilterValue(f.profile, v, on, true))}
        />
      </AdvancedPanelSection>
      <AdvancedPanelSection title={format(t({ ctx: 'history filter' })`Model`)}>
        <CheckList
          name="model"
          options={models()}
          isSelected={v => filters().model.includes(v)}
          onToggle={(v, on) => edit(f => toggleHistoryFilterValue(f.model, v, on))}
        />
      </AdvancedPanelSection>
      <AdvancedPanelSection title={format(t({ ctx: 'history filter' })`Updated`)}>
        <div class="flex gap-2">
          {dateField('after', format(t`On or after`))}
          {dateField('before', format(t({ ctx: 'date bound' })`Before`))}
        </div>
      </AdvancedPanelSection>
      <AdvancedPanelSection title={format(t({ ctx: 'history filter' })`Has`)}>
        <CheckList
          name="has"
          options={[
            { value: 'citations', label: format(t`Citations`) },
            { value: 'attachments', label: format(t`Attachments`) },
          ]}
          isSelected={v => (filters().has as string[]).includes(v)}
          onToggle={(v, on) => edit(f => toggleHistoryFilterValue(f.has as string[], v, on))}
        />
      </AdvancedPanelSection>
      {/* One rule in both sidebars' panels: Clear is disabled while no filter is set. */}
      <AdvancedPanelClear
        testId="history-panel-clear"
        disabled={parseHistoryQuery(props.value, options()).terms.every(
          term => term.type === 'text',
        )}
        onClick={() => props.onChange(clearHistoryQueryFilters(props.value, options()))}
      />
    </div>
  );
}

export default HistoryAdvancedSearchPanel;
