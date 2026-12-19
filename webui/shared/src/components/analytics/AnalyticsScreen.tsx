/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * AnalyticsScreen component (Session-Analytics M5).
 *
 * Renders the Analytics screen for one aggregation tier (session / project /
 * global): prevented halts, agent wait time, CPU/IO ratio, context-size heatmap
 * bucketed by agent role, models used, tokens, session activity, human response
 * time, and snapshots + disk footprint. Per `specs/Session-Analytics.md`
 * §"Analytics Screen" and the entry points in `TUI-PRD.md` / `WebUI-PRD.md`.
 *
 * Pure view: all series/heatmap buckets come from the `analytics-view-vm`
 * ViewModel (`buildAnalyticsView`); this component only maps semantic state to
 * layout + styling. A scope switcher lets the reviewer move between tiers.
 */

import { For, Show } from 'solid-js';

import type { AnalyticsScopeTier } from '@agent-harbor/rest-client';
import { cellsForRole, type AnalyticsView } from '../../viewmodel/analytics-view-vm.js';
import { formatSnapshotSize } from '../../viewmodel/snapshot-vm.js';
import { format, t } from '../../l10n';

/**
 * A duration in milliseconds, `120 ms` (AnalyticsScreen, CommercialAnalyticsSections).
 * The number goes in as a string: MessageFormat 2 would group a number's digits
 * (`12,000 ms`), which the English never did.
 */
export const msLabel = (value: number) => {
  const duration = String(value);
  return format(t({ comment: 'duration: a number of milliseconds' })`${duration} ms`);
};
/** The token kinds of a token breakdown (AnalyticsScreen, CommercialAnalyticsSections). */
export const inputTokensLabel = () => format(t({ ctx: 'tokens' })`input`);
export const outputTokensLabel = () => format(t({ ctx: 'tokens' })`output`);
export const cachedTokensLabel = () => format(t({ ctx: 'tokens' })`cached`);

/** A rounded duration, or an em-dash when unmeasured (null). */
const optionalMs = (ms: number | null) => (ms !== null ? msLabel(Math.round(ms)) : '—');

export interface AnalyticsScopeOption {
  tier: AnalyticsScopeTier;
  label: string;
}

export interface AnalyticsScreenProps {
  /** The derived view for the active scope. */
  view: AnalyticsView;
  /** The scope tabs to show (session/project/global). */
  scopes: AnalyticsScopeOption[];
  /** Called when a scope tab is selected. */
  onSelectScope: (tier: AnalyticsScopeTier) => void;
}

/** Occupancy value → 0..1 intensity for the heatmap cell shading. */
function intensity(occupancy: number): number {
  if (occupancy <= 0) return 0;
  // Occupancy percent is a fraction; absolute-token values (window unknown) are
  // clamped by a soft cap so the grid still reads as a gradient.
  return occupancy <= 1 ? occupancy : Math.min(1, occupancy / 200000);
}

const card = 'rounded-xl border border-bdr-subtle bg-surface-card p-4';
const heading = 'mb-2 text-sm font-semibold text-heading';

