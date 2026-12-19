/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * PortalDashboard Component
 *
 * Displays an overview of the current tenant's resources and usage.
 * Shows key metrics, quick links, and usage summary for the tenant portal.
 */

import { createResource, Show, Suspense } from 'solid-js';
import { format, t, type Msg } from '@agent-harbor/webui-shared/l10n';
import { A } from '@solidjs/router';
import type { PortalDashboardSummary } from '~/services/portal/types';
import { formatBytes } from '@agent-harbor/webui-shared/lib/pipe-bytes';
import { SESSION_CARD_SURFACE } from '@agent-harbor/webui-shared/components/task-feed/session/SessionCardView';
import { usePortalApi } from '~/services/portal/context';

export interface PortalDashboardProps {
  /** Initial dashboard data (for SSR) */
  initialData?: PortalDashboardSummary;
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
  if (!limit) return 0;
  return Math.min((used / limit) * 100, 100);
}

/**
 * Get color class based on percentage.
 */
function getProgressColor(percentage: number): string {
  if (percentage >= 90) return 'bg-status-error';
  if (percentage >= 70) return 'bg-status-warning';
  return 'bg-brand';
}

/**
 * Stat card component for the dashboard.
 */
function StatCard(props: {
  title: Msg;
  value: string | number;
  subtitle?: Msg;
  icon: string;
  color: string;
}) {
  return (
    <div class={`overflow-hidden rounded-lg border ${SESSION_CARD_SURFACE} px-4 py-5 sm:p-6`}>
      <div class="flex items-center">
        <div class={`flex-shrink-0 rounded-md p-3 ${props.color}`}>
          <svg class="h-6 w-6 text-heading" fill="none" stroke="currentColor" viewBox="0 0 24 24">
            <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d={props.icon} />
          </svg>
        </div>
        <div class="ms-5 w-0 flex-1">
          <dl>
            <dt class="truncate text-sm font-medium text-muted">{format(props.title)}</dt>
            <dd class="flex items-baseline">
              <div class="text-2xl font-semibold text-heading">{props.value}</div>
            </dd>
            <Show when={props.subtitle}>
              {subtitle => <dd class="text-xs text-muted">{format(subtitle())}</dd>}
            </Show>
          </dl>
        </div>
      </div>
    </div>
  );
}

/**
 * Quick action card component.
 */
function QuickAction(props: { title: Msg; description: Msg; href: string; icon: string }) {
  return (
    <A
      href={props.href}
      class={`group relative flex items-center space-x-3 rounded-lg border ${SESSION_CARD_SURFACE} px-6 py-5 transition-all duration-base hover:bg-surface-hover`}
    >
      <div class="flex-shrink-0">
        <div class="flex h-10 w-10 items-center justify-center rounded-lg bg-brand/15 text-brand group-hover:bg-brand/25">
          <svg class="h-6 w-6" fill="none" stroke="currentColor" viewBox="0 0 24 24">
            <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d={props.icon} />
          </svg>
        </div>
      </div>
      <div class="min-w-0 flex-1">
        <span class="absolute inset-0" aria-hidden="true" />
        <p class="text-sm font-medium text-heading">{format(props.title)}</p>
        <p class="truncate text-sm text-secondary">{format(props.description)}</p>
      </div>
    </A>
  );
}

/**
 * Simple progress bar for quota usage.
 */
function QuotaProgressBar(props: { label: Msg; used: number; limit: number | undefined }) {
  const percentage = () => calculatePercentage(props.used, props.limit);
  const colorClass = () => getProgressColor(percentage());
  const isUnlimited = () => !props.limit;

  return (
    <div class="space-y-1">
      <div class="flex items-center justify-between text-sm">
        <span class="font-medium text-primary">{format(props.label)}</span>
        <span class="text-muted">
          {formatNumber(props.used)}
          {isUnlimited() ? '' : ` / ${formatNumber(props.limit!)}`}
          {isUnlimited() && <span class="ms-1 text-xs">{format(t`(Unlimited)`)}</span>}
        </span>
      </div>
      <div class="h-2 w-full overflow-hidden rounded-full bg-[var(--ring-track)]">
        <Show when={!isUnlimited()}>
          <div
            class={`h-full rounded-full transition-all duration-slow ${colorClass()}`}
            style={{ width: `${percentage()}%` }}
          />
        </Show>
        <Show when={isUnlimited()}>
          <div class="h-full w-full bg-[var(--ring-track)]" />
        </Show>
      </div>
    </div>
  );
}

