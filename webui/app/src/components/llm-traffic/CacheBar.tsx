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

export const CACHE_LABEL: Record<CacheKind, string> = {
  read: 'cache read',
  write: 'cache write',
  uncached: 'uncached',
};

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
      <h3 class="mb-1 text-[11px] font-semibold uppercase tracking-wide text-muted">Cost</h3>
      <Show when={split()}>
        {s => (
          <div class="mb-1.5 flex items-center gap-2">
            <CacheBar split={s()} width={160} />
            <span class="text-[11px] text-muted">
              {compactNumber(s().total)} prompt tokens,{' '}
              {s().total > 0 ? Math.round((s().read.tokens / s().total) * 100) : 0}% from the cache
            </span>
          </div>
        )}
      </Show>
      <Show
        when={props.summary.costBreakdown}
        fallback={
          <p class="text-[11px] text-muted">
            {props.summary.costUsd !== undefined
              ? `${formatCost(props.summary.costUsd)} (API-equivalent; the server sent no split by category)`
              : 'Not priced: the model is not in the price table.'}
          </p>
        }
      >
        {cost => (
          <table class="font-mono text-[11px]" data-testid="cost-table">
            <thead>
              <tr class="text-[11px] text-muted">
                <th class="pr-4 text-left font-normal" />
                <th class="pr-3 text-right font-normal">tokens</th>
                <th class="pr-3 text-right font-normal">× rate</th>
                <th class="text-right font-normal">cost</th>
              </tr>
            </thead>
            <tbody>
              <For each={costRows(cost())}>
                {row => (
                  <tr data-cost={row.key}>
                    <td class="pr-4 text-muted">
                      <span class="inline-flex items-center gap-1.5">
                        <Show when={kindOf(row.key)} fallback={<span class="w-2.5" />}>
                          {kind => <CacheSwatch kind={kind()} />}
                        </Show>
                        {row.label}
                      </span>
                    </td>
                    <td class="pr-3 text-right tabular-nums">{row.tokens.toLocaleString()}</td>
                    <td class="pr-3 text-right tabular-nums text-muted">
                      {formatRate(row.usdPerMtok)}
                    </td>
                    <td class="text-right tabular-nums">{formatCost(row.usd)}</td>
                  </tr>
                )}
              </For>
              <tr class="border-t border-bdr-subtle">
                <td class="pr-4 text-muted">total (API-equivalent)</td>
                <td />
                <td />
                <td class="text-right font-semibold tabular-nums">
                  {formatCost(props.summary.costUsd)}
                </td>
              </tr>
              <tr data-testid="cost-without-cache">
                <td class="pr-4 text-muted">without the cache</td>
                <td />
                <td />
                <td class="text-right tabular-nums text-muted">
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
              {saved() > 0
                ? `The cache saved ${formatCost(saved())} on this call.`
                : saved() < 0
                  ? `Writing to the cache cost ${formatCost(-saved())} more than an uncached call; later reads pay it back.`
                  : 'Nothing was cached.'}
            </p>
          );
        }}
      </Show>
    </section>
  );
}
