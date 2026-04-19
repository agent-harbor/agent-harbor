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
          <div class="mb-6">
            <h1 class="font-mono text-2xl font-bold text-primary">Revenue Dashboard</h1>
            <p class="mt-1 font-mono text-sm text-secondary">
              Aggregate revenue metrics and customer analytics
            </p>
          </div>

          <div
            class="mb-8 grid grid-cols-1 gap-4 sm:grid-cols-2 lg:grid-cols-4"
            data-testid="revenue-metrics"
          >
            <div class="rounded-lg border border-default bg-surface-card p-5">
              <span class="block font-mono text-xs text-muted">Monthly Recurring Revenue</span>
              <div class="mt-1 flex items-baseline gap-2">
                <span class="font-mono text-2xl font-bold text-brand-primary">
                  {formatCurrency(metrics().mrr)}
                </span>
                <span
                  class={`font-mono text-xs font-semibold ${mrrGrowth() >= 0 ? 'text-status-success' : 'text-status-error'}`}
                >
                  {formatGrowthRate(mrrGrowth())}
                </span>
              </div>
            </div>
            <div class="rounded-lg border border-default bg-surface-card p-5">
              <span class="block font-mono text-xs text-muted">Total Customers</span>
              <span class="mt-1 block font-mono text-2xl font-bold text-primary">
                {metrics().totalCustomers}
              </span>
            </div>
            <div class="rounded-lg border border-default bg-surface-card p-5">
              <span class="block font-mono text-xs text-muted">Paid Customers</span>
              <span class="mt-1 block font-mono text-2xl font-bold text-primary">
                {metrics().paidCustomers}
              </span>
            </div>
            <div class="rounded-lg border border-default bg-surface-card p-5">
              <span class="block font-mono text-xs text-muted">Active Executors</span>
              <span class="mt-1 block font-mono text-2xl font-bold text-primary">
                {metrics().activeExecutors}
              </span>
            </div>
          </div>

          <div
            class="mb-8 rounded-lg border border-default bg-surface-card p-6"
            data-testid="revenue-split"
          >
            <h2 class="mb-4 font-mono text-lg font-semibold text-primary">Revenue Split</h2>
            <div class="grid grid-cols-1 gap-6 sm:grid-cols-2">
              <div>
                <div class="mb-2 flex items-center justify-between">
                  <span class="font-mono text-sm text-secondary">Seat Revenue</span>
                  <span class="font-mono text-sm text-primary">
                    {formatCurrency(metrics().seatRevenue)}
                  </span>
                </div>
                <div class="h-3 w-full rounded-full bg-surface-hover">
                  <div
                    class="h-3 rounded-full bg-brand-primary"
                    style={{ width: `${revenueSplit().seatPercent}%` }}
                  />
                </div>
                <span class="mt-1 block font-mono text-xs text-muted">
                  {revenueSplit().seatPercent}%
                </span>
              </div>
              <div>
                <div class="mb-2 flex items-center justify-between">
                  <span class="font-mono text-sm text-secondary">Executor Revenue</span>
                  <span class="font-mono text-sm text-primary">
                    {formatCurrency(metrics().executorRevenue)}
                  </span>
                </div>
                <div class="h-3 w-full rounded-full bg-surface-hover">
                  <div
                    class="h-3 rounded-full bg-purple-500"
                    style={{ width: `${revenueSplit().executorPercent}%` }}
                  />
                </div>
                <span class="mt-1 block font-mono text-xs text-muted">
                  {revenueSplit().executorPercent}%
                </span>
              </div>
            </div>
          </div>

          <div
            class="rounded-lg border border-default bg-surface-card p-6"
            data-testid="plan-breakdown"
          >
            <h2 class="mb-4 font-mono text-lg font-semibold text-primary">Revenue by Plan Tier</h2>
            <table class="w-full">
              <thead>
                <tr class="border-b border-default">
                  <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-secondary">
                    Plan
                  </th>
                  <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-secondary">
                    Customers
                  </th>
                  <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-secondary">
                    Revenue
                  </th>
                </tr>
              </thead>
              <tbody>
                {MOCK_PLAN_BREAKDOWN.map(row => (
                  <tr class="border-b border-subtle last:border-0">
                    <td class="px-4 py-3 font-mono text-sm text-primary">{row.plan}</td>
                    <td class="px-4 py-3 font-mono text-sm text-primary">{row.customers}</td>
                    <td class="px-4 py-3 font-mono text-sm text-primary">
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
