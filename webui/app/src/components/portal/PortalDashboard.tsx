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
import { A } from '@solidjs/router';
import { portalApiClient } from '~/services/portal/api';
import type { PortalDashboardSummary } from '~/services/portal/types';

export interface PortalDashboardProps {
  /** Initial dashboard data (for SSR) */
  initialData?: PortalDashboardSummary;
}

/**
 * Format bytes to human-readable string.
 */
function formatBytes(bytes: number): string {
  if (bytes === 0) return '0 B';
  const k = 1024;
  const sizes = ['B', 'KB', 'MB', 'GB', 'TB'];
  const i = Math.floor(Math.log(bytes) / Math.log(k));
  return `${parseFloat((bytes / Math.pow(k, i)).toFixed(2))} ${sizes[i]}`;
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
  if (percentage >= 90) return 'bg-red-500';
  if (percentage >= 70) return 'bg-yellow-500';
  return 'bg-brand';
}

/**
 * Stat card component for the dashboard.
 */
function StatCard(props: {
  title: string;
  value: string | number;
  subtitle?: string;
  icon: string;
  color: string;
}) {
  return (
    <div class="overflow-hidden rounded-lg bg-surface-overlay px-4 py-5 shadow-sm hover:shadow-[0_0_15px_rgba(0,255,247,0.06)] transition-all duration-200 sm:p-6">
      <div class="flex items-center">
        <div class={`flex-shrink-0 rounded-md p-3 ${props.color}`}>
          <svg class="h-6 w-6 text-heading" fill="none" stroke="currentColor" viewBox="0 0 24 24">
            <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d={props.icon} />
          </svg>
        </div>
        <div class="ml-5 w-0 flex-1">
          <dl>
            <dt class="truncate text-sm font-medium text-muted">{props.title}</dt>
            <dd class="flex items-baseline">
              <div class="text-2xl font-semibold text-heading">{props.value}</div>
            </dd>
            <Show when={props.subtitle}>
              <dd class="text-xs text-muted">{props.subtitle}</dd>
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
function QuickAction(props: { title: string; description: string; href: string; icon: string }) {
  return (
    <A
      href={props.href}
      class="group relative flex items-center space-x-3 rounded-lg border border-subtle bg-surface-overlay px-6 py-5 shadow-sm hover:border-brand/40 hover:shadow-[0_0_20px_rgba(0,255,247,0.08)] transition-all duration-200"
    >
      <div class="flex-shrink-0">
        <div class="flex h-10 w-10 items-center justify-center rounded-lg bg-brand/80 text-black group-hover:bg-brand">
          <svg class="h-6 w-6" fill="none" stroke="currentColor" viewBox="0 0 24 24">
            <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d={props.icon} />
          </svg>
        </div>
      </div>
      <div class="min-w-0 flex-1">
        <span class="absolute inset-0" aria-hidden="true" />
        <p class="text-sm font-medium text-heading">{props.title}</p>
        <p class="truncate text-sm text-secondary">{props.description}</p>
      </div>
    </A>
  );
}

/**
 * Simple progress bar for quota usage.
 */
function QuotaProgressBar(props: { label: string; used: number; limit: number | undefined }) {
  const percentage = () => calculatePercentage(props.used, props.limit);
  const colorClass = () => getProgressColor(percentage());
  const isUnlimited = () => !props.limit;

  return (
    <div class="space-y-1">
      <div class="flex items-center justify-between text-sm">
        <span class="font-medium text-primary">{props.label}</span>
        <span class="text-muted">
          {formatNumber(props.used)}
          {isUnlimited() ? '' : ` / ${formatNumber(props.limit!)}`}
          {isUnlimited() && <span class="ml-1 text-xs">(Unlimited)</span>}
        </span>
      </div>
      <div class="h-2 w-full overflow-hidden rounded-full bg-surface-hover">
        <Show when={!isUnlimited()}>
          <div
            class={`h-full rounded-full transition-all duration-300 ${colorClass()}`}
            style={{ width: `${percentage()}%` }}
          />
        </Show>
        <Show when={isUnlimited()}>
          <div class="h-full w-full bg-surface-hover" />
        </Show>
      </div>
    </div>
  );
}

export function PortalDashboard(props: PortalDashboardProps) {
  /**
   * Fetch dashboard summary data.
   */
  async function fetchDashboardData() {
    try {
      return await portalApiClient.getDashboardSummary();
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
        <h1 class="text-2xl font-bold text-heading">Dashboard</h1>
        <p class="mt-1 text-sm text-secondary">Welcome to your Agent Harbor tenant portal.</p>
      </div>

      <Suspense
        fallback={
          <div class="flex items-center justify-center py-12">
            <div class="h-8 w-8 animate-spin rounded-full border-4 border-brand border-t-transparent" />
            <span class="ml-2 text-secondary">Loading dashboard...</span>
          </div>
        }
      >
        <Show
          when={!data.error}
          fallback={
            <div
              class="rounded-lg border border-red-500/30 bg-red-900/20 p-4 text-sm text-red-400"
              role="alert"
            >
              Failed to load dashboard data. Please try again later.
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
                    <div class="ml-4">
                      <h2 class="text-lg font-semibold text-brand">{summary().tenant.name}</h2>
                      <p class="text-sm text-brand">
                        <code class="rounded bg-brand/10 px-1 py-0.5">{summary().tenant.slug}</code>
                      </p>
                    </div>
                  </div>
                </div>

                {/* Stats Grid */}
                <div class="grid grid-cols-1 gap-5 sm:grid-cols-2 lg:grid-cols-4">
                  <StatCard
                    title="Requests Today"
                    value={formatNumber(summary().usage.requests_today)}
                    subtitle="API calls (UTC day)"
                    icon="M13 10V3L4 14h7v7l9-11h-7z"
                    color="bg-brand"
                  />
                  <StatCard
                    title="Storage Used"
                    value={formatBytes(summary().usage.storage_bytes_used)}
                    subtitle="Total data stored"
                    icon="M4 7v10c0 2.21 3.582 4 8 4s8-1.79 8-4V7M4 7c0 2.21 3.582 4 8 4s8-1.79 8-4M4 7c0-2.21 3.582-4 8-4s8 1.79 8 4m0 5c0 2.21-3.582 4-8 4s-8-1.79-8-4"
                    color="bg-purple-500"
                  />
                  <StatCard
                    title="Active Sessions"
                    value={summary().usage.active_sessions}
                    subtitle="Currently running"
                    icon="M12 4.354a4 4 0 110 5.292M15 21H3v-1a6 6 0 0112 0v1zm0 0h6v-1a6 6 0 00-9-5.197M13 7a4 4 0 11-8 0 4 4 0 018 0z"
                    color="bg-green-500"
                  />
                  <StatCard
                    title="API Keys"
                    value={summary().active_api_keys}
                    subtitle="Active keys"
                    icon="M15 7a2 2 0 012 2m4 0a6 6 0 01-7.743 5.743L11 17H9v2H7v2H4a1 1 0 01-1-1v-2.586a1 1 0 01.293-.707l5.964-5.964A6 6 0 1121 9z"
                    color="bg-orange-500"
                  />
                </div>

                {/* Quota Usage Summary */}
                <div class="rounded-lg border border-subtle bg-surface-overlay p-6 shadow-sm">
                  <h3 class="mb-4 text-sm font-medium text-heading">Quota Usage</h3>
                  <div class="space-y-4">
                    <QuotaProgressBar
                      label="Daily Requests"
                      used={summary().usage.requests_today}
                      limit={summary().quotas.max_requests_per_day}
                    />
                    <QuotaProgressBar
                      label="Storage"
                      used={summary().usage.storage_bytes_used}
                      limit={summary().quotas.max_storage_bytes}
                    />
                    <QuotaProgressBar
                      label="Concurrent Sessions"
                      used={summary().usage.active_sessions}
                      limit={summary().quotas.max_concurrent_sessions}
                    />
                  </div>
                </div>

                {/* Quick Actions */}
                <div>
                  <h2 class="text-lg font-medium text-heading">Quick Actions</h2>
                  <div class="mt-4 grid grid-cols-1 gap-4 sm:grid-cols-2 lg:grid-cols-3">
                    <QuickAction
                      title="Manage API Keys"
                      description="Create and manage your API keys"
                      href="/portal/api-keys"
                      icon="M15 7a2 2 0 012 2m4 0a6 6 0 01-7.743 5.743L11 17H9v2H7v2H4a1 1 0 01-1-1v-2.586a1 1 0 01.293-.707l5.964-5.964A6 6 0 1121 9z"
                    />
                    <QuickAction
                      title="View Usage"
                      description="Monitor your resource usage"
                      href="/portal/usage"
                      icon="M9 19v-6a2 2 0 00-2-2H5a2 2 0 00-2 2v6a2 2 0 002 2h2a2 2 0 002-2zm0 0V9a2 2 0 012-2h2a2 2 0 012 2v10m-6 0a2 2 0 002 2h2a2 2 0 002-2m0 0V5a2 2 0 012-2h2a2 2 0 012 2v14a2 2 0 01-2 2h-2a2 2 0 01-2-2z"
                    />
                    <QuickAction
                      title="API Documentation"
                      description="Explore the API endpoints"
                      href="/portal/docs"
                      icon="M9 12h6m-6 4h6m2 5H7a2 2 0 01-2-2V5a2 2 0 012-2h5.586a1 1 0 01.707.293l5.414 5.414a1 1 0 01.293.707V19a2 2 0 01-2 2z"
                    />
                    <QuickAction
                      title="Contact Support"
                      description="Submit a support ticket"
                      href="/portal/support"
                      icon="M8.228 9c.549-1.165 2.03-2 3.772-2 2.21 0 4 1.343 4 3 0 1.4-1.278 2.575-3.006 2.907-.542.104-.994.54-.994 1.093m0 3h.01M21 12a9 9 0 11-18 0 9 9 0 0118 0z"
                    />
                    <QuickAction
                      title="Billing"
                      description="View your billing information"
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
