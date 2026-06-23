/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M12: Admin Panel — Customer & Revenue Management UI Tests
 *
 * Tests that the admin route SHELLS render the commercial pages (resolved
 * through the `@agent-harbor/platform-contract/admin` seam) and that those pages
 * project the data fetched from the injected admin `apiClient`. The apiClient is
 * mocked to return sample data; the test awaits the page's `createResource` load
 * before asserting on the rendered sections.
 */

import { describe, it, expect, vi, afterEach } from 'vitest';
import { render, screen, cleanup, waitFor } from '@solidjs/testing-library';

vi.mock('@solidjs/meta', () => ({
  Title: ({ children }: any) => <title>{children}</title>,
}));

vi.mock('@solidjs/router', () => ({
  A: (props: any) => <a href={props.href}>{props.children}</a>,
  useParams: () => ({ orgId: 'org-1' }),
}));

const SAMPLE_CUSTOMERS = [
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
];

const SAMPLE_DETAIL = {
  ...SAMPLE_CUSTOMERS[0],
  members: [
    {
      userId: 'u-1',
      email: 'alice@acme.com',
      name: 'Alice Admin',
      role: 'owner',
      joinedAt: '2025-01-15T10:00:00Z',
    },
  ],
  subscriptionInfo: {
    id: 'sub-1',
    plan: 'team',
    status: 'active',
    seatsUsed: 5,
    seatsLimit: 50,
    currentPeriodEnd: '2026-05-15T00:00:00Z',
    cancelAtPeriodEnd: false,
  },
  recentInvoices: [],
};

const SAMPLE_FLEET = [
  {
    executorId: 'exec-1',
    orgName: 'Acme Corp',
    machineClass: 'small (2 vCPU)',
    os: 'linux',
    status: 'running',
    region: 'us-east-1',
    uptime: '3d 12h',
  },
];

const SAMPLE_REVENUE = {
  mrr: 69500,
  totalCustomers: 12,
  paidCustomers: 8,
  activeExecutors: 15,
  seatRevenue: 45000,
  executorRevenue: 24500,
};

// Mock the injected admin api client with the four admin methods.
vi.mock('~/lib/api', () => ({
  apiClient: {
    listAdminCustomers: vi.fn(async () => SAMPLE_CUSTOMERS),
    getAdminCustomerDetail: vi.fn(async () => SAMPLE_DETAIL),
    listAdminExecutorFleet: vi.fn(async () => SAMPLE_FLEET),
    getRevenueMetrics: vi.fn(async () => SAMPLE_REVENUE),
  },
}));

import CustomersIndexRoute from '../customers/index';
import CustomerDetailsRoute from '../customers/[orgId]';
import ExecutorFleetRoute from '../executors';
import RevenueDashboardRoute from '../revenue';

describe('M12: Admin Panel Pages', () => {
  afterEach(() => {
    cleanup();
  });

  describe('Customer list page', () => {
    it('renders the customer table with column headers', async () => {
      render(() => <CustomersIndexRoute />);
      const table = await screen.findByTestId('customer-table');
      expect(table.textContent).toContain('Organization');
      expect(table.textContent).toContain('Plan');
      expect(table.textContent).toContain('Seats');
      expect(table.textContent).toContain('MRR');
      expect(table.textContent).toContain('Executor Spend');
      expect(table.textContent).toContain('Status');
      expect(table.textContent).toContain('Created');
    });

    it('renders customer data rows from the injected api', async () => {
      render(() => <CustomersIndexRoute />);
      await waitFor(() => {
        const table = screen.getByTestId('customer-table');
        expect(table.textContent).toContain('Acme Corp');
        expect(table.textContent).toContain('Beta Industries');
      });
    });

    it('renders search and filter controls', () => {
      render(() => <CustomersIndexRoute />);
      expect(screen.getByTestId('customer-filters')).toBeTruthy();
    });
  });

  describe('Customer detail page', () => {
    it('renders org info card', async () => {
      render(() => <CustomerDetailsRoute />);
      const card = await screen.findByTestId('org-info-card');
      expect(card.textContent).toContain('Acme Corp');
      expect(card.textContent).toContain('acme-corp');
      expect(card.textContent).toContain('team');
    });

    it('renders members section', async () => {
      render(() => <CustomerDetailsRoute />);
      const section = await screen.findByTestId('members-section');
      expect(section.textContent).toContain('Members');
      expect(section.textContent).toContain('Alice Admin');
    });

    it('renders subscription section', async () => {
      render(() => <CustomerDetailsRoute />);
      const section = await screen.findByTestId('subscription-section');
      expect(section.textContent).toContain('Subscription');
    });

    it('renders invoices section', async () => {
      render(() => <CustomerDetailsRoute />);
      const section = await screen.findByTestId('invoices-section');
      expect(section.textContent).toContain('Recent Invoices');
    });
  });

  describe('Executor fleet page', () => {
    it('renders the fleet table with headers', async () => {
      render(() => <ExecutorFleetRoute />);
      const table = await screen.findByTestId('fleet-table');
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
      expect(summary.textContent).toContain('Total Active');
      expect(summary.textContent).toContain('Total Executors');
    });

    it('renders filter controls', () => {
      render(() => <ExecutorFleetRoute />);
      expect(screen.getByTestId('fleet-filters')).toBeTruthy();
    });
  });

  describe('Revenue dashboard page', () => {
    it('renders metric cards', async () => {
      render(() => <RevenueDashboardRoute />);
      const metrics = await screen.findByTestId('revenue-metrics');
      expect(metrics.textContent).toContain('Monthly Recurring Revenue');
      expect(metrics.textContent).toContain('Total Customers');
      expect(metrics.textContent).toContain('Paid Customers');
      expect(metrics.textContent).toContain('Active Executors');
    });

    it('renders the formatted MRR from the injected api', async () => {
      render(() => <RevenueDashboardRoute />);
      const mrr = await screen.findByTestId('revenue-mrr');
      expect(mrr.textContent).toContain('$695.00');
    });

    it('renders revenue split section', async () => {
      render(() => <RevenueDashboardRoute />);
      const split = await screen.findByTestId('revenue-split');
      expect(split.textContent).toContain('Seat Revenue');
      expect(split.textContent).toContain('Executor Revenue');
    });
  });
});
