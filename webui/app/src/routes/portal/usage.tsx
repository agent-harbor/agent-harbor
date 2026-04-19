/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Enhanced Usage Dashboard (M9)
 *
 * Displays usage statistics with two tabs (Control Plane, Executors),
 * date range filtering, stats cards, and CSV export.
 */

import { createSignal, For, Show } from 'solid-js';
import { Title } from '@solidjs/meta';
import { PortalUsageChart } from '~/components/portal';
import {
  filterDataByRange,
  calculateAverage,
  calculatePeak,
  formatUsageValue,
  generateCsvContent,
  type UsageTab,
  type DateRange,
} from '@agent-harbor/platform/src/viewmodel/usage-vm';
import { formatCurrency } from '@agent-harbor/platform/src/viewmodel/billing-vm';
import { apiClient } from '~/lib/api';
import type { SeatUsageData, ExecutorUsageData, UsageDataPoint } from '~/lib/api';

// =============================================================================
// Mock data — will be replaced with real API calls once org context is wired
// =============================================================================

const MOCK_ORG_ID = 'org-1';

function generateMockDates(days: number): UsageDataPoint[] {
  const points: UsageDataPoint[] = [];
  for (let i = days; i >= 0; i--) {
    const d = new Date();
    d.setDate(d.getDate() - i);
    points.push({
      date: d.toISOString().slice(0, 10),
      value: Math.floor(Math.random() * 8) + 2,
    });
  }
  return points;
}

const MOCK_SEAT_DATA: SeatUsageData = {
  dataPoints: generateMockDates(90),
  currentSeats: 5,
  seatLimit: 10,
};

const MOCK_EXECUTOR_DATA: ExecutorUsageData = {
  dataPoints: generateMockDates(90).map(dp => ({
    ...dp,
    value: Math.round(Math.random() * 20 * 10) / 10,
  })),
  byMachineClass: {
    'small (2 vCPU)': { hours: 124.5, cost: 6225 },
    'medium (4 vCPU)': { hours: 48.0, cost: 4800 },
    'large (8 vCPU)': { hours: 16.0, cost: 3200 },
  },
};

// =============================================================================
// Component
// =============================================================================

