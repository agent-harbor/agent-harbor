/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Admin Customer Management Page (M12)
 *
 * Displays a filterable, sortable table of all customer organizations
 * with plan, seats, MRR, executor spend, and status columns.
 */

import { createSignal, For, Show } from 'solid-js';
import { Title } from '@solidjs/meta';
import { A } from '@solidjs/router';
import { PlatformOnly } from '~/components/platform/PlatformOnly';
import {
  filterCustomers,
  sortCustomers,
  formatMrr,
  getCustomerStatusBadge,
  type CustomerSortKey,
  type SortDirection,
} from '@agent-harbor/platform/src/viewmodel/admin-customers-vm';
import { formatCurrency } from '@agent-harbor/platform/src/viewmodel/billing-vm';
import type { AdminCustomer } from '~/lib/api';

// =============================================================================
// Mock data — will be replaced with real API calls once admin endpoints are wired
// =============================================================================

const MOCK_CUSTOMERS: AdminCustomer[] = [
  {
    orgId: 'org-1',
    orgName: 'Acme Corp',
    slug: 'acme-corp',
    plan: 'team',
    seatsUsed: 5,
    mrr: 7500,
    executorSpend: 2000,
    status: 'active',
    createdAt: '2025-01-15T10:00:00Z',
  },
  {
    orgId: 'org-2',
    orgName: 'Beta Industries',
    slug: 'beta-industries',
    plan: 'enterprise',
    seatsUsed: 20,
    mrr: 50000,
    executorSpend: 15000,
    status: 'active',
    createdAt: '2025-03-10T09:00:00Z',
  },
  {
    orgId: 'org-3',
    orgName: 'Gamma Labs',
    slug: 'gamma-labs',
    plan: 'free',
    seatsUsed: 2,
    mrr: 0,
    executorSpend: 0,
    status: 'suspended',
    createdAt: '2025-02-20T14:00:00Z',
  },
  {
    orgId: 'org-4',
    orgName: 'Delta Dynamics',
    slug: 'delta-dynamics',
    plan: 'team',
    seatsUsed: 8,
    mrr: 12000,
    executorSpend: 4500,
    status: 'active',
    createdAt: '2025-04-01T08:00:00Z',
  },
];

// =============================================================================
// Helpers
// =============================================================================

function formatDate(iso: string): string {
  try {
    return new Date(iso).toLocaleDateString('en-US', {
      year: 'numeric',
      month: 'short',
      day: 'numeric',
    });
  } catch {
    return iso;
  }
}

function statusBadgeClasses(color: string): string {
  switch (color) {
    case 'green':
      return 'bg-green-900/40 text-green-400 border-green-700';
    case 'yellow':
      return 'bg-yellow-900/40 text-yellow-400 border-yellow-700';
    case 'red':
      return 'bg-red-900/40 text-red-400 border-red-700';
    default:
      return 'bg-gray-800 text-gray-400 border-gray-600';
  }
}

const PLAN_OPTIONS = ['All', 'free', 'team', 'enterprise'] as const;

// =============================================================================
// Component
// =============================================================================

