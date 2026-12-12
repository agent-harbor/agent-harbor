/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * UsageChart Component
 *
 * Displays usage statistics for a tenant with visual charts.
 * Uses SVG for simple chart rendering (no external chart library dependency).
 *
 * Note: For production use with complex charts, consider using a library
 * like solid-chartjs or uplot for SolidJS.
 */

import { createSignal, Show, onMount } from 'solid-js';
import type { UsageStats, Quotas } from '~/services/admin/types';
import { AdminApiError } from '~/services/admin/api';
import { formatBytes } from '@agent-harbor/webui-shared/lib/pipe-bytes';
import { SESSION_CARD_SURFACE } from '@agent-harbor/webui-shared/components/task-feed/session/SessionCardView';
import { format, t, tn, verbatim, type Msg } from '@agent-harbor/webui-shared/l10n';
import { useAdminApi } from '~/services/admin/context';

export interface UsageChartProps {
  /** Tenant ID */
  tenantId: string;
  /** Initial usage data (for SSR) */
  initialUsageData?: UsageStats;
  /** Initial quotas data (for SSR) */
  initialQuotasData?: Quotas;
}

/**
 * Format large numbers with commas.
 */
function formatNumber(num: number): string {
  return num.toLocaleString('en-US');
}

/**
 * Calculate percentage (capped at 100).
 */
function calculatePercentage(used: number, limit: number | undefined): number {
  if (!limit) return 0; // Unlimited
  return Math.min((used / limit) * 100, 100);
}

/**
 * Get color class based on percentage.
 */
function getProgressColor(percentage: number): string {
  if (percentage >= 90) return 'bg-status-error';
  if (percentage >= 70) return 'bg-status-waiting';
  return 'bg-brand';
}

/**
 * Simple bar chart component using SVG.
 */
function ProgressBar(props: { value: number; max: number | undefined; label: Msg }) {
  const percentage = () => (props.max ? calculatePercentage(props.value, props.max) : 0);
  const colorClass = () => getProgressColor(percentage());
  const isUnlimited = () => !props.max;
  /** "42.0% used": the share of the quota consumed. */
  const usedLabel = () => {
    const percent = percentage().toFixed(1);
    return format(
      t({ comment: 'percent is a number with one decimal, e.g. 42.0' })`${percent}% used`,
    );
  };

  return (
    <div class="space-y-2">
      <div class="flex items-center justify-between text-sm">
        <span class="font-medium text-primary">{format(props.label)}</span>
        <span class="text-secondary">
          {formatNumber(props.value)}
          {isUnlimited() ? '' : ` / ${formatNumber(props.max!)}`}
          {isUnlimited() && <span class="ms-1 text-xs">{format(t`(Unlimited)`)}</span>}
        </span>
      </div>
      <div class="h-3 w-full overflow-hidden rounded-full bg-surface-hover">
        <Show when={!isUnlimited()}>
          <div
            class={`h-full rounded-full transition-all duration-slow ${colorClass()}`}
            style={{ width: `${percentage()}%` }}
          />
        </Show>
        <Show when={isUnlimited()}>
          <div class="h-full w-full bg-surface-hover" />
        </Show>
      </div>
      <Show when={!isUnlimited()}>
        <div class="text-xs text-secondary">
          {usedLabel()}
          {percentage() >= 90 && (
            <span class="ms-2 font-medium text-status-error-text">{format(t`Near limit!`)}</span>
          )}
        </div>
      </Show>
    </div>
  );
}

/**
 * Stat card component.
 */
function StatCard(props: {
  title: Msg;
  value: string | number;
  subtitle?: Msg;
  icon: 'requests' | 'storage' | 'sessions' | 'executors';
  trend?: 'up' | 'down' | 'stable';
}) {
  const iconPaths: Record<string, string> = {
    requests: 'M13 10V3L4 14h7v7l9-11h-7z',
    storage:
      'M4 7v10c0 2.21 3.582 4 8 4s8-1.79 8-4V7M4 7c0 2.21 3.582 4 8 4s8-1.79 8-4M4 7c0-2.21 3.582-4 8-4s8 1.79 8 4m0 5c0 2.21-3.582 4-8 4s-8-1.79-8-4',
    sessions:
      'M12 4.354a4 4 0 110 5.292M15 21H3v-1a6 6 0 0112 0v1zm0 0h6v-1a6 6 0 00-9-5.197M13 7a4 4 0 11-8 0 4 4 0 018 0z',
    executors:
      'M9 3v2m6-2v2M9 19v2m6-2v2M5 9H3m2 6H3m18-6h-2m2 6h-2M7 19h10a2 2 0 002-2V7a2 2 0 00-2-2H7a2 2 0 00-2 2v10a2 2 0 002 2zM9 9h6v6H9V9z',
  };

  const iconColors: Record<string, string> = {
    requests: 'bg-brand/20 text-brand',
    storage: 'bg-status-queued-bg text-status-queued-text',
    sessions: 'bg-status-success-bg text-status-success-text',
    executors: 'bg-status-warning-bg text-status-warning-text',
  };

  return (
    <div class={`rounded-lg border ${SESSION_CARD_SURFACE} p-6`}>
      <div class="flex items-center">
        <div
          class={`flex h-12 w-12 items-center justify-center rounded-lg ${iconColors[props.icon]}`}
        >
          <svg class="h-6 w-6" fill="none" stroke="currentColor" viewBox="0 0 24 24">
            <path
              stroke-linecap="round"
              stroke-linejoin="round"
              stroke-width="2"
              d={iconPaths[props.icon]}
            />
          </svg>
        </div>
        <div class="ms-4 flex-1">
          <p class="text-sm font-medium text-secondary">{format(props.title)}</p>
          <p class="text-2xl font-semibold text-heading">{props.value}</p>
          <Show when={props.subtitle}>
            {subtitle => <p class="text-xs text-secondary">{format(subtitle())}</p>}
          </Show>
        </div>
      </div>
    </div>
  );
}

