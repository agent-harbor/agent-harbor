/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M9: Enhanced Usage Dashboard route-shell tests.
 *
 * Exercises the thin `/portal/usage` route shell in BOTH modes:
 *   - COMMERCIAL (billing capability on): the real `EnhancedUsagePage` rendered
 *     through the `@agent-harbor/platform-contract/usage` seam (aliased to the
 *     platform submodule in vitest.config.ts), driven against a mocked apiClient
 *     so the genuine load → chart render → CSV-export flow runs without a backend.
 *   - LOCAL / OSS (billing capability off): the core usage view
 *     (`PortalUsageChart`), with the enhanced page NEVER mounted.
 *
 * The platform capabilities are swapped per-test via a mutable holder so a single
 * mocked `usePlatform` serves both modes — mirroring the M8 billing route test.
 */

import { describe, it, expect, vi, afterEach, beforeEach } from 'vitest';
import { render, screen, cleanup, waitFor, fireEvent } from '@solidjs/testing-library';
import type { SeatUsageData, ExecutorUsageData } from '@agent-harbor/rest-client';

vi.mock('@solidjs/meta', () => ({
  Title: ({ children }: any) => <title>{children}</title>,
}));

// Mutable capability/user holder swapped per-test.
const platformState = {
  billing: true,
  orgId: 'org-1' as string | undefined,
};

vi.mock('~/contexts/PlatformContext', () => ({
  usePlatform: () => ({
    user: () => (platformState.orgId ? { id: 'u-1', orgId: platformState.orgId } : null),
    capabilities: () => ({ mode: 'hosted', billing: platformState.billing }),
  }),
}));

// Core usage view dependency — stub PortalUsageChart so the local-mode assertion
// is independent of the portal API client.
vi.mock('~/components/portal', () => ({
  PortalUsageChart: () => <div data-testid="portal-usage-chart">Core chart</div>,
}));

const getSeatUsage = vi.fn();
const getExecutorUsage = vi.fn();
type UsageExportParams = { format: string };
const getUsageExportUrl = vi.fn((orgId: string, params: UsageExportParams) => {
  const format = encodeURIComponent(params.format);
  return `/api/v1/orgs/${orgId}/usage/export?format=${format}`;
});
const exportUsage = vi.fn();

vi.mock('~/lib/api', () => ({
  apiClient: {
    getSeatUsage: (...a: unknown[]) => getSeatUsage(...a),
    getExecutorUsage: (...a: unknown[]) => getExecutorUsage(...a),
    getUsageExportUrl: (orgId: string, params: UsageExportParams) =>
      getUsageExportUrl(orgId, params),
    exportUsage: (...a: unknown[]) => exportUsage(...a),
  },
}));

import UsageRoute from '../usage';

const SEATS: SeatUsageData = {
  dataPoints: [
    { date: '2026-04-01', value: 4 },
    { date: '2026-04-02', value: 5 },
    { date: '2026-04-03', value: 6 },
  ],
  currentSeats: 6,
  seatLimit: 10,
};

const EXECUTORS: ExecutorUsageData = {
  dataPoints: [
    { date: '2026-04-01', value: 1.5 },
    { date: '2026-04-02', value: 2.0 },
    { date: '2026-04-03', value: 3.0 },
  ],
  byMachineClass: {
    small: { hours: 4.5, cost: 225 },
    large: { hours: 2.0, cost: 400 },
  },
  byProject: [
    { id: 'p1', label: 'web', hours: 4, cost: 400 },
    { id: 'p2', label: 'api', hours: 2.5, cost: 225 },
  ],
  byMember: [{ id: 'm1', label: 'alice@example.com', hours: 6.5, cost: 625 }],
};

beforeEach(() => {
  platformState.billing = true;
  platformState.orgId = 'org-1';
  getSeatUsage.mockReset().mockResolvedValue(SEATS);
  getExecutorUsage.mockReset().mockResolvedValue(EXECUTORS);
  getUsageExportUrl.mockClear();
  exportUsage.mockReset().mockResolvedValue(new Blob(['']));
});

afterEach(() => cleanup());

