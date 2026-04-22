/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Admin Executor Fleet Page (M12)
 *
 * Displays the full fleet of managed executors across all organizations
 * with filtering by status and machine class, plus summary statistics.
 */

import { createSignal, For, Show, createMemo } from 'solid-js';
import { Title } from '@solidjs/meta';
import { PlatformOnly } from '~/components/platform/PlatformOnly';
import type { AdminExecutorFleetItem } from '~/lib/api';

// =============================================================================
// Mock data — will be replaced with real API calls once admin endpoints are wired
// =============================================================================

const MOCK_FLEET: AdminExecutorFleetItem[] = [
  {
    executorId: 'exec-1',
    orgName: 'Acme Corp',
    machineClass: 'small (2 vCPU)',
    os: 'linux',
    status: 'running',
    region: 'us-east-1',
    uptime: '3d 12h',
  },
  {
    executorId: 'exec-2',
    orgName: 'Acme Corp',
    machineClass: 'large (8 vCPU)',
    os: 'linux',
    status: 'running',
    region: 'us-west-2',
    uptime: '1d 4h',
  },
  {
    executorId: 'exec-3',
    orgName: 'Beta Industries',
    machineClass: 'medium (4 vCPU)',
    os: 'linux',
    status: 'stopped',
    region: 'eu-west-1',
    uptime: '0h',
  },
  {
    executorId: 'exec-4',
    orgName: 'Beta Industries',
    machineClass: 'large (8 vCPU)',
    os: 'linux',
    status: 'running',
    region: 'us-east-1',
    uptime: '5d 8h',
  },
  {
    executorId: 'exec-5',
    orgName: 'Delta Dynamics',
    machineClass: 'small (2 vCPU)',
    os: 'linux',
    status: 'provisioning',
    region: 'ap-southeast-1',
    uptime: '0h',
  },
];

// =============================================================================
// Helpers
// =============================================================================

function statusBadgeClasses(status: string): string {
  switch (status) {
    case 'running':
      return 'bg-green-900/40 text-green-400 border-green-700';
    case 'provisioning':
      return 'bg-yellow-900/40 text-yellow-400 border-yellow-700';
    case 'stopped':
      return 'bg-surface-hover text-secondary border-default';
    case 'terminated':
      return 'bg-red-900/40 text-red-400 border-red-700';
    default:
      return 'bg-surface-hover text-secondary border-default';
  }
}

// =============================================================================
// Component
// =============================================================================

