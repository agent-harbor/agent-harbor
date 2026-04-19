/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Admin Revenue Dashboard Page (M12)
 *
 * Displays aggregate revenue metrics including MRR, customer counts,
 * revenue split between seats and executors, and breakdown by plan tier.
 */

import { createSignal } from 'solid-js';
import { Title } from '@solidjs/meta';
import { PlatformOnly } from '~/components/platform/PlatformOnly';
import { formatCurrency } from '@agent-harbor/platform/src/viewmodel/billing-vm';
import {
  formatRevenueSplit,
  formatGrowthRate,
  calculateGrowthRate,
} from '@agent-harbor/platform/src/viewmodel/admin-revenue-vm';
import type { RevenueMetrics } from '~/lib/api';

// =============================================================================
// Mock data — will be replaced with real API calls once admin endpoints are wired
// =============================================================================

const MOCK_METRICS: RevenueMetrics = {
  mrr: 69500,
  totalCustomers: 12,
  paidCustomers: 8,
  activeExecutors: 15,
  seatRevenue: 45000,
  executorRevenue: 24500,
};

const MOCK_PREVIOUS_MRR = 58000;

// Plan tier breakdown (mock)
const MOCK_PLAN_BREAKDOWN = [
  { plan: 'Free', customers: 4, revenue: 0 },
  { plan: 'Team', customers: 6, revenue: 37500 },
  { plan: 'Enterprise', customers: 2, revenue: 32000 },
];

// =============================================================================
// Component
// =============================================================================

export default function RevenueDashboardRoute() {
  const [metrics] = createSignal<RevenueMetrics>(MOCK_METRICS);

  const revenueSplit = () => formatRevenueSplit(metrics().seatRevenue, metrics().executorRevenue);
  const mrrGrowth = () => calculateGrowthRate(metrics().mrr, MOCK_PREVIOUS_MRR);

  return (
    <>
      <Title>Revenue Dashboard - Agent Harbor Admin</Title>
      <PlatformOnly feature="billing" featureLabel="Revenue Dashboard">
        <div class="mx-auto max-w-7xl px-4 py-8">
          {/* Header */}
          <div class="mb-6">
            <h1 class="font-mono text-2xl font-bold text-gray-200">Revenue Dashboard</h1>
            <p class="mt-1 font-mono text-sm text-gray-400">
              Aggregate revenue metrics and customer analytics
            </p>
          </div>

          {/* Metric Cards */}
          <div
            class="mb-8 grid grid-cols-1 gap-4 sm:grid-cols-2 lg:grid-cols-4"
            data-testid="revenue-metrics"
          >
            <div class="rounded-lg border border-gray-800 bg-[#0d1117] p-5">
              <span class="block font-mono text-xs text-gray-500">Monthly Recurring Revenue</span>
              <div class="mt-1 flex items-baseline gap-2">
                <span class="font-mono text-2xl font-bold text-cyan-400">
                  {formatCurrency(metrics().mrr)}
                </span>
                <span
                  class={`font-mono text-xs font-semibold ${mrrGrowth() >= 0 ? 'text-green-400' : 'text-red-400'}`}
                >
                  {formatGrowthRate(mrrGrowth())}
                </span>
              </div>
            </div>
            <div class="rounded-lg border border-gray-800 bg-[#0d1117] p-5">
              <span class="block font-mono text-xs text-gray-500">Total Customers</span>
              <span class="mt-1 block font-mono text-2xl font-bold text-gray-200">
                {metrics().totalCustomers}
              </span>
            </div>
            <div class="rounded-lg border border-gray-800 bg-[#0d1117] p-5">
              <span class="block font-mono text-xs text-gray-500">Paid Customers</span>
              <span class="mt-1 block font-mono text-2xl font-bold text-gray-200">
                {metrics().paidCustomers}
              </span>
            </div>
            <div class="rounded-lg border border-gray-800 bg-[#0d1117] p-5">
              <span class="block font-mono text-xs text-gray-500">Active Executors</span>
              <span class="mt-1 block font-mono text-2xl font-bold text-gray-200">
                {metrics().activeExecutors}
              </span>
            </div>
          </div>

          {/* Revenue Split */}
          <div
            class="mb-8 rounded-lg border border-gray-800 bg-[#0d1117] p-6"
            data-testid="revenue-split"
          >
            <h2 class="mb-4 font-mono text-lg font-semibold text-gray-200">Revenue Split</h2>
            <div class="grid grid-cols-1 gap-6 sm:grid-cols-2">
              <div>
                <div class="mb-2 flex items-center justify-between">
                  <span class="font-mono text-sm text-gray-400">Seat Revenue</span>
                  <span class="font-mono text-sm text-gray-200">
                    {formatCurrency(metrics().seatRevenue)}
                  </span>
                </div>
                <div class="h-3 w-full rounded-full bg-gray-800">
                  <div
                    class="h-3 rounded-full bg-cyan-500"
                    style={{ width: `${revenueSplit().seatPercent}%` }}
                  />
                </div>
                <span class="mt-1 block font-mono text-xs text-gray-500">
                  {revenueSplit().seatPercent}%
                </span>
              </div>
              <div>
                <div class="mb-2 flex items-center justify-between">
                  <span class="font-mono text-sm text-gray-400">Executor Revenue</span>
                  <span class="font-mono text-sm text-gray-200">
                    {formatCurrency(metrics().executorRevenue)}
                  </span>
                </div>
                <div class="h-3 w-full rounded-full bg-gray-800">
                  <div
                    class="h-3 rounded-full bg-purple-500"
                    style={{ width: `${revenueSplit().executorPercent}%` }}
                  />
                </div>
                <span class="mt-1 block font-mono text-xs text-gray-500">
                  {revenueSplit().executorPercent}%
                </span>
              </div>
            </div>
          </div>

          {/* Revenue Breakdown by Plan */}
          <div
            class="rounded-lg border border-gray-800 bg-[#0d1117] p-6"
            data-testid="plan-breakdown"
          >
            <h2 class="mb-4 font-mono text-lg font-semibold text-gray-200">Revenue by Plan Tier</h2>
            <table class="w-full">
              <thead>
                <tr class="border-b border-gray-800">
                  <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-gray-400">
                    Plan
                  </th>
                  <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-gray-400">
                    Customers
                  </th>
                  <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-gray-400">
                    Revenue
                  </th>
                </tr>
              </thead>
              <tbody>
                {MOCK_PLAN_BREAKDOWN.map(row => (
                  <tr class="border-b border-gray-800/50 last:border-0">
                    <td class="px-4 py-3 font-mono text-sm text-gray-200">{row.plan}</td>
                    <td class="px-4 py-3 font-mono text-sm text-gray-300">{row.customers}</td>
                    <td class="px-4 py-3 font-mono text-sm text-gray-200">
                      {formatCurrency(row.revenue)}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </div>
      </PlatformOnly>
    </>
  );
}