export default function PortalUsagePage() {
  const [activeTab, setActiveTab] = createSignal<UsageTab>('control-plane');
  const [dateRange, setDateRange] = createSignal<DateRange>('30d');

  // ---------------------------------------------------------------------------
  // Derived data
  // ---------------------------------------------------------------------------

  const filteredSeatData = () => filterDataByRange(MOCK_SEAT_DATA.dataPoints, dateRange());
  const filteredExecutorData = () => filterDataByRange(MOCK_EXECUTOR_DATA.dataPoints, dateRange());

  const seatAvg = () => calculateAverage(filteredSeatData());
  const seatPeak = () => calculatePeak(filteredSeatData());

  const totalExecutorHours = () => filteredExecutorData().reduce((sum, dp) => sum + dp.value, 0);
  const totalExecutorCost = () => {
    const total = Object.values(MOCK_EXECUTOR_DATA.byMachineClass).reduce(
      (sum, mc) => sum + mc.cost,
      0,
    );
    return total;
  };

  // ---------------------------------------------------------------------------
  // CSV export
  // ---------------------------------------------------------------------------

  function handleExportCsv() {
    const csv = generateCsvContent(MOCK_SEAT_DATA, MOCK_EXECUTOR_DATA);
    const blob = new Blob([csv], { type: 'text/csv' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = `usage-${new Date().toISOString().slice(0, 10)}.csv`;
    a.click();
    URL.revokeObjectURL(url);
  }

  // ---------------------------------------------------------------------------
  // Date range buttons
  // ---------------------------------------------------------------------------

  const DATE_RANGES: { label: string; value: DateRange }[] = [
    { label: '7d', value: '7d' },
    { label: '30d', value: '30d' },
    { label: '90d', value: '90d' },
  ];

  return (
    <>
      <Title>Usage - Agent Harbor Portal</Title>
      <div class="space-y-6">
        {/* Header */}
        <div class="flex items-center justify-between">
          <div>
            <h1 class="text-2xl font-bold text-white">Usage Statistics</h1>
            <p class="mt-1 text-sm text-gray-400">
              Monitor your resource usage and quota consumption.
            </p>
          </div>
          <button
            data-testid="export-csv-btn"
            onClick={handleExportCsv}
            class="inline-flex items-center rounded-md border border-gray-700 bg-gray-800 px-4 py-2 text-sm font-medium text-gray-300 hover:bg-gray-700 transition-colors"
          >
            <svg class="mr-2 h-4 w-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
              <path
                stroke-linecap="round"
                stroke-linejoin="round"
                stroke-width="2"
                d="M12 10v6m0 0l-3-3m3 3l3-3m2 8H7a2 2 0 01-2-2V5a2 2 0 012-2h5.586a1 1 0 01.707.293l5.414 5.414a1 1 0 01.293.707V19a2 2 0 01-2 2z"
              />
            </svg>
            Export CSV
          </button>
        </div>

        {/* Tabs */}
        <div class="border-b border-gray-800">
          <nav class="-mb-px flex space-x-8" aria-label="Usage tabs">
            <button
              data-testid="tab-control-plane"
              onClick={() => setActiveTab('control-plane')}
              class={`whitespace-nowrap border-b-2 px-1 py-3 text-sm font-medium transition-colors ${
                activeTab() === 'control-plane'
                  ? 'border-brand text-brand'
                  : 'border-transparent text-gray-400 hover:border-gray-600 hover:text-gray-300'
              }`}
            >
              Control Plane
            </button>
            <button
              data-testid="tab-executors"
              onClick={() => setActiveTab('executors')}
              class={`whitespace-nowrap border-b-2 px-1 py-3 text-sm font-medium transition-colors ${
                activeTab() === 'executors'
                  ? 'border-brand text-brand'
                  : 'border-transparent text-gray-400 hover:border-gray-600 hover:text-gray-300'
              }`}
            >
              Executors
            </button>
          </nav>
        </div>

        {/* Date range selector */}
        <div class="flex items-center space-x-2" data-testid="date-range-selector">
          <span class="text-sm text-gray-400">Period:</span>
          <For each={DATE_RANGES}>
            {r => (
              <button
                data-testid={`range-${r.value}`}
                onClick={() => setDateRange(r.value)}
                class={`rounded-md px-3 py-1.5 text-sm font-medium transition-colors ${
                  dateRange() === r.value
                    ? 'bg-brand/20 text-brand'
                    : 'bg-gray-800 text-gray-400 hover:bg-gray-700 hover:text-gray-300'
                }`}
              >
                {r.label}
              </button>
            )}
          </For>
        </div>

        {/* Control Plane tab */}
        <Show when={activeTab() === 'control-plane'}>
          <div class="space-y-6" data-testid="control-plane-content">
            {/* Stats cards */}
            <div class="grid grid-cols-1 gap-4 sm:grid-cols-3" data-testid="seat-stats">
              <StatCard
                title="Current Seats"
                value={formatUsageValue(MOCK_SEAT_DATA.currentSeats, 'seats')}
                subtitle={`of ${MOCK_SEAT_DATA.seatLimit} limit`}
              />
              <StatCard
                title="Average"
                value={formatUsageValue(Math.round(seatAvg() * 10) / 10, 'seats')}
                subtitle={`over ${dateRange()}`}
              />
              <StatCard
                title="Peak"
                value={formatUsageValue(seatPeak(), 'seats')}
                subtitle={`over ${dateRange()}`}
              />
            </div>

            {/* Seat usage table (simple bar representation) */}
            <div class="rounded-xl border border-gray-800 bg-gray-900 p-6 shadow-sm">
              <h3 class="mb-4 text-sm font-medium text-white">
                Active Seats Over Time ({dateRange()})
              </h3>
              <div class="space-y-1">
                <For each={filteredSeatData().slice(-14)}>
                  {dp => (
                    <div class="flex items-center gap-3 text-xs">
                      <span class="w-20 text-gray-500">{dp.date.slice(5)}</span>
                      <div class="flex-1">
                        <div
                          class="h-4 rounded bg-brand/60 transition-all"
                          style={{
                            width: `${Math.min((dp.value / MOCK_SEAT_DATA.seatLimit) * 100, 100)}%`,
                          }}
                        />
                      </div>
                      <span class="w-8 text-right text-gray-400">{dp.value}</span>
                    </div>
                  )}
                </For>
              </div>
            </div>

            {/* Existing usage chart */}
            <PortalUsageChart />
          </div>
        </Show>

        {/* Executors tab */}
        <Show when={activeTab() === 'executors'}>
          <div class="space-y-6" data-testid="executors-content">
            {/* Stats cards */}
            <div class="grid grid-cols-1 gap-4 sm:grid-cols-2" data-testid="executor-stats">
              <StatCard
                title="Total Hours"
                value={formatUsageValue(Math.round(totalExecutorHours() * 10) / 10, 'hours')}
                subtitle={`over ${dateRange()}`}
              />
              <StatCard
                title="Total Cost"
                value={formatCurrency(totalExecutorCost())}
                subtitle="current period"
              />
            </div>

            {/* Machine class breakdown table */}
            <div class="rounded-xl border border-gray-800 bg-gray-900 p-6 shadow-sm">
              <h3 class="mb-4 text-sm font-medium text-white">Hours by Machine Class</h3>
              <table class="w-full text-sm" data-testid="machine-class-table">
                <thead>
                  <tr class="border-b border-gray-800 text-left text-gray-500">
                    <th class="pb-3 font-medium">Machine Class</th>
                    <th class="pb-3 font-medium text-right">Hours</th>
                    <th class="pb-3 font-medium text-right">Cost</th>
                  </tr>
                </thead>
                <tbody>
                  <For each={Object.entries(MOCK_EXECUTOR_DATA.byMachineClass)}>
                    {([className, data]) => (
                      <tr class="border-b border-gray-800/50">
                        <td class="py-3 text-gray-300">{className}</td>
                        <td class="py-3 text-right text-gray-400">
                          {formatUsageValue(data.hours, 'hours')}
                        </td>
                        <td class="py-3 text-right text-gray-400">{formatCurrency(data.cost)}</td>
                      </tr>
                    )}
                  </For>
                </tbody>
              </table>
            </div>
          </div>
        </Show>
      </div>
    </>
  );
}

// =============================================================================
// Stat card (local helper)
// =============================================================================

function StatCard(props: { title: string; value: string; subtitle?: string }) {
  return (
    <div class="rounded-xl border border-gray-800 bg-gray-900 p-6 shadow-sm hover:shadow-[0_0_15px_rgba(0,255,247,0.06)] transition-all duration-200">
      <p class="text-sm font-medium text-gray-500">{props.title}</p>
      <p class="mt-1 text-2xl font-semibold text-white">{props.value}</p>
      <Show when={props.subtitle}>
        <p class="mt-1 text-xs text-gray-500">{props.subtitle}</p>
      </Show>
    </div>
  );
}
