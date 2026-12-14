/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * CommercialAnalyticsSections component (Platform-Analytics PM2).
 *
 * Renders the commercial (platform-only) metric sections appended to the global
 * Analytics screen: per-user token totals (scoped to a selected user),
 * equivalent API-rate cost per subscription (with its per-model token table +
 * aggregates), per-user session-activity breakdowns, and average concurrent
 * sessions per user. Per `platform/specs/Platform-Analytics.md`.
 *
 * Pure view: all semantic state comes from the `commercial-analytics-view-vm`
 * ViewModel (`buildCommercialAnalyticsView`); this component only maps that state
 * to layout + styling. It is rendered ONLY on the commercial deployment — the
 * caller wraps it in the `commercialAnalytics` platform-capability guard, so it
 * is absent in open-source deployments.
 */

import { modelLabel } from '../../lib/model-display-name.js';
import { For, Show, createMemo, createSignal } from 'solid-js';

import {
  userTokenTotal,
  type CommercialAnalyticsView,
} from '../../viewmodel/commercial-analytics-view-vm.js';
import { format, t } from '../../l10n';
import {
  cachedTokensLabel,
  inputTokensLabel,
  msLabel,
  outputTokensLabel,
} from './AnalyticsScreen.jsx';

export interface CommercialAnalyticsSectionsProps {
  /** The derived commercial view (from `buildCommercialAnalyticsView`). */
  view: CommercialAnalyticsView;
}

const card = 'rounded-xl border border-bdr-subtle bg-surface-card p-4';
const heading = 'mb-2 text-sm font-semibold text-heading';

/** Micro-USD → `$x.xx` display string. */
function formatUsd(micros: number): string {
  return `$${(micros / 1_000_000).toFixed(2)}`;
}

