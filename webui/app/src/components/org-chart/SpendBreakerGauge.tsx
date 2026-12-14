/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Spend & Circuit-Breaker Gauge (Workspace-Templates M6,
 * `specs/Workspace-Templates.md` "Hard Circuit-Breakers" and "Projection
 * Details").
 *
 * Draws the breaker state and one meter per spend window. Spend is drawn only
 * when the projection carries a reading: a window whose spend was not observed
 * shows words ("Spend unobserved") and an empty, hatched track — never a zero
 * fill, which would read as "nothing spent". The `unobserved` breaker state is
 * drawn as a warning, because it cannot be told apart from a tripped breaker.
 */

import { For, Show } from 'solid-js';
import type { WorkspaceOrgChartResponse } from '@agent-harbor/rest-client';
import { format, type Msg, t, tn } from '@agent-harbor/webui-shared/l10n';

import { breakerGauge, type GaugeTone } from '~/viewmodel/org-chart-vm';

const BADGE_CLASS = {
  unlimited: 'bg-surface-hover text-secondary',
  armed: 'chip-success',
  tripped: 'chip-error',
  unobserved: 'chip-warning',
} as const;

const FILL_CLASS: Record<GaugeTone, string> = {
  ok: 'bg-status-success',
  warn: 'bg-status-waiting',
  tripped: 'bg-status-error',
  unobserved: 'bg-transparent',
  'no-ceiling': 'bg-transparent',
};

/** A spend window's name, and the accessible name of its meter. */
const WINDOW_LABEL: Record<'daily' | 'monthly', { name: Msg; meter: Msg }> = {
  daily: {
    name: t({ comment: 'A spend window: the spend of one day.' })`Daily`,
    meter: t`Daily spend`,
  },
  monthly: {
    name: t({ comment: 'A spend window: the spend of one month.' })`Monthly`,
    meter: t`Monthly spend`,
  },
};

export interface SpendBreakerGaugeProps {
  chart: WorkspaceOrgChartResponse;
}

export const SpendBreakerGauge = (props: SpendBreakerGaugeProps) => {
  const gauge = () => breakerGauge(props.chart.circuitBreaker);
  return (
    <section aria-labelledby="spend-heading" data-testid="spend-gauge" class="space-y-3">
      <div class="flex flex-wrap items-center gap-2">
        <h2 id="spend-heading" class="text-lg font-semibold text-heading">
          {format(t`Spend & circuit-breaker`)}
        </h2>
        <span
          class={`chip ${BADGE_CLASS[gauge().state]}`}
          data-testid="breaker-state"
          data-state={gauge().state}
        >
          {gauge().badge}
        </span>
      </div>
      <p
        class="text-sm"
        classList={{
          'text-status-waiting-text': gauge().state === 'unobserved',
          'text-status-error-text': gauge().state === 'tripped',
          'text-secondary': gauge().state !== 'unobserved' && gauge().state !== 'tripped',
        }}
        data-testid="breaker-explanation"
        role={gauge().state === 'unobserved' || gauge().state === 'tripped' ? 'alert' : undefined}
      >
        {gauge().explanation}
      </p>
      <ul class="space-y-2">
        <For each={gauge().windows}>
          {window => (
            <li data-testid={`gauge-${window.window}`} data-tone={window.tone}>
              <div class="flex flex-wrap justify-between gap-2 text-sm">
                <span class="text-heading">{format(WINDOW_LABEL[window.window].name)}</span>
                <span class="text-secondary" data-testid={`gauge-text-${window.window}`}>
                  {window.text}
                </span>
              </div>
              <Show when={window.tone !== 'no-ceiling'}>
                <div
                  class="mt-1 h-2 overflow-hidden rounded bg-surface-hover"
                  classList={{
                    'border border-dashed border-status-waiting/50': window.tone === 'unobserved',
                  }}
                  role={window.percent === undefined ? 'img' : 'progressbar'}
                  aria-label={format(WINDOW_LABEL[window.window].meter)}
                  aria-valuemin={window.percent === undefined ? undefined : 0}
                  aria-valuemax={window.percent === undefined ? undefined : 100}
                  aria-valuenow={
                    window.percent === undefined ? undefined : Math.round(window.percent)
                  }
                  aria-valuetext={window.text}
                >
                  <div
                    class={`h-full ${FILL_CLASS[window.tone]}`}
                    style={{ width: `${window.percent ?? 0}%` }}
                  />
                </div>
              </Show>
            </li>
          )}
        </For>
      </ul>
      <p class="text-xs text-muted" data-testid="breaker-escalation">
        {(() => {
          const escalation = gauge().escalation;
          const count = props.chart.circuitBreaker.minConsensusVendors;
          return format(
            tn(
              '{$escalation}. Needs {$count} independent model family to agree on a consensus answer or promotion.',
              '{$escalation}. Needs {$count} independent model families to agree on a consensus answer or promotion.',
              { count, escalation },
            ),
          );
        })()}
      </p>
      <Show when={!props.chart.liveSources.spendLedger}>
        <p class="text-xs text-muted" data-testid="spend-ledger-note">
          {format(
            t`The spend ledger was not read for this projection, so no spend figure is shown.`,
          )}
        </p>
      </Show>
    </section>
  );
};
