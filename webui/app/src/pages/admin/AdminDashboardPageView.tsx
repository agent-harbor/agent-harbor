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

import { Show, For, Suspense, type JSX } from 'solid-js';
import { A } from '@solidjs/router';
import type { AdminDashboardPageVM } from './admin-dashboard-page-vm';
import { formatBytes } from '@agent-harbor/webui-shared/lib/pipe-bytes';
import { SESSION_CARD_SURFACE } from '@agent-harbor/webui-shared/components/task-feed/session/SessionCardView';
import { format, t, verbatim, type Msg } from '@agent-harbor/webui-shared/l10n';

import { TENANT_STATUS_LABEL } from '../../components/admin/TenantList';

/**
 * Stat card component for the dashboard.
 */
function StatCard(props: {
  title: Msg;
  value: string | number;
  change?: Msg;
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
        <div class="ms-5 w-0 flex-1">
          <dl>
            <dt class="truncate text-sm font-medium text-secondary">{format(props.title)}</dt>
            <dd class="flex items-baseline">
              <div class="text-2xl font-semibold text-heading">{props.value}</div>
              <Show when={props.change}>
                {change => (
                  <div
                    class={`ms-2 flex items-baseline text-sm font-semibold ${
                      props.changeType === 'positive'
                        ? 'text-status-success-text'
                        : props.changeType === 'negative'
                          ? 'text-status-error-text'
                          : 'text-secondary'
                    }`}
                  >
                    {format(change())}
                  </div>
                )}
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
function QuickAction(props: { title: Msg; description: Msg; href: string; icon: string }) {
  return (
    <A
      href={props.href}
      class={`group relative flex items-center space-x-3 rounded-lg border ${SESSION_CARD_SURFACE} px-6 py-5 hover:border-brand/40`}
    >
      <div class="flex-shrink-0">
        <div class="flex h-10 w-10 items-center justify-center rounded-lg bg-brand text-inverse group-hover:bg-brand-hover">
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

export function AdminDashboardPageView(props: { vm: AdminDashboardPageVM }): JSX.Element {
  const data = props.vm.data;

  return (
    <>
      <div class="space-y-6">
        {/* Page Header */}
        <div>
          <h2 class="text-xl font-semibold text-heading">{format(t`Deployment overview`)}</h2>
          <p class="mt-1 text-sm text-secondary">
            {format(t`Overview of your Agent Harbor multi-tenant deployment.`)}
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
            <Show when={data()}>
              {dashboardData => (
                <>
                  {/* Stats Grid */}
                  <div class="grid grid-cols-1 gap-5 sm:grid-cols-2 lg:grid-cols-4">
                    <StatCard
                      title={t`Active Tenants`}
                      value={dashboardData().summary.total_active_tenants}
                      icon="M19 21V5a2 2 0 00-2-2H7a2 2 0 00-2 2v16m14 0h2m-2 0h-5m-9 0H3m2 0h5M9 7h1m-1 4h1m4-4h1m-1 4h1m-5 10v-5a1 1 0 011-1h2a1 1 0 011 1v5m-4 0h4"
                      color="bg-brand"
                    />
                    <StatCard
                      title={t`Suspended Tenants`}
                      value={dashboardData().summary.total_suspended_tenants}
                      icon="M18.364 18.364A9 9 0 005.636 5.636m12.728 12.728A9 9 0 015.636 5.636m12.728 12.728L5.636 5.636"
                      color="bg-status-warning"
                    />
                    <StatCard
                      title={t`Active Sessions`}
                      value={dashboardData().summary.total_active_sessions}
                      icon="M12 4.354a4 4 0 110 5.292M15 21H3v-1a6 6 0 0112 0v1zm0 0h6v-1a6 6 0 00-9-5.197M13 7a4 4 0 11-8 0 4 4 0 018 0z"
                      color="bg-status-success"
                    />
                    <StatCard
                      title={t`Total Storage`}
                      value={formatBytes(dashboardData().summary.total_storage_bytes)}
                      icon="M4 7v10c0 2.21 3.582 4 8 4s8-1.79 8-4V7M4 7c0 2.21 3.582 4 8 4s8-1.79 8-4M4 7c0-2.21 3.582-4 8-4s8 1.79 8 4m0 5c0 2.21-3.582 4-8 4s-8-1.79-8-4"
                      color="bg-status-queued"
                    />
                  </div>

                  {/* Quick Actions */}
                  <div>
                    <h2 class="text-lg font-medium text-heading">{format(t`Quick Actions`)}</h2>
                    <div class="mt-4 grid grid-cols-1 gap-4 sm:grid-cols-2 lg:grid-cols-3">
                      <QuickAction
                        title={t`Create Tenant`}
                        description={t`Add a new tenant to the system`}
                        href="/admin/tenants/new"
                        icon="M12 4v16m8-8H4"
                      />
                      <QuickAction
                        title={t`View Audit Logs`}
                        description={t`Review security and access events`}
                        href="/admin/audit"
                        icon="M9 12h6m-6 4h6m2 5H7a2 2 0 01-2-2V5a2 2 0 012-2h5.586a1 1 0 01.707.293l5.414 5.414a1 1 0 01.293.707V19a2 2 0 01-2 2z"
                      />
                    </div>
                  </div>

                  {/* Recent Tenants */}
                  <div>
                    <div class="flex items-center justify-between">
                      <h2 class="text-lg font-medium text-heading">{format(t`Recent Tenants`)}</h2>
                      <A
                        href="/admin/tenants"
                        class="text-sm font-medium text-brand hover:text-brand"
                      >
                        {format(t`View all`)}
                      </A>
                    </div>
                    <div class={`mt-4 overflow-hidden rounded-lg border ${SESSION_CARD_SURFACE}`}>
                      <Show
                        when={dashboardData().recentTenants.length > 0}
                        fallback={
                          <div class="p-6 text-center text-secondary">
                            {format(t`No tenants yet.`)}{' '}
                            <A href="/admin/tenants/new" class="text-brand hover:underline">
                              {format(t`Create one`)}
                            </A>
                          </div>
                        }
                      >
                        <ul class="divide-y divide-bdr">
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
                                            <code
                                              class="rounded bg-surface-hover px-1 py-0.5"
                                              dir="ltr"
                                            >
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
                                            ? 'bg-status-success/15 text-primary'
                                            : tenant.status === 'suspended'
                                              ? 'bg-status-warning/15 text-primary'
                                              : 'bg-status-error/15 text-primary'
                                        }`}
                                      >
                                        {format(
                                          TENANT_STATUS_LABEL[tenant.status] ??
                                            verbatim(tenant.status),
                                        )}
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
