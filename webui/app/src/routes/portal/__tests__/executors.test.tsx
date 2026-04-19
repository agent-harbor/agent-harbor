/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M11: Managed Executors UI Tests
 *
 * Tests that the executors route component renders the Active Executors and
 * History tabs, the provision button, and executor table with correct headers.
 */

import { describe, it, expect, vi, afterEach } from 'vitest';
import { render, screen, cleanup, fireEvent } from '@solidjs/testing-library';

// Mock @solidjs/meta
vi.mock('@solidjs/meta', () => ({
  Title: ({ children }: any) => <title>{children}</title>,
}));

// Mock api client
vi.mock('~/lib/api', () => ({
  apiClient: {
    listMachineClasses: vi.fn(),
    listExecutors: vi.fn(),
    provisionExecutor: vi.fn(),
    stopExecutor: vi.fn(),
    startExecutor: vi.fn(),
    terminateExecutor: vi.fn(),
  },
}));

// Mock PlatformOnly to always show children
vi.mock('~/components/platform/PlatformOnly', () => ({
  PlatformOnly: ({ children }: any) => <>{children}</>,
}));

import ExecutorsRoute from '../executors';

describe('M11: Managed Executors UI', () => {
  afterEach(() => {
    cleanup();
  });

  // ===========================================================================
  // Tab rendering
  // ===========================================================================
  describe('Tab rendering', () => {
    it('renders Active Executors tab', () => {
      render(() => <ExecutorsRoute />);
      expect(screen.getByText('Active Executors')).toBeTruthy();
    });

    it('renders History tab', () => {
      render(() => <ExecutorsRoute />);
      expect(screen.getByText('History')).toBeTruthy();
    });

    it('shows active executors table by default', () => {
      render(() => <ExecutorsRoute />);
      const table = screen.getByTestId('active-executors-table');
      expect(table).toBeTruthy();
    });

    it('switches to history tab on click', async () => {
      render(() => <ExecutorsRoute />);
      const historyTab = screen.getByText('History');
      await fireEvent.click(historyTab);
      const table = screen.getByTestId('history-table');
      expect(table).toBeTruthy();
    });
  });

  // ===========================================================================
  // Provision button
  // ===========================================================================
  describe('Provision button', () => {
    it('renders provision button', () => {
      render(() => <ExecutorsRoute />);
      expect(screen.getByTestId('provision-button')).toBeTruthy();
      expect(screen.getByText('Provision Executor')).toBeTruthy();
    });
  });

  // ===========================================================================
  // Active executors table
  // ===========================================================================
  describe('Active executors table', () => {
    it('renders table headers', () => {
      render(() => <ExecutorsRoute />);
      const table = screen.getByTestId('active-executors-table');
      expect(table.textContent).toContain('Name');
      expect(table.textContent).toContain('Machine Class');
      expect(table.textContent).toContain('OS');
      expect(table.textContent).toContain('Region');
      expect(table.textContent).toContain('Status');
      expect(table.textContent).toContain('Uptime');
      expect(table.textContent).toContain('Running Cost');
      expect(table.textContent).toContain('Actions');
    });

    it('renders executor rows from mock data', () => {
      render(() => <ExecutorsRoute />);
      // Active executors (non-terminated) from mock data
      expect(screen.getByText('Dev Build Server')).toBeTruthy();
      expect(screen.getByText('CI Runner')).toBeTruthy();
    });

    it('shows status badges', () => {
      render(() => <ExecutorsRoute />);
      expect(screen.getByText('Running')).toBeTruthy();
      expect(screen.getByText('Provisioning')).toBeTruthy();
      expect(screen.getByText('Stopped')).toBeTruthy();
    });

    it('shows action buttons based on status', () => {
      render(() => <ExecutorsRoute />);
      // Running executor has Stop and Terminate
      const stopButtons = screen.getAllByText('Stop');
      expect(stopButtons.length).toBeGreaterThan(0);

      // Stopped executor has Start and Terminate
      const startButtons = screen.getAllByText('Start');
      expect(startButtons.length).toBeGreaterThan(0);

      const terminateButtons = screen.getAllByText('Terminate');
      expect(terminateButtons.length).toBeGreaterThan(0);
    });
  });

  // ===========================================================================
  // History table
  // ===========================================================================
  describe('History table', () => {
    it('renders history table headers', async () => {
      render(() => <ExecutorsRoute />);
      const historyTab = screen.getByText('History');
      await fireEvent.click(historyTab);

      const table = screen.getByTestId('history-table');
      expect(table.textContent).toContain('Name');
      expect(table.textContent).toContain('Machine Class');
      expect(table.textContent).toContain('Total Runtime');
      expect(table.textContent).toContain('Total Cost');
    });

    it('shows terminated executors in history', async () => {
      render(() => <ExecutorsRoute />);
      const historyTab = screen.getByText('History');
      await fireEvent.click(historyTab);

      expect(screen.getByText('Test Runner')).toBeTruthy();
    });
  });
});
