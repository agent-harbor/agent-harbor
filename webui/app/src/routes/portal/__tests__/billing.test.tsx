/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M8: Billing & Invoices UI Tests
 *
 * Tests that the billing route component renders the current period summary,
 * payment methods section, and invoice history table.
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
    createPortalSession: vi.fn(),
    setDefaultPaymentMethod: vi.fn(),
    removePaymentMethod: vi.fn(),
    addPaymentMethod: vi.fn(),
    listInvoices: vi.fn(),
    getBillingPeriodSummary: vi.fn(),
  },
}));

// Mock PlatformOnly to always show children
vi.mock('~/components/platform/PlatformOnly', () => ({
  PlatformOnly: ({ children }: any) => <>{children}</>,
}));

import BillingRoute from '../billing';

describe('M8: Billing & Invoices UI', () => {
  afterEach(() => {
    cleanup();
  });

  // ===========================================================================
  // Current period summary section
  // ===========================================================================
  describe('Current period summary section', () => {
    it('renders current period estimate', () => {
      render(() => <BillingRoute />);

      const section = screen.getByTestId('current-period-section');
      expect(section).toBeTruthy();
      expect(section.textContent).toContain('Current Period Estimate');
    });

    it('displays seat charges', () => {
      render(() => <BillingRoute />);

      const section = screen.getByTestId('current-period-section');
      expect(section.textContent).toContain('Seat Charges');
      expect(section.textContent).toContain('5 seats');
    });

    it('displays estimated total', () => {
      render(() => <BillingRoute />);

      const section = screen.getByTestId('current-period-section');
      expect(section.textContent).toContain('Estimated Total');
    });
  });

  // ===========================================================================
  // Payment methods section
  // ===========================================================================
  describe('Payment methods section', () => {
    it('renders payment methods section', () => {
      render(() => <BillingRoute />);

      const section = screen.getByTestId('payment-methods-section');
      expect(section).toBeTruthy();
      expect(screen.getByText('Payment Methods')).toBeTruthy();
    });

    it('shows card info with default badge', () => {
      render(() => <BillingRoute />);

      expect(screen.getByText('Visa ending in 4242')).toBeTruthy();
      expect(screen.getByText('Default')).toBeTruthy();
    });

    it('shows add payment method button', () => {
      render(() => <BillingRoute />);

      expect(screen.getByText('Add Payment Method')).toBeTruthy();
    });

    it('shows manage in stripe button', () => {
      render(() => <BillingRoute />);

      expect(screen.getByText('Manage in Stripe')).toBeTruthy();
    });

    it('shows set default and remove for non-default cards', () => {
      render(() => <BillingRoute />);

      expect(screen.getByText('Set Default')).toBeTruthy();
      expect(screen.getByText('Remove')).toBeTruthy();
    });
  });

  // ===========================================================================
  // Invoice history section
  // ===========================================================================
  describe('Invoice history section', () => {
    it('renders invoice history table with headers', () => {
      render(() => <BillingRoute />);

      const section = screen.getByTestId('invoice-history-section');
      expect(section).toBeTruthy();
      expect(section.textContent).toContain('Invoice #');
      expect(section.textContent).toContain('Date');
      expect(section.textContent).toContain('Amount');
      expect(section.textContent).toContain('Status');
      expect(section.textContent).toContain('Actions');
    });

    it('renders invoice rows', () => {
      render(() => <BillingRoute />);

      expect(screen.getByText('INV-0001')).toBeTruthy();
      expect(screen.getByText('INV-0002')).toBeTruthy();
      expect(screen.getByText('INV-0003')).toBeTruthy();
    });

    it('shows status badges with correct labels', () => {
      render(() => <BillingRoute />);

      const section = screen.getByTestId('invoice-history-section');
      expect(section.textContent).toContain('Paid');
      expect(section.textContent).toContain('Open');
    });

    it('uses correct colors for status badges', () => {
      render(() => <BillingRoute />);

      const section = screen.getByTestId('invoice-history-section');
      // Check that paid badges have green styling
      const badges = section.querySelectorAll('.text-green-400');
      expect(badges.length).toBeGreaterThan(0);

      // Check that open badges have yellow styling
      const yellowBadges = section.querySelectorAll('.text-yellow-400');
      expect(yellowBadges.length).toBeGreaterThan(0);
    });

    it('shows download PDF links for invoices with pdfUrl', () => {
      render(() => <BillingRoute />);

      const links = screen.getAllByText('Download PDF');
      // 2 of 3 mock invoices have pdfUrl
      expect(links.length).toBe(2);
    });

    it('shows load more button', () => {
      render(() => <BillingRoute />);

      expect(screen.getByText('Load More')).toBeTruthy();
    });
  });
});