export default function CustomersIndexRoute() {
  const [customers] = createSignal<AdminCustomer[]>(MOCK_CUSTOMERS);
  const [search, setSearch] = createSignal('');
  const [planFilter, setPlanFilter] = createSignal<string | null>(null);
  const [sortBy, setSortBy] = createSignal<CustomerSortKey>('name');
  const [sortDir, setSortDir] = createSignal<SortDirection>('asc');

  const filteredAndSorted = () => {
    const filtered = filterCustomers(customers(), search(), planFilter());
    return sortCustomers(filtered, sortBy(), sortDir());
  };

  function handleSort(key: CustomerSortKey) {
    if (sortBy() === key) {
      setSortDir(d => (d === 'asc' ? 'desc' : 'asc'));
    } else {
      setSortBy(key);
      setSortDir('asc');
    }
  }

  function sortIndicator(key: CustomerSortKey): string {
    if (sortBy() !== key) return '';
    return sortDir() === 'asc' ? ' \u25B2' : ' \u25BC';
  }

  return (
    <>
      <Title>Customer Management - Agent Harbor Admin</Title>
      <PlatformOnly feature="billing" featureLabel="Customer Management">
        <div class="mx-auto max-w-7xl px-4 py-8">
          {/* Header */}
          <div class="mb-6">
            <h1 class="font-mono text-2xl font-bold text-gray-200">Customer Management</h1>
            <p class="mt-1 font-mono text-sm text-gray-400">
              View and manage all customer organizations
            </p>
          </div>

          {/* Filters */}
          <div
            class="mb-6 flex flex-col gap-4 sm:flex-row sm:items-center"
            data-testid="customer-filters"
          >
            <input
              type="text"
              placeholder="Search by name..."
              value={search()}
              onInput={e => setSearch(e.currentTarget.value)}
              class="w-full rounded-md border border-gray-700 bg-gray-900 px-3 py-2 font-mono text-sm text-gray-200 placeholder-gray-500 focus:border-cyan-400 focus:outline-none focus:ring-1 focus:ring-cyan-400 sm:w-64"
            />
            <select
              value={planFilter() ?? 'All'}
              onChange={e => {
                const val = e.currentTarget.value;
                setPlanFilter(val === 'All' ? null : val);
              }}
              class="rounded-md border border-gray-700 bg-gray-900 px-3 py-2 font-mono text-sm text-gray-200 focus:border-cyan-400 focus:outline-none focus:ring-1 focus:ring-cyan-400"
            >
              <For each={[...PLAN_OPTIONS]}>
                {option => (
                  <option value={option}>
                    {option === 'All'
                      ? 'All Plans'
                      : option.charAt(0).toUpperCase() + option.slice(1)}
                  </option>
                )}
              </For>
            </select>
          </div>

          {/* Customer Table */}
          <div class="rounded-lg border border-gray-800 bg-[#0d1117]" data-testid="customer-table">
            <div class="overflow-x-auto">
              <table class="w-full">
                <thead>
                  <tr class="border-b border-gray-800">
                    <th
                      class="cursor-pointer px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-gray-400 hover:text-gray-200"
                      onClick={() => handleSort('name')}
                    >
                      Org Name{sortIndicator('name')}
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-gray-400">
                      Plan
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-gray-400">
                      Seats
                    </th>
                    <th
                      class="cursor-pointer px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-gray-400 hover:text-gray-200"
                      onClick={() => handleSort('mrr')}
                    >
                      MRR{sortIndicator('mrr')}
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-gray-400">
                      Executor Spend
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-gray-400">
                      Status
                    </th>
                    <th
                      class="cursor-pointer px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-gray-400 hover:text-gray-200"
                      onClick={() => handleSort('created')}
                    >
                      Created{sortIndicator('created')}
                    </th>
                  </tr>
                </thead>
                <tbody>
                  <For each={filteredAndSorted()}>
                    {customer => {
                      const badge = getCustomerStatusBadge(customer.status);
                      return (
                        <tr class="border-b border-gray-800/50 last:border-0 transition-colors hover:bg-gray-800/30">
                          <td class="px-4 py-3">
                            <A
                              href={`/admin/customers/${customer.orgId}`}
                              class="font-mono text-sm text-cyan-400 hover:text-cyan-300"
                            >
                              {customer.orgName}
                            </A>
                          </td>
                          <td class="px-4 py-3">
                            <span class="inline-block rounded border border-gray-600 bg-gray-800 px-2 py-0.5 font-mono text-xs text-gray-300">
                              {customer.plan}
                            </span>
                          </td>
                          <td class="px-4 py-3 font-mono text-sm text-gray-300">
                            {customer.seatsUsed}
                          </td>
                          <td class="px-4 py-3 font-mono text-sm text-gray-200">
                            {formatMrr(customer.mrr)}
                          </td>
                          <td class="px-4 py-3 font-mono text-sm text-gray-400">
                            {formatCurrency(customer.executorSpend)}
                          </td>
                          <td class="px-4 py-3">
                            <span
                              class={`inline-block rounded border px-2 py-0.5 font-mono text-xs ${statusBadgeClasses(badge.color)}`}
                            >
                              {badge.label}
                            </span>
                          </td>
                          <td class="px-4 py-3 font-mono text-sm text-gray-400">
                            {formatDate(customer.createdAt)}
                          </td>
                        </tr>
                      );
                    }}
                  </For>
                  <Show when={filteredAndSorted().length === 0}>
                    <tr>
                      <td colspan="7" class="px-4 py-8 text-center font-mono text-sm text-gray-500">
                        No customers found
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