describe('M9: usage route shell — commercial mode', () => {
  it('renders the enhanced page with seat stats + chart from API data', async () => {
    render(() => <UsageRoute />);

    await waitFor(() => expect(screen.getByTestId('seat-stats')).toBeTruthy());

    // Seat stat cards reflect the loaded data.
    const stats = screen.getByTestId('seat-stats');
    expect(stats.textContent).toContain('6 seats'); // current seats
    expect(stats.textContent).toContain('of 10 limit');

    // The seats line chart rendered a marker dot per data point.
    expect(screen.getByTestId('seats-chart-svg')).toBeTruthy();
    expect(screen.getAllByTestId('seats-chart-point')).toHaveLength(3);

    expect(getSeatUsage).toHaveBeenCalledWith('org-1', { days: 30 });
    expect(getExecutorUsage).toHaveBeenCalledWith('org-1', { days: 30 });
  });

  it('switches to the Executors tab and shows charts + breakdowns', async () => {
    render(() => <UsageRoute />);
    await waitFor(() => expect(screen.getByTestId('enhanced-usage-page')).toBeTruthy());

    fireEvent.click(screen.getByTestId('tab-executors'));

    await waitFor(() => expect(screen.getByTestId('executors-content')).toBeTruthy());

    // Executor hours bar chart + cost-accumulation line chart present.
    expect(screen.getByTestId('executor-hours-chart-svg')).toBeTruthy();
    expect(screen.getByTestId('cost-accumulation-chart-svg')).toBeTruthy();

    // Machine-class breakdown sorted by cost (large $4.00 first).
    const classRows = screen.getAllByTestId('machine-class-row');
    expect(classRows).toHaveLength(2);
    const [topClassRow] = classRows;
    expect(topClassRow).toBeDefined();
    expect(topClassRow!.textContent).toContain('large');
    expect(topClassRow!.textContent).toContain('$4.00');

    // Project + member attribution breakdowns render.
    expect(screen.getAllByTestId('project-breakdown-row')).toHaveLength(2);
    expect(screen.getAllByTestId('member-breakdown-row')).toHaveLength(1);
    expect(screen.getByTestId('member-breakdown').textContent).toContain('alice@example.com');
  });

  it('reloads with a new window when the date range changes', async () => {
    render(() => <UsageRoute />);
    await waitFor(() => expect(screen.getByTestId('enhanced-usage-page')).toBeTruthy());

    getSeatUsage.mockClear();
    fireEvent.click(screen.getByTestId('range-7d'));

    await waitFor(() => expect(getSeatUsage).toHaveBeenCalledWith('org-1', { days: 7 }));
  });

  it('triggers a CSV export via the same-origin export URL', async () => {
    const onExports: Array<{ url: string; filename: string }> = [];
    // The shell's EnhancedUsagePage uses the default <a download> trigger; assert
    // through the export URL builder being called with the right org + format.
    render(() => <UsageRoute />);
    await waitFor(() => expect(screen.getByTestId('enhanced-usage-page')).toBeTruthy());

    // Stub the anchor click so jsdom does not attempt a navigation.
    const clickSpy = vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(function (
      this: HTMLAnchorElement,
    ) {
      onExports.push({ url: this.href, filename: this.download });
    });

    fireEvent.click(screen.getByTestId('export-csv-btn'));

    expect(getUsageExportUrl).toHaveBeenCalled();
    const firstCall = getUsageExportUrl.mock.calls[0];
    expect(firstCall).toBeDefined();
    const [orgArg, paramsArg] = firstCall!;
    expect(orgArg).toBe('org-1');
    expect(paramsArg.format).toBe('csv');
    expect(onExports).toHaveLength(1);
    expect(onExports[0]!.filename).toMatch(/^usage-\d{4}-\d{2}-\d{2}\.csv$/);
    clickSpy.mockRestore();
  });

  it('shows an error banner when the load fails', async () => {
    getExecutorUsage.mockRejectedValueOnce(new Error('backend down'));
    render(() => <UsageRoute />);
    await waitFor(() => expect(screen.getByTestId('usage-error')).toBeTruthy());
    expect(screen.getByTestId('usage-error').textContent).toContain('backend down');
  });

  it('shows the no-org message when the user has no org', async () => {
    platformState.orgId = undefined;
    render(() => <UsageRoute />);
    await waitFor(() => expect(screen.getByTestId('usage-no-org')).toBeTruthy());
    expect(screen.queryByTestId('enhanced-usage-page')).toBeNull();
  });
});

describe('M9: usage route shell — local/OSS mode', () => {
  it('renders the core usage view and NEVER the enhanced page', async () => {
    platformState.billing = false;
    render(() => <UsageRoute />);

    expect(screen.getByTestId('core-usage-view')).toBeTruthy();
    expect(screen.getByTestId('portal-usage-chart')).toBeTruthy();
    expect(screen.queryByTestId('enhanced-usage-page')).toBeNull();
    // No platform usage reads happen in local mode.
    expect(getSeatUsage).not.toHaveBeenCalled();
  });
});
