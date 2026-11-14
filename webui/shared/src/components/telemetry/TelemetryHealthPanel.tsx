/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TelemetryHealthPanel component (OpenTelemetry campaign M5).
 *
 * Renders OpenTelemetry export health: the configured `[telemetry.otel]`
 * table (or "not configured" and why it cannot export), dropped-item and
 * stale-process alerts, exported span / metric-point counters and secret-shield
 * redaction totals (overall and per process), and the "Send test export"
 * self-test with its result.
 *
 * Pure view: every label, count and alert comes from the `telemetry-health-vm`
 * ViewModel; polling and the REST calls belong to the host that mounts this
 * panel. Elements carry `data-testid` attributes for tests (see
 * `webui/AGENTS.md`: data attributes, not semantic classes).
 */

import { For, Match, Show, Switch } from 'solid-js';

import {
  formatCount,
  type TelemetryAlert,
  type TelemetryErrorView,
  type TelemetryHealthView,
  type TestExportState,
} from '../../viewmodel/telemetry-health-vm.js';

export interface TelemetryHealthPanelProps {
  /** The latest status view, or null before the first successful read. */
  view: TelemetryHealthView | null;
  /** Why the latest status read failed, or null when it succeeded. */
  statusError: TelemetryErrorView | null;
  /** The self-test lifecycle. */
  testExport: TestExportState;
  /** Requests a self-test. */
  onRunTestExport: () => void;
}

const card = 'rounded-xl border border-bdr bg-surface-overlay p-4';
const heading = 'mb-3 text-sm font-semibold text-heading';
const term = 'text-xs text-secondary';
const value = 'font-mono text-sm text-primary break-all';

const ALERT_TONE: Record<TelemetryAlert['severity'], string> = {
  error: 'border-status-error/40 bg-status-error/10',
  warning: 'border-status-warning/40 bg-status-warning/10',
  info: 'border-bdr bg-surface-hover',
};

function ErrorNotice(props: { error: TelemetryErrorView; testId: string }) {
  return (
    <div
      class="rounded-lg border border-status-error/40 bg-status-error/10 p-3 text-sm"
      role="alert"
      data-testid={props.testId}
      data-status={props.error.status ?? 'network'}
    >
      <p class="font-medium text-status-error">{props.error.title}</p>
      <p class="mt-1 text-primary">{props.error.message}</p>
    </div>
  );
}

function Stat(props: { label: string; value: number; testId: string; warn?: boolean }) {
  return (
    <div class={card} data-testid={props.testId}>
      <p class={term}>{props.label}</p>
      <p
        class="mt-1 text-2xl font-bold"
        classList={{ 'text-status-warning': props.warn === true, 'text-heading': !props.warn }}
      >
        {formatCount(props.value)}
      </p>
    </div>
  );
}