export const AnalyticsScreen = (props: AnalyticsScreenProps) => {
  return (
    <div
      class="flex h-full flex-col gap-4 overflow-auto bg-surface-page p-6"
      data-testid="analytics-screen"
      data-scope={props.view.scope}
      data-scope-id={props.view.scopeId}
    >
      <div class="flex items-center justify-between">
        <h1 class="text-lg font-bold text-heading">{format(t`Analytics`)}</h1>
        <div class="flex gap-1" role="tablist" aria-label={format(t`Analytics scope`)}>
          <For each={props.scopes}>
            {scope => (
              <button
                type="button"
                role="tab"
                class="rounded-lg px-3 py-1 font-mono text-xs transition-colors"
                classList={{
                  'bg-surface-hover text-heading': props.view.scope === scope.tier,
                  'text-secondary hover:bg-surface-hover/50': props.view.scope !== scope.tier,
                }}
                aria-selected={props.view.scope === scope.tier}
                data-testid={`analytics-scope-${scope.tier}`}
                onClick={() => props.onSelectScope(scope.tier)}
              >
                {scope.label}
              </button>
            )}
          </For>
        </div>
      </div>

      <div class="grid grid-cols-1 gap-4 md:grid-cols-2 xl:grid-cols-3">
        {/* Prevented halts */}
        <section class={card} data-testid="analytics-prevented-halts">
          <h2 class={heading}>{format(t`Halts prevented`)}</h2>
          <p class="text-2xl font-bold text-brand-primary" data-testid="analytics-halts-total">
            {props.view.preventedHalts.total}
          </p>
          <ul class="mt-2 space-y-1 text-xs text-secondary">
            <For each={props.view.preventedHalts.byLeaf}>
              {leaf => (
                <li class="flex justify-between">
                  <span>{leaf.label}</span>
                  <span class="font-mono">{leaf.value}</span>
                </li>
              )}
            </For>
          </ul>
        </section>

        {/* Agent wait time */}
        <section class={card} data-testid="analytics-wait-time">
          <h2 class={heading}>{format(t`Agent wait time`)}</h2>
          <p class="text-2xl font-bold text-heading">{msLabel(props.view.waitTime.totalMs)}</p>
          <ul class="mt-2 space-y-1 text-xs text-secondary">
            <For each={props.view.waitTime.byCategory}>
              {cat => (
                <li class="flex justify-between">
                  <span>{cat.label}</span>
                  <span class="font-mono">{msLabel(cat.value)}</span>
                </li>
              )}
            </For>
          </ul>
        </section>

        {/* CPU / IO */}
        <section class={card} data-testid="analytics-cpu-io">
          <h2 class={heading}>{format(t`CPU / IO ratio`)}</h2>
          <p class="text-2xl font-bold text-heading" data-testid="analytics-cpu-io-ratio">
            <Show when={props.view.cpuIo.cpuToIoRatio !== null} fallback="—">
              {props.view.cpuIo.cpuToIoRatio!.toFixed(2)}
            </Show>
          </p>
          <ul class="mt-2 space-y-1 text-xs text-secondary">
            <For each={props.view.cpuIo.byCommand}>
              {row => (
                <li class="flex justify-between">
                  <span dir="ltr">{row.command}</span>
                  <span class="font-mono">
                    {(() => {
                      const cpuTime = String(row.cpuTimeUs);
                      const io = String(row.ioBytes);
                      return format(
                        t({
                          comment: 'cpuTime: CPU time in microseconds; io: bytes read and written',
                        })`${cpuTime}µs · ${io}B`,
                      );
                    })()}
                  </span>
                </li>
              )}
            </For>
          </ul>
        </section>

        {/* Models used */}
        <section class={card} data-testid="analytics-models">
          <h2 class={heading}>{format(t`Models used`)}</h2>
          <ul class="space-y-1 text-xs text-secondary">
            <For each={props.view.models}>
              {model => (
                <li class="flex justify-between">
                  <span class="font-mono" dir="ltr">
                    {model.label}
                  </span>
                  <span class="font-mono">{model.value}</span>
                </li>
              )}
            </For>
          </ul>
        </section>

        {/* Tokens */}
        <section class={card} data-testid="analytics-tokens">
          <h2 class={heading}>{format(t`Tokens`)}</h2>
          <p class="text-2xl font-bold text-heading" data-testid="analytics-tokens-total">
            {props.view.tokens.total}
          </p>
          <ul class="mt-2 space-y-1 text-xs text-secondary">
            <li class="flex justify-between">
              <span>{inputTokensLabel()}</span>
              <span class="font-mono">{props.view.tokens.input}</span>
            </li>
            <li class="flex justify-between">
              <span>{outputTokensLabel()}</span>
              <span class="font-mono">{props.view.tokens.output}</span>
            </li>
            <li class="flex justify-between">
              <span>{cachedTokensLabel()}</span>
              <span class="font-mono">{props.view.tokens.cached}</span>
            </li>
          </ul>
        </section>

        {/* Snapshots + disk footprint */}
        <section class={card} data-testid="analytics-snapshots">
          <h2 class={heading}>{format(t`Changes recorded`)}</h2>
          <p class="text-2xl font-bold text-heading">{props.view.snapshots.snapshotCount}</p>
          <p class="mt-1 text-xs text-secondary">
            {(() => {
              const onDisk = formatSnapshotSize(props.view.snapshots.totalNominalBytes);
              const reclaimable = formatSnapshotSize(props.view.snapshots.totalReclaimableBytes);
              return format(
                t({
                  comment:
                    'onDisk: the size the recorded changes take on disk; reclaimable: the size that can be freed (both like "1.2 GB")',
                })`${onDisk} on disk · ${reclaimable} reclaimable`,
              );
            })()}
          </p>
        </section>
      </div>

      {/* Context-size heatmap per role */}
      <section class={card} data-testid="analytics-context-heatmap">
        <h2 class={heading}>{format(t`Context-size heatmap (role × time)`)}</h2>
        <Show
          when={props.view.contextHeatmap.roles.length > 0}
          fallback={
            <p class="text-xs text-muted">{format(t`No context-occupancy samples in scope.`)}</p>
          }
        >
          <div class="space-y-2">
            <For each={props.view.contextHeatmap.roles}>
              {role => (
                <div class="flex items-center gap-2" data-testid={`analytics-heatmap-role-${role}`}>
                  <span class="w-32 flex-shrink-0 font-mono text-xs text-secondary" dir="ltr">
                    {role}
                  </span>
                  <div class="flex flex-wrap gap-1">
                    <For each={cellsForRole(props.view.contextHeatmap, role)}>
                      {cell => (
                        <span
                          class="inline-block h-4 w-4 rounded-sm"
                          data-testid="analytics-heatmap-cell"
                          data-role={cell.role}
                          data-time-bucket={cell.timeBucket}
                          title={(() => {
                            const bucket = String(cell.timeBucket);
                            const occupancy = cell.occupancy.toFixed(2);
                            return format(
                              t({
                                comment:
                                  'bucket: seconds since the start (t+ is "time plus"); occupancy: the context window share, 0.00 to 1.00',
                              })`t+${bucket}s · occupancy ${occupancy}`,
                            );
                          })()}
                          style={{
                            'background-color': `color-mix(in oklab, var(--brand-primary) ${(intensity(cell.occupancy) * 100).toFixed(1)}%, transparent)`,
                          }}
                        />
                      )}
                    </For>
                  </div>
                </div>
              )}
            </For>
          </div>
        </Show>
      </section>

      {/* Activity + human response */}
      <section class={card} data-testid="analytics-activity">
        <h2 class={heading}>{format(t`Session activity`)}</h2>
        <div class="grid grid-cols-2 gap-2 text-xs text-secondary md:grid-cols-4">
          <div>
            <div class="text-muted">{format(t`Non-idle`)}</div>
            <div class="font-mono text-heading">{msLabel(props.view.activity.nonIdleMs)}</div>
          </div>
          <div>
            <div class="text-muted">{format(t`Avg turn`)}</div>
            <div class="font-mono text-heading">{optionalMs(props.view.activity.avgTurnMs)}</div>
          </div>
          <div>
            <div class="text-muted">{format(t`Avg idle`)}</div>
            <div class="font-mono text-heading">{optionalMs(props.view.activity.avgIdleMs)}</div>
          </div>
          <div>
            <div class="text-muted">{format(t`Avg human response`)}</div>
            <div class="font-mono text-heading">
              {optionalMs(props.view.humanResponse.avgResponseMs)}
            </div>
          </div>
        </div>
      </section>
    </div>
  );
};
