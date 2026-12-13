/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The provider's prompt cache, drawn (specs/LLM-Traffic-Visualizer.md
 * LTV-AREQ10): the list's stacked prompt bar (cache read, cache write,
 * uncached), its legend swatches, and the detail's Cost section (tokens ×
 * rate per category, and what the cache saved).
 *
 * Colours come from the theme and stay apart for colour-blind viewers: the
 * cache read is the brand colour, solid; the cache write is the active
 * (orange) colour, hatched; uncached is the neutral grey, lighter. The hatch
 * and the tints keep the three apart in both themes.
 */

import { For, Show, type JSX } from 'solid-js';

import { format, t, type Msg } from '@agent-harbor/webui-shared/l10n';
import type { LlmTrafficExchangeSummary } from '@agent-harbor/rest-client';

import {
  cacheSplit,
  cacheTooltip,
  costRows,
  formatRate,
  type CacheSplit,
} from '~/viewmodel/llm-traffic-cache';
import { compactNumber, formatCost } from '~/viewmodel/llm-traffic-table';

export type CacheKind = 'read' | 'write' | 'uncached';

/** The fill of each part, from the theme's tokens. */
export const CACHE_FILL: Record<CacheKind, JSX.CSSProperties> = {
  read: { 'background-color': 'var(--brand-primary)' },
  write: {
    'background-color': 'color-mix(in oklab, var(--status-warning) 35%, transparent)',
    'background-image':
      'repeating-linear-gradient(135deg, var(--status-warning) 0 2px, transparent 2px 4px)',
  },
  uncached: { 'background-color': 'color-mix(in oklab, var(--status-neutral) 55%, transparent)' },
};

export const CACHE_LABEL: Record<CacheKind, Msg> = {
  read: t`cache read`,
  write: t`cache write`,
  uncached: t`uncached`,
};

/** The prompt's size and its share read from the cache. */
function promptShareText(tokens: string, percent: number): string {
  return format(
    t({
      comment: 'tokens is a compact count such as 12k; percent is 0-100',
    })`${tokens} prompt tokens, ${percent}% from the cache`,
  );
}

/** The Cost section without a split by category: the total, or why there is none. */
function unsplitCostText(costUsd: number | undefined): string {
  if (costUsd === undefined) return format(t`Not priced: the model is not in the price table.`);
  const cost = formatCost(costUsd);
  return format(
    t({
      comment: 'cost is a dollar amount',
    })`${cost} (API-equivalent; the server sent no split by category)`,
  );
}

/** What the provider's cache did to this call's cost. */
function savedText(saved: number): string {
  if (saved > 0) {
    const cost = formatCost(saved);
    return format(t({ comment: 'cost is a dollar amount' })`The cache saved ${cost} on this call.`);
  }
  if (saved < 0) {
    const cost = formatCost(-saved);
    return format(
      t({
        comment: 'cost is a dollar amount',
      })`Writing to the cache cost ${cost} more than an uncached call; later reads pay it back.`,
    );
  }
  return format(t`Nothing was cached.`);
}

/** A legend swatch. */
export function CacheSwatch(props: { kind: CacheKind }): JSX.Element {
  return (
    <span
      class="inline-block h-2 w-2.5 flex-none rounded-[2px] align-middle"
      style={CACHE_FILL[props.kind]}
      aria-hidden="true"
    />
  );
}

/** The list's prompt bar: cache read, cache write and uncached, stacked. */
export function CacheBar(props: { split: CacheSplit; width?: number }): JSX.Element {
  const width = () => props.width ?? 28;
  const part = (tokens: number) =>
    props.split.total > 0 ? Math.round((tokens / props.split.total) * width()) : 0;
  const parts = (): [CacheKind, number][] => {
    const read = part(props.split.read.tokens);
    const write = Math.min(width() - read, part(props.split.write.tokens));
    return [
      ['read', read],
      ['write', write],
      ['uncached', Math.max(0, width() - read - write)],
    ];
  };
  return (
    <span
      class="flex h-2 flex-none overflow-hidden rounded-sm bg-surface-hover"
      style={{ width: `${width()}px` }}
      title={cacheTooltip(props.split)}
      aria-label={cacheTooltip(props.split).replaceAll('\n', '; ')}
      role="img"
      data-testid="cache-bar"
    >
      <For each={parts()}>
        {([kind, px]) => (
          <Show when={px > 0}>
            <span
              class="h-full flex-none"
              style={{ width: `${px}px`, ...CACHE_FILL[kind] }}
              data-cache={kind}
            />
          </Show>
        )}
      </For>
    </span>
  );
}

