/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M9: Enhanced Usage Dashboard Tests
 *
 * Tests that the usage page renders tabs, date range buttons, stats cards,
 * and the export CSV button.
 */

import { describe, it, expect, vi, afterEach } from 'vitest';
import { render, screen, cleanup } from '@solidjs/testing-library';

// Mock @solidjs/meta
vi.mock('@solidjs/meta', () => ({
  Title: ({ children }: any) => <title>{children}</title>,
}));

// Mock api client
vi.mock('~/lib/api', () => ({
  apiClient: {
    getSeatUsage: vi.fn(),
    getExecutorUsage: vi.fn(),
    exportUsage: vi.fn(),
  },
}));

// Mock PortalUsageChart to avoid its internal API calls
vi.mock('~/components/portal', () => ({
  PortalUsageChart: () => <div data-testid="portal-usage-chart">Chart</div>,
}));

import UsagePage from '../usage';

describe('M9: Enhanced Usage Dashboard', () => {
  afterEach(() => {
    cleanup();
  });

  // ===========================================================================
  // Tabs
  // ===========================================================================
  describe('Tabs', () => {
    it('renders Control Plane tab', () => {
      render(() => <UsagePage />);
      expect(screen.getByTestId('tab-control-plane')).toBeTruthy();
      expect(screen.getByTestId('tab-control-plane').textContent).toContain('Control Plane');
    });

    it('renders Executors tab', () => {
      render(() => <UsagePage />);
      expect(screen.getByTestId('tab-executors')).toBeTruthy();
      expect(screen.getByTestId('tab-executors').textContent).toContain('Executors');
    });

    it('shows control plane content by default', () => {
      render(() => <UsagePage />);
      expect(screen.getByTestId('control-plane-content')).toBeTruthy();
    });
  });

  // ===========================================================================
  // Date range selector
  // ===========================================================================
  describe('Date range selector', () => {
    it('renders 7d button', () => {
      render(() => <UsagePage />);
      expect(screen.getByTestId('range-7d')).toBeTruthy();
    });

    it('renders 30d button', () => {
      render(() => <UsagePage />);
      expect(screen.getByTestId('range-30d')).toBeTruthy();
    });

    it('renders 90d button', () => {
      render(() => <UsagePage />);
      expect(screen.getByTestId('range-90d')).toBeTruthy();
    });
  });

  // ===========================================================================
  // Export CSV
  // ===========================================================================
  describe('Export CSV', () => {
    it('renders Export CSV button', () => {
      render(() => <UsagePage />);
      expect(screen.getByTestId('export-csv-btn')).toBeTruthy();
      expect(screen.getByTestId('export-csv-btn').textContent).toContain('Export CSV');
    });
  });

  // ===========================================================================
  // Stats cards
  // ===========================================================================
  describe('Stats cards', () => {
    it('renders seat stats cards on control plane tab', () => {
      render(() => <UsagePage />);
      const stats = screen.getByTestId('seat-stats');
      expect(stats).toBeTruthy();
      expect(stats.textContent).toContain('Current Seats');
      expect(stats.textContent).toContain('Average');
      expect(stats.textContent).toContain('Peak');
    });
  });
});