export const CommercialAnalyticsSections = (props: CommercialAnalyticsSectionsProps) => {
  // Per-user token panel scoped to a selected user. Defaults to the top user.
  const [selectedUser, setSelectedUser] = createSignal<string | undefined>(undefined);
  const activeUserId = createMemo(() => selectedUser() ?? props.view.perUserTokens[0]?.userId);
  const activeUser = createMemo(() => {
    const id = activeUserId();
    return id ? userTokenTotal(props.view, id) : undefined;
  });

  return (
    <div class="flex flex-col gap-4" data-testid="commercial-analytics">
      <h2 class="text-base font-bold text-heading">{format(t`Commercial analytics`)}</h2>

      <div class="grid grid-cols-1 gap-4 md:grid-cols-2 xl:grid-cols-3">
        {/* Per-user token totals — scoped to a selected user. */}
        <section class={card} data-testid="commercial-per-user-tokens">
          <div class="mb-2 flex items-center justify-between">
            <h3 class={heading}>{format(t`Tokens per user`)}</h3>
            <select
              class="rounded-lg bg-surface-hover px-2 py-1 font-mono text-xs text-heading"
              data-testid="commercial-per-user-tokens-select"
              value={activeUserId() ?? ''}
              onChange={e => setSelectedUser(e.currentTarget.value)}
            >
              <For each={props.view.perUserTokens}>
                {u => <option value={u.userId}>{u.displayName}</option>}
              </For>
            </select>
          </div>
          <Show
            when={activeUser()}
            fallback={
              <p class="text-xs text-muted">{format(t`No per-user token data in scope.`)}</p>
            }
          >
            <p
              class="text-2xl font-bold text-heading"
              data-testid="commercial-per-user-tokens-total"
            >
              {activeUser()!.total}
            </p>
            <ul class="mt-2 space-y-1 text-xs text-secondary">
              <li class="flex justify-between">
                <span>{inputTokensLabel()}</span>
                <span class="font-mono">{activeUser()!.input}</span>
              </li>
              <li class="flex justify-between">
                <span>{outputTokensLabel()}</span>
                <span class="font-mono">{activeUser()!.output}</span>
              </li>
              <li class="flex justify-between">
                <span>{cachedTokensLabel()}</span>
                <span class="font-mono">{activeUser()!.cached}</span>
              </li>
            </ul>
          </Show>
        </section>

        {/* Average concurrent sessions per user. */}
        <section class={card} data-testid="commercial-concurrency">
          <h3 class={heading}>{format(t`Avg concurrent sessions / user`)}</h3>
          <ul class="space-y-1 text-xs text-secondary">
            <For
              each={props.view.perUserConcurrency}
              fallback={<li class="text-muted">{format(t`No concurrency data in scope.`)}</li>}
            >
              {c => (
                <li class="flex justify-between" data-testid="commercial-concurrency-row">
                  <span>{c.displayName}</span>
                  <span class="font-mono">{c.avgConcurrentSessions.toFixed(2)}</span>
                </li>
              )}
            </For>
          </ul>
        </section>

        {/* Equivalent-cost aggregates (global + per provider). */}
        <section class={card} data-testid="commercial-cost-aggregates">
          <h3 class={heading}>{format(t`Equivalent API-rate cost`)}</h3>
          <p class="text-2xl font-bold text-brand-primary" data-testid="commercial-cost-global">
            {formatUsd(props.view.equivalentCost.globalCostMicrosUsd)}
          </p>
          <p class="mt-1 text-xs text-muted">
            {(() => {
              // A string, not a number: MessageFormat 2 would group its digits.
              const tokens = String(props.view.equivalentCost.globalTokens);
              return format(t({ comment: 'tokens: a number of tokens' })`${tokens} tokens served`);
            })()}
          </p>
          <ul class="mt-2 space-y-1 text-xs text-secondary">
            <For each={props.view.equivalentCost.perProviderCostMicrosUsd}>
              {p => (
                <li class="flex justify-between" data-testid="commercial-cost-provider-row">
                  <span class="font-mono" dir="ltr">
                    {p.label}
                  </span>
                  <span class="font-mono">{formatUsd(p.micros)}</span>
                </li>
              )}
            </For>
          </ul>
        </section>
      </div>

      {/* Per-subscription equivalent cost with its per-model token table. */}
      <section class={card} data-testid="commercial-per-subscription">
        <h3 class={heading}>{format(t`Cost per subscription`)}</h3>
        <div class="space-y-4">
          <For
            each={props.view.equivalentCost.perSubscription}
            fallback={
              <p class="text-xs text-muted">{format(t`No served-token facts in scope.`)}</p>
            }
          >
            {sub => (
              <div data-testid="commercial-subscription" data-account={sub.account}>
                <div class="mb-1 flex items-center justify-between">
                  <span class="font-mono text-xs text-heading" dir="ltr">
                    {sub.account}
                  </span>
                  <span class="font-mono text-xs text-brand-primary">
                    {formatUsd(sub.totalCostMicrosUsd)}
                  </span>
                </div>
                <table class="w-full text-xs text-secondary">
                  <thead>
                    <tr class="text-muted">
                      <th class="text-start font-normal">
                        {format(t({ ctx: 'column header' })`model`)}
                      </th>
                      <th class="text-end font-normal">{inputTokensLabel()}</th>
                      <th class="text-end font-normal">{outputTokensLabel()}</th>
                      <th class="text-end font-normal">{cachedTokensLabel()}</th>
                      <th class="text-end font-normal">
                        {format(t({ ctx: 'column header' })`cost`)}
                      </th>
                    </tr>
                  </thead>
                  <tbody>
                    <For each={sub.models}>
                      {m => (
                        <tr data-testid="commercial-model-row" data-model={m.model}>
                          <td title={m.model}>{modelLabel(m.model)}</td>
                          <td class="text-end font-mono">{m.tokens.input}</td>
                          <td class="text-end font-mono">{m.tokens.output}</td>
                          <td class="text-end font-mono">{m.tokens.cached}</td>
                          <td class="text-end font-mono" data-testid="commercial-model-cost">
                            {m.costMicrosUsd !== null
                              ? formatUsd(m.costMicrosUsd)
                              : format(t`unpriced`)}
                          </td>
                        </tr>
                      )}
                    </For>
                  </tbody>
                </table>
              </div>
            )}
          </For>
        </div>
      </section>

      {/* Per-user session-activity breakdowns. */}
      <section class={card} data-testid="commercial-per-user-activity">
        <h3 class={heading}>{format(t`Session activity per user`)}</h3>
        <table class="w-full text-xs text-secondary">
          <thead>
            <tr class="text-muted">
              <th class="text-start font-normal">{format(t({ ctx: 'column header' })`user`)}</th>
              <th class="text-end font-normal">{format(t`avg non-idle`)}</th>
              <th class="text-end font-normal">{format(t`avg turn`)}</th>
              <th class="text-end font-normal">{format(t`avg idle`)}</th>
              <th class="text-end font-normal">{format(t`avg human response`)}</th>
            </tr>
          </thead>
          <tbody>
            <For
              each={props.view.perUserActivity}
              fallback={
                <tr>
                  <td class="text-muted" colspan="5">
                    {format(t`No per-user activity in scope.`)}
                  </td>
                </tr>
              }
            >
              {a => (
                <tr data-testid="commercial-activity-row" data-user={a.userId}>
                  <td class="font-mono">{a.displayName}</td>
                  <td class="text-end font-mono">{formatMs(a.avgNonIdleMs)}</td>
                  <td class="text-end font-mono">{formatMs(a.avgTurnMs)}</td>
                  <td class="text-end font-mono">{formatMs(a.avgIdleMs)}</td>
                  <td class="text-end font-mono">{formatMs(a.avgHumanResponseMs)}</td>
                </tr>
              )}
            </For>
          </tbody>
        </table>
      </section>
    </div>
  );
};

/** Milliseconds → `x ms` display, or an em-dash when unmeasured (null). */
function formatMs(ms: number | null): string {
  return ms !== null ? msLabel(Math.round(ms)) : '—';
}