/** The bar of an exchange, when it reported usage. */
export function ExchangeCacheBar(props: { summary: LlmTrafficExchangeSummary }): JSX.Element {
  return <Show when={cacheSplit(props.summary)}>{split => <CacheBar split={split()} />}</Show>;
}

/**
 * The detail's Cost section: each category's tokens × rate, the total, and
 * what the exchange would have cost without the provider's prompt cache.
 */
export function CostSection(props: { summary: LlmTrafficExchangeSummary }): JSX.Element {
  const split = () => cacheSplit(props.summary);
  const kindOf = (key: string): CacheKind | undefined =>
    key === 'cacheRead'
      ? 'read'
      : key === 'cacheWrite'
        ? 'write'
        : key === 'uncachedInput'
          ? 'uncached'
          : undefined;
  return (
    <section data-testid="cost-section">
      <h3 class="mb-1 text-[11px] font-semibold uppercase tracking-wide text-muted">
        {format(t({ ctx: 'traffic heading' })`Cost`)}
      </h3>
      <Show when={split()}>
        {s => (
          <div class="mb-1.5 flex items-center gap-2">
            <CacheBar split={s()} width={160} />
            <span class="text-[11px] text-muted">
              {promptShareText(
                compactNumber(s().total),
                s().total > 0 ? Math.round((s().read.tokens / s().total) * 100) : 0,
              )}
            </span>
          </div>
        )}
      </Show>
      <Show
        when={props.summary.costBreakdown}
        fallback={<p class="text-[11px] text-muted">{unsplitCostText(props.summary.costUsd)}</p>}
      >
        {cost => (
          <table class="font-mono text-[11px]" data-testid="cost-table">
            <thead>
              <tr class="text-[11px] text-muted">
                <th class="pe-4 text-start font-normal" />
                <th class="pe-3 text-end font-normal">
                  {format(t({ ctx: 'cost table column' })`tokens`)}
                </th>
                <th class="pe-3 text-end font-normal">
                  {format(t({ ctx: 'cost table column' })`× rate`)}
                </th>
                <th class="text-end font-normal">
                  {format(t({ ctx: 'cost table column' })`cost`)}
                </th>
              </tr>
            </thead>
            <tbody>
              <For each={costRows(cost())}>
                {row => (
                  <tr data-cost={row.key}>
                    <td class="pe-4 text-muted">
                      <span class="inline-flex items-center gap-1.5">
                        <Show when={kindOf(row.key)} fallback={<span class="w-2.5" />}>
                          {kind => <CacheSwatch kind={kind()} />}
                        </Show>
                        {row.label}
                      </span>
                    </td>
                    <td class="pe-3 text-end tabular-nums">{row.tokens.toLocaleString()}</td>
                    <td class="pe-3 text-end tabular-nums text-muted">
                      {formatRate(row.usdPerMtok)}
                    </td>
                    <td class="text-end tabular-nums">{formatCost(row.usd)}</td>
                  </tr>
                )}
              </For>
              <tr class="border-t border-bdr-subtle">
                <td class="pe-4 text-muted">{format(t`total (API-equivalent)`)}</td>
                <td />
                <td />
                <td class="text-end font-semibold tabular-nums">
                  {formatCost(props.summary.costUsd)}
                </td>
              </tr>
              <tr data-testid="cost-without-cache">
                <td class="pe-4 text-muted">{format(t`without the cache`)}</td>
                <td />
                <td />
                <td class="text-end tabular-nums text-muted">
                  {formatCost(cost().withoutCacheUsd)}
                </td>
              </tr>
            </tbody>
          </table>
        )}
      </Show>
      <Show when={props.summary.costBreakdown}>
        {cost => {
          const saved = () => cost().withoutCacheUsd - (props.summary.costUsd ?? 0);
          return (
            <p class="mt-1 text-[11px] text-secondary" data-testid="cost-saved">
              {savedText(saved())}
            </p>
          );
        }}
      </Show>
    </section>
  );
}