export default function ExecutorFleetRoute() {
  const [fleet] = createSignal<AdminExecutorFleetItem[]>(MOCK_FLEET);
  const [statusFilter, setStatusFilter] = createSignal<string | null>(null);
  const [classFilter, setClassFilter] = createSignal<string | null>(null);

  const statusOptions = createMemo(() => {
    const statuses = new Set(fleet().map(e => e.status));
    return ['All', ...Array.from(statuses).sort()];
  });
  const classOptions = createMemo(() => {
    const classes = new Set(fleet().map(e => e.machineClass));
    return ['All', ...Array.from(classes).sort()];
  });

  const filtered = createMemo(() => {
    return fleet().filter(e => {
      if (statusFilter() && e.status !== statusFilter()) return false;
      if (classFilter() && e.machineClass !== classFilter()) return false;
      return true;
    });
  });

  const summaryStats = createMemo(() => {
    const items = fleet();
    const totalActive = items.filter(e => e.status === 'running').length;
    const byClass: Record<string, number> = {};
    for (const e of items) {
      byClass[e.machineClass] = (byClass[e.machineClass] ?? 0) + 1;
    }
    return { totalActive, byClass };
  });

  return (
    <>
      <Title>Executor Fleet - Agent Harbor Admin</Title>
      <PlatformOnly feature="managedExecutors" featureLabel="Executor Fleet">
        <div class="mx-auto max-w-7xl px-4 py-8">
          <div class="mb-6">
            <h1 class="font-mono text-2xl font-bold text-primary">Executor Fleet</h1>
            <p class="mt-1 font-mono text-sm text-secondary">
              Overview of all managed executors across organizations
            </p>
          </div>

          <div class="mb-6 grid grid-cols-1 gap-4 sm:grid-cols-3" data-testid="fleet-summary">
            <div class="rounded-lg border border-default bg-surface-card p-4">
              <span class="block font-mono text-xs text-muted">Total Active</span>
              <span class="font-mono text-2xl font-bold text-status-success">
                {summaryStats().totalActive}
              </span>
            </div>
            <div class="rounded-lg border border-default bg-surface-card p-4">
              <span class="block font-mono text-xs text-muted">Total Executors</span>
              <span class="font-mono text-2xl font-bold text-primary">{fleet().length}</span>
            </div>
            <div class="rounded-lg border border-default bg-surface-card p-4">
              <span class="block font-mono text-xs text-muted">By Machine Class</span>
              <div class="mt-1 space-y-0.5">
                <For each={Object.entries(summaryStats().byClass)}>
                  {([cls, count]) => (
                    <span class="block font-mono text-xs text-secondary">
                      {cls}: {count}
                    </span>
                  )}
                </For>
              </div>
            </div>
          </div>

          <div
            class="mb-6 flex flex-col gap-4 sm:flex-row sm:items-center"
            data-testid="fleet-filters"
          >
            <div class="relative">
              <select
                value={statusFilter() ?? 'All'}
                onChange={e => {
                  const val = e.currentTarget.value;
                  setStatusFilter(val === 'All' ? null : val);
                }}
                class="appearance-none cursor-pointer rounded-md border border-default bg-surface-overlay px-3 py-2 pr-8 font-mono text-sm text-primary focus:border-brand-primary focus:outline-none"
              >
                <For each={statusOptions()}>
                  {option => (
                    <option value={option}>
                      {option === 'All'
                        ? 'All Statuses'
                        : option.charAt(0).toUpperCase() + option.slice(1)}
                    </option>
                  )}
                </For>
              </select>
              <svg
                class="pointer-events-none absolute right-2.5 top-1/2 -translate-y-1/2 h-3.5 w-3.5 text-muted"
                fill="none"
                stroke="currentColor"
                viewBox="0 0 24 24"
                aria-hidden="true"
              >
                <path
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  stroke-width="2"
                  d="M19 9l-7 7-7-7"
                />
              </svg>
            </div>
            <div class="relative">
              <select
                value={classFilter() ?? 'All'}
                onChange={e => {
                  const val = e.currentTarget.value;
                  setClassFilter(val === 'All' ? null : val);
                }}
                class="appearance-none cursor-pointer rounded-md border border-default bg-surface-overlay px-3 py-2 pr-8 font-mono text-sm text-primary focus:border-brand-primary focus:outline-none"
              >
                <For each={classOptions()}>
                  {option => (
                    <option value={option}>{option === 'All' ? 'All Classes' : option}</option>
                  )}
                </For>
              </select>
              <svg
                class="pointer-events-none absolute right-2.5 top-1/2 -translate-y-1/2 h-3.5 w-3.5 text-muted"
                fill="none"
                stroke="currentColor"
                viewBox="0 0 24 24"
                aria-hidden="true"
              >
                <path
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  stroke-width="2"
                  d="M19 9l-7 7-7-7"
                />
              </svg>
            </div>
          </div>

          <div class="rounded-lg border border-default bg-surface-card" data-testid="fleet-table">
            <div class="overflow-x-auto">
              <table class="w-full">
                <thead>
                  <tr class="border-b border-default">
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-secondary">
                      Executor ID
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-secondary">
                      Org
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-secondary">
                      Machine Class
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-secondary">
                      OS
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-secondary">
                      Region
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-secondary">
                      Status
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-secondary">
                      Uptime
                    </th>
                  </tr>
                </thead>
                <tbody>
                  <For each={filtered()}>
                    {executor => (
                      <tr class="border-b border-subtle last:border-0">
                        <td class="px-4 py-3 font-mono text-sm text-primary">
                          <code class="rounded bg-surface-hover px-1.5 py-0.5">
                            {executor.executorId}
                          </code>
                        </td>
                        <td class="px-4 py-3 font-mono text-sm text-primary">{executor.orgName}</td>
                        <td class="px-4 py-3 font-mono text-sm text-primary">
                          {executor.machineClass}
                        </td>
                        <td class="px-4 py-3 font-mono text-sm text-secondary">{executor.os}</td>
                        <td class="px-4 py-3 font-mono text-sm text-secondary">
                          {executor.region}
                        </td>
                        <td class="px-4 py-3">
                          <span
                            class={`inline-block rounded border px-2 py-0.5 font-mono text-xs ${statusBadgeClasses(executor.status)}`}
                          >
                            {executor.status}
                          </span>
                        </td>
                        <td class="px-4 py-3 font-mono text-sm text-secondary">
                          {executor.uptime}
                        </td>
                      </tr>
                    )}
                  </For>
                  <Show when={filtered().length === 0}>
                    <tr>
                      <td colspan="7" class="px-4 py-8 text-center font-mono text-sm text-muted">
                        No executors found
                      </td>
                    </tr>
                  </Show>
                </tbody>
              </table>
            </div>
          </div>
        </div>
      </PlatformOnly>
    </>
  );
}
