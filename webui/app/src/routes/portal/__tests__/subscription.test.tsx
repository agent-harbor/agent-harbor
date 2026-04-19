/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M7: Subscription & Plan UI Tests
 *
 * Tests that the subscription route component renders plan comparison cards,
 * current plan section, and payment methods section.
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
    getSubscription: vi.fn(),
    createCheckoutSession: vi.fn(),
    cancelSubscription: vi.fn(),
    listPaymentMethods: vi.fn(),
    createPortalSession: vi.fn(),
  },
}));

// Mock PlatformOnly to always show children
vi.mock('~/components/platform/PlatformOnly', () => ({
  PlatformOnly: ({ children }: any) => <>{children}</>,
}));

import SubscriptionRoute from '../subscription';

describe('M7: Subscription & Plan UI', () => {
  afterEach(() => {
    cleanup();
  });

  // ===========================================================================
  // Current plan section
  // ===========================================================================
  describe('Current plan section', () => {
    it('renders current plan badge and seat usage', () => {
      render(() => <SubscriptionRoute />);

      const section = screen.getByTestId('current-plan-section');
      expect(section).toBeTruthy();
      expect(section.textContent).toContain('Current Plan');
      expect(section.textContent).toContain('Team');
      expect(screen.getByText('3 / 10 seats')).toBeTruthy();
    });

    it('shows cancel subscription button for paid plan', () => {
      render(() => <SubscriptionRoute />);

      expect(screen.getByText('Cancel Subscription')).toBeTruthy();
    });
  });

  // ===========================================================================
  // Plan comparison section
  // ===========================================================================
  describe('Plan comparison section', () => {
    it('shows 3 plan cards', () => {
      render(() => <SubscriptionRoute />);

      expect(screen.getByTestId('plan-card-free')).toBeTruthy();
      expect(screen.getByTestId('plan-card-team')).toBeTruthy();
      expect(screen.getByTestId('plan-card-enterprise')).toBeTruthy();
    });

    it('shows plan names and prices', () => {
      render(() => <SubscriptionRoute />);

      const freeCard = screen.getByTestId('plan-card-free');
      expect(freeCard.textContent).toContain('Free');
      expect(freeCard.textContent).toContain('$0/month');

      const teamCard = screen.getByTestId('plan-card-team');
      expect(teamCard.textContent).toContain('Team');
      expect(teamCard.textContent).toContain('$15/seat/month');

      const enterpriseCard = screen.getByTestId('plan-card-enterprise');
      expect(enterpriseCard.textContent).toContain('Enterprise');
      expect(enterpriseCard.textContent).toContain('Custom');
    });

    it('shows Current Plan button for active plan', () => {
      render(() => <SubscriptionRoute />);

      // The team card should have a disabled "Current Plan" button
      const teamCard = screen.getByTestId('plan-card-team');
      expect(teamCard.textContent).toContain('Current Plan');
    });

    it('shows Contact Sales for enterprise', () => {
      render(() => <SubscriptionRoute />);

      expect(screen.getByText('Contact Sales')).toBeTruthy();
    });
  });

  // ===========================================================================
  // Payment methods section
  // ===========================================================================
  describe('Payment methods section', () => {
    it('renders payment methods section', () => {
      render(() => <SubscriptionRoute />);

      const section = screen.getByTestId('payment-methods-section');
      expect(section).toBeTruthy();
      expect(screen.getByText('Payment Methods')).toBeTruthy();
    });

    it('shows card info', () => {
      render(() => <SubscriptionRoute />);

      expect(screen.getByText('Visa ending in 4242')).toBeTruthy();
      expect(screen.getByText('Default')).toBeTruthy();
    });

    it('shows manage button', () => {
      render(() => <SubscriptionRoute />);

      expect(screen.getByText('Manage Payment Methods')).toBeTruthy();
    });
  });
});
