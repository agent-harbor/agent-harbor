/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M12: Admin Panel — Customer & Revenue Management UI Tests
 *
 * Tests that the admin route components render their key sections:
 * customer table, org info card, executor fleet table, and revenue metric cards.
 */

import { describe, it, expect, vi, afterEach } from 'vitest';
import { render, screen, cleanup } from '@solidjs/testing-library';

// Mock @solidjs/meta
vi.mock('@solidjs/meta', () => ({
  Title: ({ children }: any) => <title>{children}</title>,
}));

// Mock @solidjs/router
vi.mock('@solidjs/router', () => ({
  A: (props: any) => <a href={props.href}>{props.children}</a>,
}));

// Mock api client
vi.mock('~/lib/api', () => ({
  apiClient: {},
}));

// Mock PlatformOnly to always show children
vi.mock('~/components/platform/PlatformOnly', () => ({
  PlatformOnly: ({ children }: any) => <>{children}</>,
}));

import CustomersIndexRoute from '../customers/index';
import CustomerDetailsRoute from '../customers/[orgId]';
import ExecutorFleetRoute from '../executors';
import RevenueDashboardRoute from '../revenue';

describe('M12: Admin Panel Pages', () => {
  afterEach(() => {
    cleanup();
  });

  // ===========================================================================
  // Customer list
  // ===========================================================================
  describe('Customer list page', () => {
    it('renders the customer table with headers', () => {
      render(() => <CustomersIndexRoute />);

      const table = screen.getByTestId('customer-table');
      expect(table).toBeTruthy();
      expect(table.textContent).toContain('Org Name');
      expect(table.textContent).toContain('Plan');
      expect(table.textContent).toContain('Seats');
      expect(table.textContent).toContain('MRR');
      expect(table.textContent).toContain('Executor Spend');
      expect(table.textContent).toContain('Status');
      expect(table.textContent).toContain('Created');
    });

    it('renders customer data rows', () => {
      render(() => <CustomersIndexRoute />);

      const table = screen.getByTestId('customer-table');
      expect(table.textContent).toContain('Acme Corp');
      expect(table.textContent).toContain('Beta Industries');
    });

    it('renders search and filter controls', () => {
      render(() => <CustomersIndexRoute />);

      const filters = screen.getByTestId('customer-filters');
      expect(filters).toBeTruthy();
    });
  });

  // ===========================================================================
  // Customer detail
  // ===========================================================================
  describe('Customer detail page', () => {
    it('renders org info card', () => {
      render(() => <CustomerDetailsRoute />);

      const card = screen.getByTestId('org-info-card');
      expect(card).toBeTruthy();
      expect(card.textContent).toContain('Acme Corp');
      expect(card.textContent).toContain('acme-corp');
      expect(card.textContent).toContain('team');
    });

    it('renders members section', () => {
      render(() => <CustomerDetailsRoute />);

      const section = screen.getByTestId('members-section');
      expect(section).toBeTruthy();
      expect(section.textContent).toContain('Members');
      expect(section.textContent).toContain('Alice Admin');
    });

    it('renders subscription section', () => {
      render(() => <CustomerDetailsRoute />);

      const section = screen.getByTestId('subscription-section');
      expect(section).toBeTruthy();
      expect(section.textContent).toContain('Subscription');
    });

    it('renders invoices section', () => {
      render(() => <CustomerDetailsRoute />);

      const section = screen.getByTestId('invoices-section');
      expect(section).toBeTruthy();
      expect(section.textContent).toContain('Recent Invoices');
    });
  });

  // ===========================================================================
  // Executor fleet
  // ===========================================================================
  describe('Executor fleet page', () => {
    it('renders the fleet table with headers', () => {
      render(() => <ExecutorFleetRoute />);

      const table = screen.getByTestId('fleet-table');
      expect(table).toBeTruthy();
      expect(table.textContent).toContain('Executor ID');
      expect(table.textContent).toContain('Org');
      expect(table.textContent).toContain('Machine Class');
      expect(table.textContent).toContain('OS');
      expect(table.textContent).toContain('Region');
      expect(table.textContent).toContain('Status');
      expect(table.textContent).toContain('Uptime');
    });

    it('renders fleet summary stats', () => {
      render(() => <ExecutorFleetRoute />);

      const summary = screen.getByTestId('fleet-summary');
      expect(summary).toBeTruthy();
      expect(summary.textContent).toContain('Total Active');
      expect(summary.textContent).toContain('Total Executors');
    });

    it('renders filter controls', () => {
      render(() => <ExecutorFleetRoute />);

      const filters = screen.getByTestId('fleet-filters');
      expect(filters).toBeTruthy();
    });
  });

  // ===========================================================================
  // Revenue dashboard
  // ===========================================================================
  describe('Revenue dashboard page', () => {
    it('renders metric cards', () => {
      render(() => <RevenueDashboardRoute />);

      const metrics = screen.getByTestId('revenue-metrics');
      expect(metrics).toBeTruthy();
      expect(metrics.textContent).toContain('Monthly Recurring Revenue');
      expect(metrics.textContent).toContain('Total Customers');
      expect(metrics.textContent).toContain('Paid Customers');
      expect(metrics.textContent).toContain('Active Executors');
    });

    it('renders revenue split section', () => {
      render(() => <RevenueDashboardRoute />);

      const split = screen.getByTestId('revenue-split');
      expect(split).toBeTruthy();
      expect(split.textContent).toContain('Seat Revenue');
      expect(split.textContent).toContain('Executor Revenue');
    });

    it('renders plan breakdown table', () => {
      render(() => <RevenueDashboardRoute />);

      const breakdown = screen.getByTestId('plan-breakdown');
      expect(breakdown).toBeTruthy();
      expect(breakdown.textContent).toContain('Revenue by Plan Tier');
      expect(breakdown.textContent).toContain('Free');
      expect(breakdown.textContent).toContain('Team');
      expect(breakdown.textContent).toContain('Enterprise');
    });
  });
});