export function UsageChart(props: UsageChartProps) {
  const api = useAdminApi();
  const [usage, setUsage] = createSignal<UsageStats | null>(props.initialUsageData ?? null);
  const [quotas, setQuotas] = createSignal<Quotas | null>(props.initialQuotasData ?? null);
  const [loading, setLoading] = createSignal(!props.initialUsageData);
  // A message, formatted when shown; the API's own error text is carried verbatim.
  const [error, setError] = createSignal<Msg | null>(null);

  /**
   * Fetch usage and quotas data.
   */
  async function fetchData() {
    setLoading(true);
    setError(null);

    try {
      const [usageData, quotasData] = await Promise.all([
        api.getUsageStats(props.tenantId),
        api.getQuotas(props.tenantId),
      ]);

      setUsage(usageData);
      setQuotas(quotasData);
    } catch (err) {
      console.error('Failed to fetch usage data:', err);
      if (err instanceof AdminApiError) {
        setError(verbatim(err.message));
      } else {
        setError(err instanceof Error ? verbatim(err.message) : t`Failed to load usage data`);
      }
    } finally {
      setLoading(false);
    }
  }

  // Load data on mount
  onMount(() => {
    if (!props.initialUsageData) {
      void fetchData();
    }
  });

  /**
   * Refresh data.
   */
  function handleRefresh() {
    void fetchData();
  }

  /**
   * Format the computed_at timestamp.
   */
  function formatComputedAt(isoString: string): string {
    try {
      const date = new Date(isoString);
      const now = new Date();
      const diffMs = now.getTime() - date.getTime();
      const diffMins = Math.floor(diffMs / 60000);

      if (diffMins < 1) return format(t`Just now`);
      if (diffMins < 60) {
        const count = diffMins;
        return format(tn('{$count} minute ago', '{$count} minutes ago', { count }));
      }

      return date.toLocaleString('en-US', {
        month: 'short',
        day: 'numeric',
        hour: '2-digit',
        minute: '2-digit',
      });
    } catch {
      return isoString;
    }
  }

  /** "Last updated: 3 minutes ago" under the heading. */
  function lastUpdatedLabel(): string {
    const current = usage();
    if (!current) return '';
    const when = formatComputedAt(current.computed_at);
    return format(t({ comment: 'when is a relative time or a date' })`Last updated: ${when}`);
  }

  return (
    <div class="space-y-6">
      {/* Header */}
      <div class="flex items-center justify-between">
        <div>
          <h2 class="text-lg font-medium text-heading">{format(t`Usage Analytics`)}</h2>
          <Show when={usage()}>
            <p class="mt-1 text-sm text-secondary">{lastUpdatedLabel()}</p>
          </Show>
        </div>
        <button
          onClick={handleRefresh}
          disabled={loading()}
          class="inline-flex items-center rounded-md border border-bdr bg-surface-overlay px-4 py-2 text-sm font-medium text-primary hover:bg-surface-hover disabled:opacity-50"
        >
          <svg
            class={`me-2 h-4 w-4 ${loading() ? 'animate-spin' : ''}`}
            fill="none"
            stroke="currentColor"
            viewBox="0 0 24 24"
          >
            <path
              stroke-linecap="round"
              stroke-linejoin="round"
              stroke-width="2"
              d="M4 4v5h.582m15.356 2A8.001 8.001 0 004.582 9m0 0H9m11 11v-5h-.581m0 0a8.003 8.003 0 01-15.357-2m15.357 2H15"
            />
          </svg>
          {format(t({ ctx: 'verb' })`Refresh`)}
        </button>
      </div>

      {/* Error Message */}
      <Show when={error()}>
        {message => (
          <div
            class="rounded-lg border border-status-error/30 bg-status-error-bg p-4 text-sm text-status-error-text"
            role="alert"
          >
            {format(message())}
          </div>
        )}
      </Show>

      {/* Loading State */}
      <Show when={loading()}>
        <div class="flex items-center justify-center py-12">
          <div class="h-8 w-8 animate-spin rounded-full border-4 border-brand border-t-transparent" />
          <span class="ms-2 text-secondary">{format(t`Loading usage data...`)}</span>
        </div>
      </Show>

      {/* Usage Stats */}
      <Show when={!loading() && usage()}>
        {currentUsage => (
          <div class="space-y-6">
            {/* Stat Cards */}
            <div class="grid grid-cols-1 gap-4 sm:grid-cols-2 lg:grid-cols-4">
              <StatCard
                title={t`Requests Today`}
                value={formatNumber(currentUsage().requests_today)}
                subtitle={t`API calls (UTC day)`}
                icon="requests"
              />
              <StatCard
                title={t`Storage Used`}
                value={formatBytes(currentUsage().storage_bytes_used)}
                subtitle={t`Total data stored`}
                icon="storage"
              />
              <StatCard
                title={t`Active Sessions`}
                value={currentUsage().active_sessions}
                subtitle={t`Currently running`}
                icon="sessions"
              />
              <StatCard
                title={t`Executors`}
                value={currentUsage().executor_count}
                subtitle={t`Total instances`}
                icon="executors"
              />
            </div>

            {/* Quota Progress Bars */}
            <div class={`rounded-lg border ${SESSION_CARD_SURFACE} p-6`}>
              <h3 class="mb-4 text-sm font-medium text-heading">{format(t`Quota Usage`)}</h3>
              <div class="space-y-6">
                <ProgressBar
                  label={t`Daily Requests`}
                  value={currentUsage().requests_today}
                  max={quotas()?.max_requests_per_day}
                />
                <ProgressBar
                  label={t`Storage`}
                  value={currentUsage().storage_bytes_used}
                  max={quotas()?.max_storage_bytes}
                />
                <ProgressBar
                  label={t`Concurrent Sessions`}
                  value={currentUsage().active_sessions}
                  max={quotas()?.max_concurrent_sessions}
                />
                <ProgressBar
                  label={t`Executors`}
                  value={currentUsage().executor_count}
                  max={quotas()?.max_executors}
                />
              </div>
            </div>

            {/* Historical Chart Placeholder */}
            <div class={`rounded-lg border ${SESSION_CARD_SURFACE} p-6`}>
              <h3 class="mb-4 text-sm font-medium text-heading">
                {format(t`Usage Trend (Last 7 Days)`)}
              </h3>
              <div class="flex h-48 items-center justify-center rounded-lg bg-surface-hover">
                <div class="text-center text-secondary">
                  <svg
                    class="mx-auto h-12 w-12 text-secondary"
                    fill="none"
                    stroke="currentColor"
                    viewBox="0 0 24 24"
                  >
                    <path
                      stroke-linecap="round"
                      stroke-linejoin="round"
                      stroke-width="2"
                      d="M9 19v-6a2 2 0 00-2-2H5a2 2 0 00-2 2v6a2 2 0 002 2h2a2 2 0 002-2zm0 0V9a2 2 0 012-2h2a2 2 0 012 2v10m-6 0a2 2 0 002 2h2a2 2 0 002-2m0 0V5a2 2 0 012-2h2a2 2 0 012 2v14a2 2 0 01-2 2h-2a2 2 0 01-2-2z"
                    />
                  </svg>
                  <p class="mt-2 text-sm">
                    {format(
                      t`Historical usage data will be available once the backend tracking is implemented.`,
                    )}
                  </p>
                </div>
              </div>
            </div>

            {/* Raw Data Table */}
            <div class={`rounded-lg border ${SESSION_CARD_SURFACE} p-6`}>
              <h3 class="mb-4 text-sm font-medium text-heading">{format(t`Raw Statistics`)}</h3>
              <dl class="grid grid-cols-1 gap-4 sm:grid-cols-2">
                <div class="rounded-lg bg-surface-hover p-4">
                  <dt class="text-sm font-medium text-secondary">{format(t`Tenant ID`)}</dt>
                  <dd class="mt-1 font-mono text-sm text-heading" dir="ltr">
                    {currentUsage().tenant_id}
                  </dd>
                </div>
                <div class="rounded-lg bg-surface-hover p-4">
                  <dt class="text-sm font-medium text-secondary">{format(t`Data Freshness`)}</dt>
                  <dd class="mt-1 text-sm text-heading">
                    {formatComputedAt(currentUsage().computed_at)}
                  </dd>
                </div>
                <div class="rounded-lg bg-surface-hover p-4">
                  <dt class="text-sm font-medium text-secondary">{format(t`Storage (Bytes)`)}</dt>
                  <dd class="mt-1 font-mono text-sm text-heading">
                    {currentUsage().storage_bytes_used.toLocaleString()}
                  </dd>
                </div>
                <div class="rounded-lg bg-surface-hover p-4">
                  <dt class="text-sm font-medium text-secondary">
                    {format(t`API Requests (Today)`)}
                  </dt>
                  <dd class="mt-1 font-mono text-sm text-heading">
                    {currentUsage().requests_today.toLocaleString()}
                  </dd>
                </div>
              </dl>
            </div>
          </div>
        )}
      </Show>
    </div>
  );
}
