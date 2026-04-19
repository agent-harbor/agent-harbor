/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Admin Dashboard Overview
 *
 * The main admin dashboard page showing key metrics and quick actions.
 * Displays:
 * - Summary statistics (tenants, sessions, usage)
 * - Recent activity
 * - Quick links to common actions
 */

import { createResource, Show, For, Suspense } from 'solid-js';
import { Title } from '@solidjs/meta';
import { A } from '@solidjs/router';
import { isServer } from 'solid-js/web';
import { adminApiClient } from '~/services/admin/api';

/**
 * Fetch dashboard summary data.
 * Guarded against SSR since the admin API client requires `window`.
 */
async function fetchDashboardData() {
  if (isServer) return undefined;
  try {
    const [summary, tenants] = await Promise.all([
      adminApiClient.getDashboardSummary(),
      adminApiClient.listTenants({ limit: 5 }),
    ]);

    return {
      summary,
      recentTenants: tenants.tenants,
    };
  } catch (err) {
    console.error('Failed to fetch dashboard data:', err);
    throw err;
  }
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
 * Stat card component for the dashboard.
 */
function StatCard(props: {
  title: string;
  value: string | number;
  change?: string;
  changeType?: 'positive' | 'negative' | 'neutral';
  icon: string;
  color: string;
}) {
  return (
    <div class="overflow-hidden rounded-lg bg-surface-overlay px-4 py-5 shadow-sm sm:p-6">
      <div class="flex items-center">
        <div class={`flex-shrink-0 rounded-md p-3 ${props.color}`}>
          <svg class="h-6 w-6 text-heading" fill="none" stroke="currentColor" viewBox="0 0 24 24">
            <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d={props.icon} />
          </svg>
        </div>
        <div class="ml-5 w-0 flex-1">
          <dl>
            <dt class="truncate text-sm font-medium text-secondary">{props.title}</dt>
            <dd class="flex items-baseline">
              <div class="text-2xl font-semibold text-heading">{props.value}</div>
              <Show when={props.change}>
                <div
                  class={`ml-2 flex items-baseline text-sm font-semibold ${
                    props.changeType === 'positive'
                      ? 'text-green-400'
                      : props.changeType === 'negative'
                        ? 'text-red-400'
                        : 'text-secondary'
                  }`}
                >
                  {props.change}
                </div>
              </Show>
            </dd>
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
      class="group relative flex items-center space-x-3 rounded-lg border border-default bg-surface-overlay px-6 py-5 shadow-sm hover:border-brand/40"
    >
      <div class="flex-shrink-0">
        <div class="flex h-10 w-10 items-center justify-center rounded-lg bg-brand text-black group-hover:bg-brand-hover">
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

export default function AdminDashboard() {
  const [data] = createResource(fetchDashboardData);

  return (
    <>
      <Title>Dashboard - Agent Harbor Admin</Title>

      <div class="space-y-6">
        {/* Page Header */}
        <div>
          <h1 class="text-2xl font-bold text-heading">Dashboard</h1>
          <p class="mt-1 text-sm text-secondary">
            Overview of your Agent Harbor multi-tenant deployment.
          </p>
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
            <Show when={data()}>
              {dashboardData => (
                <>
                  {/* Stats Grid */}
                  <div class="grid grid-cols-1 gap-5 sm:grid-cols-2 lg:grid-cols-4">
                    <StatCard
                      title="Active Tenants"
                      value={dashboardData().summary.total_active_tenants}
                      icon="M19 21V5a2 2 0 00-2-2H7a2 2 0 00-2 2v16m14 0h2m-2 0h-5m-9 0H3m2 0h5M9 7h1m-1 4h1m4-4h1m-1 4h1m-5 10v-5a1 1 0 011-1h2a1 1 0 011 1v5m-4 0h4"
                      color="bg-brand"
                    />
                    <StatCard
                      title="Suspended Tenants"
                      value={dashboardData().summary.total_suspended_tenants}
                      icon="M18.364 18.364A9 9 0 005.636 5.636m12.728 12.728A9 9 0 015.636 5.636m12.728 12.728L5.636 5.636"
                      color="bg-yellow-500"
                    />
                    <StatCard
                      title="Active Sessions"
                      value={dashboardData().summary.total_active_sessions}
                      icon="M12 4.354a4 4 0 110 5.292M15 21H3v-1a6 6 0 0112 0v1zm0 0h6v-1a6 6 0 00-9-5.197M13 7a4 4 0 11-8 0 4 4 0 018 0z"
                      color="bg-green-500"
                    />
                    <StatCard
                      title="Total Storage"
                      value={formatBytes(dashboardData().summary.total_storage_bytes)}
                      icon="M4 7v10c0 2.21 3.582 4 8 4s8-1.79 8-4V7M4 7c0 2.21 3.582 4 8 4s8-1.79 8-4M4 7c0-2.21 3.582-4 8-4s8 1.79 8 4m0 5c0 2.21-3.582 4-8 4s-8-1.79-8-4"
                      color="bg-purple-500"
                    />
                  </div>

                  {/* Quick Actions */}
                  <div>
                    <h2 class="text-lg font-medium text-heading">Quick Actions</h2>
                    <div class="mt-4 grid grid-cols-1 gap-4 sm:grid-cols-2 lg:grid-cols-3">
                      <QuickAction
                        title="Create Tenant"
                        description="Add a new tenant to the system"
                        href="/admin/tenants/new"
                        icon="M12 4v16m8-8H4"
                      />
                      <QuickAction
                        title="View Audit Logs"
                        description="Review security and access events"
                        href="/admin/audit"
                        icon="M9 12h6m-6 4h6m2 5H7a2 2 0 01-2-2V5a2 2 0 012-2h5.586a1 1 0 01.707.293l5.414 5.414a1 1 0 01.293.707V19a2 2 0 01-2 2z"
                      />
                      <QuickAction
                        title="Manage Settings"
                        description="Configure admin preferences"
                        href="/admin/settings"
                        icon="M10.325 4.317c.426-1.756 2.924-1.756 3.35 0a1.724 1.724 0 002.573 1.066c1.543-.94 3.31.826 2.37 2.37a1.724 1.724 0 001.065 2.572c1.756.426 1.756 2.924 0 3.35a1.724 1.724 0 00-1.066 2.573c.94 1.543-.826 3.31-2.37 2.37a1.724 1.724 0 00-2.572 1.065c-.426 1.756-2.924 1.756-3.35 0a1.724 1.724 0 00-2.573-1.066c-1.543.94-3.31-.826-2.37-2.37a1.724 1.724 0 00-1.065-2.572c-1.756-.426-1.756-2.924 0-3.35a1.724 1.724 0 001.066-2.573c-.94-1.543.826-3.31 2.37-2.37.996.608 2.296.07 2.572-1.065z"
                      />
                    </div>
                  </div>

                  {/* Recent Tenants */}
                  <div>
                    <div class="flex items-center justify-between">
                      <h2 class="text-lg font-medium text-heading">Recent Tenants</h2>
                      <A
                        href="/admin/tenants"
                        class="text-sm font-medium text-brand hover:text-brand"
                      >
                        View all
                      </A>
                    </div>
                    <div class="mt-4 overflow-hidden rounded-lg border border-default bg-surface-overlay shadow-sm">
                      <Show
                        when={dashboardData().recentTenants.length > 0}
                        fallback={
                          <div class="p-6 text-center text-secondary">
                            No tenants yet.{' '}
                            <A href="/admin/tenants/new" class="text-brand hover:underline">
                              Create one
                            </A>
                          </div>
                        }
                      >
                        <ul class="divide-y divide-gray-800">
                          <For each={dashboardData().recentTenants}>
                            {tenant => (
                              <li>
                                <A
                                  href={`/admin/tenants/${tenant.id}`}
                                  class="block hover:bg-surface-hover"
                                >
                                  <div class="flex items-center px-4 py-4 sm:px-6">
                                    <div class="flex min-w-0 flex-1 items-center">
                                      <div class="flex-shrink-0">
                                        <div class="flex h-10 w-10 items-center justify-center rounded-full bg-brand/20 text-brand">
                                          {tenant.name.charAt(0).toUpperCase()}
                                        </div>
                                      </div>
                                      <div class="min-w-0 flex-1 px-4">
                                        <div>
                                          <p class="truncate text-sm font-medium text-heading">
                                            {tenant.name}
                                          </p>
                                          <p class="mt-1 text-sm text-secondary">
                                            <code class="rounded bg-surface-hover px-1 py-0.5">
                                              {tenant.slug}
                                            </code>
                                          </p>
                                        </div>
                                      </div>
                                    </div>
                                    <div>
                                      <span
                                        class={`inline-flex rounded-full px-2 py-1 text-xs font-semibold ${
                                          tenant.status === 'active'
                                            ? 'bg-green-900/30 text-green-400'
                                            : tenant.status === 'suspended'
                                              ? 'bg-yellow-900/30 text-yellow-400'
                                              : 'bg-red-900/30 text-red-400'
                                        }`}
                                      >
                                        {tenant.status}
                                      </span>
                                    </div>
                                  </div>
                                </A>
                              </li>
                            )}
                          </For>
                        </ul>
                      </Show>
                    </div>
                  </div>
                </>
              )}
            </Show>
          </Show>
        </Suspense>
      </div>
    </>
  );
}