export const TelemetryHealthPanel = (props: TelemetryHealthPanelProps) => {
  const running = () => props.testExport.phase === 'running';

  return (
    <div class="max-w-4xl space-y-6" data-testid="telemetry-health">
      <div>
        <h2 class="text-lg font-bold text-heading">Telemetry</h2>
        <p class="mt-1 text-sm text-secondary">
          OpenTelemetry export health for this installation. Refreshes every few seconds while
          shown.
        </p>
      </div>

      <Show when={props.statusError}>
        {error => <ErrorNotice error={error()} testId="telemetry-status-error" />}
      </Show>

      <Show
        when={props.view}
        fallback={
          <Show when={!props.statusError}>
            <p class="text-sm text-muted" data-testid="telemetry-loading">
              Loading telemetry health…
            </p>
          </Show>
        }
      >
        {view => (
          <>
            {/* Configured table */}
            <section class={card} data-testid="telemetry-configured">
              <h3 class={heading}>Configured export</h3>
              <Switch>
                <Match when={view().configured.kind === 'not-configured'}>
                  <p class="text-sm text-secondary" data-testid="telemetry-not-configured">
                    Not configured. Add a <code class="font-mono">[telemetry.otel]</code> table to
                    the server configuration to export traces and metrics.
                  </p>
                </Match>
                <Match
                  when={(() => {
                    const c = view().configured;
                    return c.kind === 'configured' ? c : undefined;
                  })()}
                >
                  {configured => (
                    <dl class="grid grid-cols-1 gap-x-6 gap-y-3 sm:grid-cols-2">
                      <div>
                        <dt class={term}>Status</dt>
                        <dd class={value} data-testid="telemetry-configured-status">
                          {configured().error !== null
                            ? 'Cannot export'
                            : configured().enabled
                              ? 'Enabled'
                              : 'Disabled'}
                        </dd>
                      </div>
                      <div>
                        <dt class={term}>Preset</dt>
                        <dd class={value} data-testid="telemetry-configured-preset">
                          {configured().preset}
                        </dd>
                      </div>
                      <div>
                        <dt class={term}>Protocol</dt>
                        <dd class={value}>{configured().protocol}</dd>
                      </div>
                      <div>
                        <dt class={term}>Source</dt>
                        <dd class={value}>{configured().source}</dd>
                      </div>
                      <div class="sm:col-span-2">
                        <dt class={term}>Endpoint</dt>
                        <dd class={value} data-testid="telemetry-configured-endpoint">
                          {configured().endpoint}
                        </dd>
                      </div>
                    </dl>
                  )}
                </Match>
              </Switch>
            </section>

            {/* Alerts */}
            <Show when={view().alerts.length > 0}>
              <ul class="space-y-2" data-testid="telemetry-alerts">
                <For each={view().alerts}>
                  {alert => (
                    <li
                      class={`rounded-lg border p-3 text-sm ${ALERT_TONE[alert.severity]}`}
                      role={alert.severity === 'info' ? undefined : 'alert'}
                      data-testid="telemetry-alert"
                      data-kind={alert.kind}
                      data-severity={alert.severity}
                    >
                      <p class="font-medium text-primary">{alert.message}</p>
                      <Show when={alert.drops.length > 0}>
                        <ul class="mt-1 space-y-0.5 text-xs text-secondary">
                          <For each={alert.drops}>
                            {drop => (
                              <li data-testid="telemetry-alert-drop">
                                <span class="font-mono">{drop.countText}</span> {drop.signalLabel} —{' '}
                                {drop.reasonLabel}
                              </li>
                            )}
                          </For>
                        </ul>
                      </Show>
                    </li>
                  )}
                </For>
              </ul>
            </Show>

            {/* Totals */}
            <div class="grid grid-cols-2 gap-4 md:grid-cols-5" data-testid="telemetry-totals">
              <Stat
                label="Active exporters"
                value={view().totals.activeExporters}
                testId="telemetry-total-active"
              />
              <Stat
                label="Spans exported"
                value={view().totals.exportedSpans}
                testId="telemetry-total-spans"
              />
              <Stat
                label="Metric points exported"
                value={view().totals.exportedMetricPoints}
                testId="telemetry-total-metric-points"
              />
              <Stat
                label="Items dropped"
                value={view().totals.droppedItems}
                testId="telemetry-total-dropped"
                warn={view().totals.droppedItems > 0}
              />
              <Stat
                label="Secrets redacted"
                value={view().totals.redactionsApplied}
                testId="telemetry-total-redactions"
              />
            </div>

            {/* Per-process table */}
            <section class="overflow-x-auto rounded-xl border border-bdr bg-surface-overlay">
              <Show
                when={view().processes.length > 0}
                fallback={
                  <p class="p-4 text-sm text-secondary" data-testid="telemetry-no-processes">
                    No process is exporting telemetry.
                  </p>
                }
              >
                <table class="w-full text-sm" data-testid="telemetry-processes">
                  <thead>
                    <tr class="border-b border-bdr text-left text-xs font-medium uppercase text-secondary">
                      <th class="px-4 py-3">Process</th>
                      <th class="px-4 py-3">State</th>
                      <th class="px-4 py-3 text-right">Queue</th>
                      <th class="px-4 py-3 text-right">Spans</th>
                      <th class="px-4 py-3 text-right">Metric points</th>
                      <th class="px-4 py-3 text-right">Dropped</th>
                      <th class="px-4 py-3 text-right">Redactions</th>
                    </tr>
                  </thead>
                  <tbody class="divide-y divide-default/60">
                    <For each={view().processes}>
                      {process => (
                        <tr
                          data-testid="telemetry-process"
                          data-component={process.component}
                          data-state={process.state}
                        >
                          <td class="px-4 py-3">
                            <p class="text-primary">{process.name}</p>
                            <p class="text-xs text-muted">
                              {process.preset} · {process.protocol} · {process.lastReportText}
                            </p>
                          </td>
                          <td
                            class="px-4 py-3"
                            classList={{
                              'text-status-warning': process.isStale,
                              'text-status-success': process.state === 'active',
                              'text-secondary': process.state === 'stopped',
                            }}
                          >
                            {process.stateLabel}
                          </td>
                          <td class="px-4 py-3 text-right font-mono">
                            {formatCount(process.queueDepth)} / {formatCount(process.maxQueueSize)}
                          </td>
                          <td class="px-4 py-3 text-right font-mono">
                            {formatCount(process.exportedSpans)}
                          </td>
                          <td class="px-4 py-3 text-right font-mono">
                            {formatCount(process.exportedMetricPoints)}
                          </td>
                          <td
                            class="px-4 py-3 text-right font-mono"
                            classList={{ 'text-status-warning': process.droppedItems > 0 }}
                          >
                            {formatCount(process.droppedItems)}
                          </td>
                          <td class="px-4 py-3 text-right font-mono">
                            {formatCount(process.redactionsApplied)}
                          </td>
                        </tr>
                      )}
                    </For>
                  </tbody>
                </table>
              </Show>
            </section>
          </>
        )}
      </Show>

      {/* Self-test */}
      <section class={card} data-testid="telemetry-test-export">
        <div class="flex items-center justify-between gap-4">
          <div>
            <h3 class="text-sm font-semibold text-heading">Test export</h3>
            <p class="text-xs text-secondary">
              Sends a canary trace through the configured table and reports what the collector
              accepted.
            </p>
          </div>
          <button
            type="button"
            class="shrink-0 rounded-lg bg-brand-primary px-4 py-2 text-sm font-medium text-black transition-colors hover:bg-brand-primary/80 disabled:cursor-not-allowed disabled:opacity-50"
            disabled={running()}
            aria-busy={running()}
            data-testid="telemetry-test-export-button"
            onClick={() => props.onRunTestExport()}
          >
            {running() ? 'Sending…' : 'Send test export'}
          </button>
        </div>

        <Switch>
          <Match when={props.testExport.phase === 'failed' && props.testExport.error}>
            {error => (
              <div class="mt-3">
                <ErrorNotice error={error()} testId="telemetry-test-export-error" />
              </div>
            )}
          </Match>
          <Match when={props.testExport.phase === 'done' && props.testExport.result}>
            {result => (
              <div
                class="mt-3 space-y-2 text-sm"
                data-testid="telemetry-test-export-result"
                data-ok={result().ok ? 'true' : 'false'}
              >
                <p
                  class="font-medium"
                  classList={{
                    'text-status-success': result().ok,
                    'text-status-error': !result().ok,
                  }}
                >
                  {result().headline}
                </p>
                <ul class="space-y-0.5">
                  <For each={result().checks}>
                    {check => (
                      <li
                        data-testid="telemetry-test-export-check"
                        data-check={check.key}
                        data-passed={check.passed ? 'true' : 'false'}
                        classList={{
                          'text-primary': check.passed,
                          'text-status-error': !check.passed,
                        }}
                      >
                        {check.passed ? '✓' : '✗'} {check.label}
                      </li>
                    )}
                  </For>
                </ul>
                <dl class="grid grid-cols-1 gap-x-6 gap-y-1 text-xs sm:grid-cols-2">
                  <div>
                    <dt class={term}>Trace ID</dt>
                    <dd class="font-mono break-all text-primary">{result().traceId}</dd>
                  </div>
                  <div>
                    <dt class={term}>Endpoint</dt>
                    <dd class="font-mono break-all text-primary">
                      {result().endpoint} ({result().preset})
                    </dd>
                  </div>
                  <div>
                    <dt class={term}>Metric points exported</dt>
                    <dd class="font-mono text-primary">
                      {formatCount(result().exportedMetricPoints)}
                    </dd>
                  </div>
                  <div>
                    <dt class={term}>Canary redactions</dt>
                    <dd class="font-mono text-primary">{formatCount(result().canaryRedactions)}</dd>
                  </div>
                </dl>
              </div>
            )}
          </Match>
        </Switch>
      </section>
    </div>
  );
};
