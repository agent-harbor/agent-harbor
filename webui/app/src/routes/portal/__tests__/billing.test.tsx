/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M8: Billing & Invoices Page (route shell) tests.
 *
 * Exercises the thin route shell + the real `BillingPage` rendered through the
 * `@agent-harbor/platform-contract/billing` seam (aliased to the platform
 * submodule in vitest.config.ts). The shell resolves the org id from the platform
 * context and injects the `apiClient` + a Stripe loader; here both are mocked so
 * the test drives the genuine load → render flow without a backend, mirroring the
 * M7 subscription route test.
 */

import { describe, it, expect, vi, afterEach, beforeEach } from 'vitest';
import { render, screen, cleanup, waitFor } from '@solidjs/testing-library';
import type { BillingPeriodSummary, Invoice, PaymentMethod } from '@agent-harbor/rest-client';

vi.mock('@solidjs/meta', () => ({
  Title: ({ children }: any) => <title>{children}</title>,
}));

// PlatformOnly always shows children (the `billing` capability is assumed on).
vi.mock('~/components/platform/PlatformOnly', () => ({
  PlatformOnly: ({ children }: any) => <>{children}</>,
}));

// The shell reads orgId + capabilities (stripe key) from usePlatform().
vi.mock('~/contexts/PlatformContext', () => ({
  usePlatform: () => ({
    user: () => ({ id: 'u-1', email: 'admin@example.com', orgId: 'org-1', orgRole: 'admin' }),
    // No publishable key → add-card button hidden, portal-only (keeps the unit
    // test independent of the Stripe SDK).
    capabilities: () => ({ mode: 'hosted', billing: true, stripePublishableKey: null }),
  }),
}));

const getBillingPeriodSummary = vi.fn();
const listInvoices = vi.fn();
const listPaymentMethods = vi.fn();
const getInvoicePdfUrl = vi.fn(
  (orgId: string, id: string) => `/api/v1/orgs/${orgId}/invoices/${id}/pdf`,
);
const createPortalSession = vi.fn();
const addPaymentMethod = vi.fn();
const setDefaultPaymentMethod = vi.fn();
const removePaymentMethod = vi.fn();

vi.mock('~/lib/api', () => ({
  apiClient: {
    getBillingPeriodSummary: (...a: unknown[]) => getBillingPeriodSummary(...a),
    listInvoices: (...a: unknown[]) => listInvoices(...a),
    listPaymentMethods: (...a: unknown[]) => listPaymentMethods(...a),
    getInvoicePdfUrl: (orgId: string, id: string) => getInvoicePdfUrl(orgId, id),
    createPortalSession: (...a: unknown[]) => createPortalSession(...a),
    addPaymentMethod: (...a: unknown[]) => addPaymentMethod(...a),
    setDefaultPaymentMethod: (...a: unknown[]) => setDefaultPaymentMethod(...a),
    removePaymentMethod: (...a: unknown[]) => removePaymentMethod(...a),
  },
}));

import BillingRoute from '../billing';

const SUMMARY: BillingPeriodSummary = {
  seatCharges: { count: 5, ratePerSeat: 1500, total: 7500 },
  executorCharges: [
    { machineClass: 'small (2 vCPU)', hours: 24.5, ratePerHour: 50, total: 1225 },
    { machineClass: 'large (8 vCPU)', hours: 8, ratePerHour: 200, total: 1600 },
  ],
  totalEstimate: 10325,
  periodStart: '2026-04-01T00:00:00Z',
  periodEnd: '2026-04-30T00:00:00Z',
};

const CARDS: PaymentMethod[] = [
  {
    id: 'pm-1',
    cardBrand: 'visa',
    cardLast4: '4242',
    cardExpMonth: 12,
    cardExpYear: 2027,
    isDefault: true,
  },
  {
    id: 'pm-2',
    cardBrand: 'mastercard',
    cardLast4: '5555',
    cardExpMonth: 6,
    cardExpYear: 2028,
    isDefault: false,
  },
];

const INVOICES: Invoice[] = [
  {
    id: 'inv-1',
    number: 'INV-0001',
    amountDue: 7500,
    amountPaid: 7500,
    currency: 'usd',
    status: 'paid',
    periodStart: '2026-01-01T00:00:00Z',
    periodEnd: '2026-01-31T00:00:00Z',
    pdfUrl: 'https://stripe.test/inv-1.pdf',
    createdAt: '2026-02-01T00:00:00Z',
  },
  {
    id: 'inv-2',
    number: 'INV-0002',
    amountDue: 8500,
    amountPaid: 8500,
    currency: 'usd',
    status: 'paid',
    periodStart: '2026-02-01T00:00:00Z',
    periodEnd: '2026-02-28T00:00:00Z',
    pdfUrl: 'https://stripe.test/inv-2.pdf',
    createdAt: '2026-03-01T00:00:00Z',
  },
  {
    id: 'inv-3',
    number: 'INV-0003',
    amountDue: 9800,
    amountPaid: 0,
    currency: 'usd',
    status: 'open',
    periodStart: '2026-03-01T00:00:00Z',
    periodEnd: '2026-03-31T00:00:00Z',
    pdfUrl: null, // null → falls back to the same-origin PDF endpoint
    createdAt: '2026-04-01T00:00:00Z',
  },
];

