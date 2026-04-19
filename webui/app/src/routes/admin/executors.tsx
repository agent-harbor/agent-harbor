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
      return 'bg-gray-800 text-gray-400 border-gray-600';
    case 'terminated':
      return 'bg-red-900/40 text-red-400 border-red-700';
    default:
      return 'bg-gray-800 text-gray-400 border-gray-600';
  }
}

// =============================================================================
// Component
// =============================================================================

export default function ExecutorFleetRoute() {
  const [fleet] = createSignal<AdminExecutorFleetItem[]>(MOCK_FLEET);
  const [statusFilter, setStatusFilter] = createSignal<string | null>(null);
  const [classFilter, setClassFilter] = createSignal<string | null>(null);

  // Unique values for filter dropdowns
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

  // Summary stats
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
          {/* Header */}
          <div class="mb-6">
            <h1 class="font-mono text-2xl font-bold text-gray-200">Executor Fleet</h1>
            <p class="mt-1 font-mono text-sm text-gray-400">
              Overview of all managed executors across organizations
            </p>
          </div>

          {/* Summary Stats */}
          <div class="mb-6 grid grid-cols-1 gap-4 sm:grid-cols-3" data-testid="fleet-summary">
            <div class="rounded-lg border border-gray-800 bg-[#0d1117] p-4">
              <span class="block font-mono text-xs text-gray-500">Total Active</span>
              <span class="font-mono text-2xl font-bold text-green-400">
                {summaryStats().totalActive}
              </span>
            </div>
            <div class="rounded-lg border border-gray-800 bg-[#0d1117] p-4">
              <span class="block font-mono text-xs text-gray-500">Total Executors</span>
              <span class="font-mono text-2xl font-bold text-gray-200">{fleet().length}</span>
            </div>
            <div class="rounded-lg border border-gray-800 bg-[#0d1117] p-4">
              <span class="block font-mono text-xs text-gray-500">By Machine Class</span>
              <div class="mt-1 space-y-0.5">
                <For each={Object.entries(summaryStats().byClass)}>
                  {([cls, count]) => (
                    <span class="block font-mono text-xs text-gray-400">
                      {cls}: {count}
                    </span>
                  )}
                </For>
              </div>
            </div>
          </div>

          {/* Filters */}
          <div
            class="mb-6 flex flex-col gap-4 sm:flex-row sm:items-center"
            data-testid="fleet-filters"
          >
            <select
              value={statusFilter() ?? 'All'}
              onChange={e => {
                const val = e.currentTarget.value;
                setStatusFilter(val === 'All' ? null : val);
              }}
              class="rounded-md border border-gray-700 bg-gray-900 px-3 py-2 font-mono text-sm text-gray-200 focus:border-cyan-400 focus:outline-none"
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
            <select
              value={classFilter() ?? 'All'}
              onChange={e => {
                const val = e.currentTarget.value;
                setClassFilter(val === 'All' ? null : val);
              }}
              class="rounded-md border border-gray-700 bg-gray-900 px-3 py-2 font-mono text-sm text-gray-200 focus:border-cyan-400 focus:outline-none"
            >
              <For each={classOptions()}>
                {option => (
                  <option value={option}>{option === 'All' ? 'All Classes' : option}</option>
                )}
              </For>
            </select>
          </div>

          {/* Fleet Table */}
          <div class="rounded-lg border border-gray-800 bg-[#0d1117]" data-testid="fleet-table">
            <div class="overflow-x-auto">
              <table class="w-full">
                <thead>
                  <tr class="border-b border-gray-800">
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-gray-400">
                      Executor ID
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-gray-400">
                      Org
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-gray-400">
                      Machine Class
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-gray-400">
                      OS
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-gray-400">
                      Region
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-gray-400">
                      Status
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-gray-400">
                      Uptime
                    </th>
                  </tr>
                </thead>
                <tbody>
                  <For each={filtered()}>
                    {executor => (
                      <tr class="border-b border-gray-800/50 last:border-0">
                        <td class="px-4 py-3 font-mono text-sm text-gray-200">
                          <code class="rounded bg-gray-800 px-1.5 py-0.5">
                            {executor.executorId}
                          </code>
                        </td>
                        <td class="px-4 py-3 font-mono text-sm text-gray-300">
                          {executor.orgName}
                        </td>
                        <td class="px-4 py-3 font-mono text-sm text-gray-300">
                          {executor.machineClass}
                        </td>
                        <td class="px-4 py-3 font-mono text-sm text-gray-400">{executor.os}</td>
                        <td class="px-4 py-3 font-mono text-sm text-gray-400">{executor.region}</td>
                        <td class="px-4 py-3">
                          <span
                            class={`inline-block rounded border px-2 py-0.5 font-mono text-xs ${statusBadgeClasses(executor.status)}`}
                          >
                            {executor.status}
                          </span>
                        </td>
                        <td class="px-4 py-3 font-mono text-sm text-gray-400">{executor.uptime}</td>
                      </tr>
                    )}
                  </For>
                  <Show when={filtered().length === 0}>
                    <tr>
                      <td colspan="7" class="px-4 py-8 text-center font-mono text-sm text-gray-500">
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