export function PortalDashboard(props: PortalDashboardProps) {
  const api = usePortalApi();
  /**
   * Fetch dashboard summary data.
   */
  async function fetchDashboardData() {
    try {
      return await api.getDashboardSummary();
    } catch (err) {
      console.error('Failed to fetch dashboard data:', err);
      throw err;
    }
  }

  const [data] = createResource(
    () => (props.initialData ? null : true),
    async () => (props.initialData ? props.initialData : await fetchDashboardData()),
  );

  // If initial data is provided, use it directly
  const dashboardData = () => props.initialData ?? data();

  return (
    <div class="space-y-6">
      {/* Page Header */}
      <div>
        <h2 class="text-xl font-semibold text-heading">{format(t`Tenant overview`)}</h2>
        <p class="mt-1 text-sm text-secondary">
          {format(t`Welcome to your Agent Harbor tenant portal.`)}
        </p>
      </div>

      <Suspense
        fallback={
          <div class="flex items-center justify-center py-12">
            <div class="h-8 w-8 animate-spin rounded-full border-4 border-brand border-t-transparent" />
            <span class="ms-2 text-secondary">{format(t`Loading dashboard...`)}</span>
          </div>
        }
      >
        <Show
          when={!data.error}
          fallback={
            <div
              class="rounded-lg border border-status-error/40 bg-status-error/10 p-4 text-sm text-primary"
              role="alert"
            >
              {format(t`Failed to load dashboard data. Please try again later.`)}
            </div>
          }
        >
          <Show when={dashboardData()}>
            {summary => (
              <>
                {/* Tenant Info Banner */}
                <div class="rounded-lg border border-brand/30 bg-brand/5 p-4">
                  <div class="flex items-center">
                    <div class="flex h-12 w-12 items-center justify-center rounded-full bg-brand/20 text-xl font-bold text-brand">
                      {summary().tenant.name.charAt(0).toUpperCase()}
                    </div>
                    <div class="ms-4">
                      <h2 class="text-lg font-semibold text-brand">{summary().tenant.name}</h2>
                      <p class="text-sm text-brand">
                        <code class="rounded bg-brand/10 px-1 py-0.5" dir="ltr">
                          {summary().tenant.slug}
                        </code>
                      </p>
                    </div>
                  </div>
                </div>

                {/* Stats Grid */}
                <div class="grid grid-cols-1 gap-5 sm:grid-cols-2 lg:grid-cols-4">
                  <StatCard
                    title={t`Requests Today`}
                    value={formatNumber(summary().usage.requests_today)}
                    subtitle={t`API calls (UTC day)`}
                    icon="M13 10V3L4 14h7v7l9-11h-7z"
                    color="bg-brand/15"
                  />
                  <StatCard
                    title={t`Storage Used`}
                    value={formatBytes(summary().usage.storage_bytes_used)}
                    subtitle={t`Total data stored`}
                    icon="M4 7v10c0 2.21 3.582 4 8 4s8-1.79 8-4V7M4 7c0 2.21 3.582 4 8 4s8-1.79 8-4M4 7c0-2.21 3.582-4 8-4s8 1.79 8 4m0 5c0 2.21-3.582 4-8 4s-8-1.79-8-4"
                    color="bg-status-queued-bg"
                  />
                  <StatCard
                    title={t`Active Sessions`}
                    value={summary().usage.active_sessions}
                    subtitle={t`Currently running`}
                    icon="M12 4.354a4 4 0 110 5.292M15 21H3v-1a6 6 0 0112 0v1zm0 0h6v-1a6 6 0 00-9-5.197M13 7a4 4 0 11-8 0 4 4 0 018 0z"
                    color="bg-status-success/10"
                  />
                  <StatCard
                    title={t`API Keys`}
                    value={summary().active_api_keys}
                    subtitle={t`Active keys`}
                    icon="M15 7a2 2 0 012 2m4 0a6 6 0 01-7.743 5.743L11 17H9v2H7v2H4a1 1 0 01-1-1v-2.586a1 1 0 01.293-.707l5.964-5.964A6 6 0 1121 9z"
                    color="bg-status-warning-bg"
                  />
                </div>

                {/* Quota Usage Summary */}
                <div class={`rounded-lg border ${SESSION_CARD_SURFACE} p-6`}>
                  <h3 class="mb-4 text-sm font-medium text-heading">{format(t`Quota Usage`)}</h3>
                  <div class="space-y-4">
                    <QuotaProgressBar
                      label={t`Daily Requests`}
                      used={summary().usage.requests_today}
                      limit={summary().quotas.max_requests_per_day}
                    />
                    <QuotaProgressBar
                      label={t`Storage`}
                      used={summary().usage.storage_bytes_used}
                      limit={summary().quotas.max_storage_bytes}
                    />
                    <QuotaProgressBar
                      label={t`Concurrent Sessions`}
                      used={summary().usage.active_sessions}
                      limit={summary().quotas.max_concurrent_sessions}
                    />
                  </div>
                </div>

                {/* Quick Actions */}
                <div>
                  <h2 class="text-lg font-medium text-heading">{format(t`Quick Actions`)}</h2>
                  <div class="mt-4 grid grid-cols-1 gap-4 sm:grid-cols-2 lg:grid-cols-3">
                    <QuickAction
                      title={t`Manage API Keys`}
                      description={t`Create and manage your API keys`}
                      href="/portal/api-keys"
                      icon="M15 7a2 2 0 012 2m4 0a6 6 0 01-7.743 5.743L11 17H9v2H7v2H4a1 1 0 01-1-1v-2.586a1 1 0 01.293-.707l5.964-5.964A6 6 0 1121 9z"
                    />
                    <QuickAction
                      title={t`View Usage`}
                      description={t`Monitor your resource usage`}
                      href="/portal/usage"
                      icon="M9 19v-6a2 2 0 00-2-2H5a2 2 0 00-2 2v6a2 2 0 002 2h2a2 2 0 002-2zm0 0V9a2 2 0 012-2h2a2 2 0 012 2v10m-6 0a2 2 0 002 2h2a2 2 0 002-2m0 0V5a2 2 0 012-2h2a2 2 0 012 2v14a2 2 0 01-2 2h-2a2 2 0 01-2-2z"
                    />
                    <QuickAction
                      title={t`API Documentation`}
                      description={t`Explore the API endpoints`}
                      href="/portal/docs"
                      icon="M9 12h6m-6 4h6m2 5H7a2 2 0 01-2-2V5a2 2 0 012-2h5.586a1 1 0 01.707.293l5.414 5.414a1 1 0 01.293.707V19a2 2 0 01-2 2z"
                    />
                    <QuickAction
                      title={t`Contact Support`}
                      description={t`Submit a support ticket`}
                      href="/portal/support"
                      icon="M8.228 9c.549-1.165 2.03-2 3.772-2 2.21 0 4 1.343 4 3 0 1.4-1.278 2.575-3.006 2.907-.542.104-.994.54-.994 1.093m0 3h.01M21 12a9 9 0 11-18 0 9 9 0 0118 0z"
                    />
                    <QuickAction
                      title={t`Billing`}
                      description={t`View your billing information`}
                      href="/portal/billing"
                      icon="M3 10h18M7 15h1m4 0h1m-7 4h12a3 3 0 003-3V8a3 3 0 00-3-3H6a3 3 0 00-3 3v8a3 3 0 003 3z"
                    />
                  </div>
                </div>
              </>
            )}
          </Show>
        </Show>
      </Suspense>
    </div>
  );
}