describe('M8: Billing route shell', () => {
  beforeEach(() => {
    getBillingPeriodSummary.mockResolvedValue(SUMMARY);
    listInvoices.mockResolvedValue(INVOICES);
    listPaymentMethods.mockResolvedValue(CARDS);
  });

  afterEach(() => {
    cleanup();
    vi.clearAllMocks();
  });

  // ===========================================================================
  // Current period summary section
  // ===========================================================================
  describe('Current period summary section', () => {
    it('loads the summary for the resolved org and renders seat charges + total', async () => {
      render(() => <BillingRoute />);

      await waitFor(() => expect(screen.getByTestId('current-period-section')).toBeTruthy());
      expect(getBillingPeriodSummary).toHaveBeenCalledWith('org-1');

      const section = screen.getByTestId('current-period-section');
      expect(section.textContent).toContain('Current Period Estimate');
      expect(screen.getByTestId('seat-detail').textContent).toBe('5 seats × $15.00/seat');
      expect(screen.getByTestId('seat-total').textContent).toBe('$75.00');
      // Total re-derived from line items: 7500 + 1225 + 1600 = $103.25.
      expect(screen.getByTestId('cost-total').textContent).toBe('$103.25');
    });

    it('renders the executor breakdown rows', async () => {
      render(() => <BillingRoute />);
      await waitFor(() => expect(screen.getByTestId('executor-breakdown')).toBeTruthy());

      const rows = screen.getAllByTestId('executor-row');
      expect(rows.length).toBe(2);
      const [smallRow, largeRow] = rows;
      expect(smallRow).toBeDefined();
      expect(largeRow).toBeDefined();
      expect(smallRow!.textContent).toContain('small (2 vCPU)');
      expect(smallRow!.textContent).toContain('24.5 hrs');
      expect(largeRow!.textContent).toContain('$16.00');
    });
  });

  // ===========================================================================
  // Payment methods section
  // ===========================================================================
  describe('Payment methods section', () => {
    it('renders the payment-method list from the API', async () => {
      render(() => <BillingRoute />);
      await waitFor(() => expect(screen.getByTestId('payment-methods-section')).toBeTruthy());
      expect(listPaymentMethods).toHaveBeenCalledWith('org-1');

      expect(screen.getByText('Visa ending in 4242')).toBeTruthy();
      expect(screen.getByText('Mastercard ending in 5555')).toBeTruthy();
      expect(screen.getByTestId('default-badge')).toBeTruthy();
      expect(screen.getByText('Manage in Stripe')).toBeTruthy();
    });

    it('offers set-default + remove for non-default cards only', async () => {
      render(() => <BillingRoute />);
      await waitFor(() => expect(screen.getByTestId('payment-methods-section')).toBeTruthy());

      // Only the non-default Mastercard exposes the actions (one each).
      expect(screen.getAllByTestId('set-default-button').length).toBe(1);
      expect(screen.getAllByTestId('remove-button').length).toBe(1);
    });

    it('hides the in-app add-card button when no Stripe key is configured', async () => {
      render(() => <BillingRoute />);
      await waitFor(() => expect(screen.getByTestId('payment-methods-section')).toBeTruthy());
      expect(screen.queryByTestId('add-card-button')).toBeNull();
    });
  });

  // ===========================================================================
  // Invoice history section
  // ===========================================================================
  describe('Invoice history section', () => {
    it('renders the invoice rows newest-first with correct amounts + statuses', async () => {
      render(() => <BillingRoute />);
      await waitFor(() => expect(screen.getByTestId('invoice-history-section')).toBeTruthy());
      expect(listInvoices).toHaveBeenCalledWith('org-1');

      const rows = screen.getAllByTestId('invoice-row');
      expect(rows.length).toBe(3);
      // Newest-first: INV-0003 (Apr) → INV-0002 (Mar) → INV-0001 (Feb).
      const numbers = screen.getAllByTestId('invoice-number').map(n => n.textContent);
      expect(numbers).toEqual(['INV-0003', 'INV-0002', 'INV-0001']);

      const amounts = screen.getAllByTestId('invoice-amount').map(a => a.textContent);
      expect(amounts).toEqual(['$98.00', '$85.00', '$75.00']);

      const statuses = screen.getAllByTestId('invoice-status').map(s => s.textContent);
      expect(statuses).toEqual(['Open', 'Paid', 'Paid']);
    });

    it('uses the hosted pdfUrl when present and the same-origin endpoint as fallback', async () => {
      render(() => <BillingRoute />);
      await waitFor(() => expect(screen.getByTestId('invoice-history-section')).toBeTruthy());

      const links = screen.getAllByTestId('invoice-pdf-link') as HTMLAnchorElement[];
      expect(links.length).toBe(3);
      const [newestInvoiceLink, , oldestInvoiceLink] = links;
      expect(newestInvoiceLink).toBeDefined();
      expect(oldestInvoiceLink).toBeDefined();
      // Newest (INV-0003) had a null pdfUrl → same-origin fallback resolver.
      expect(newestInvoiceLink!.getAttribute('href')).toBe('/api/v1/orgs/org-1/invoices/inv-3/pdf');
      // The paid invoices keep their Stripe-hosted links.
      expect(oldestInvoiceLink!.getAttribute('href')).toBe('https://stripe.test/inv-1.pdf');
      expect(getInvoicePdfUrl).toHaveBeenCalledWith('org-1', 'inv-3');
    });
  });
});
