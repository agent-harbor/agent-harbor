/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M7: Subscription & Plan Page (route shell) tests.
 *
 * Exercises the thin route shell + the real `SubscriptionPage` rendered through
 * the `@agent-harbor/platform-contract/subscription` seam (aliased to the
 * platform submodule in vitest.config.ts). The shell resolves the org id from
 * the platform context and injects the `apiClient` + a Stripe loader; here both
 * are mocked so the test drives the genuine load → render flow without a backend.
 */

import { describe, it, expect, vi, afterEach, beforeEach } from 'vitest';
import { render, screen, cleanup, waitFor } from '@solidjs/testing-library';
import type { SubscriptionInfo, PaymentMethod } from '@agent-harbor/rest-client';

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

const getSubscription = vi.fn();
const listPaymentMethods = vi.fn();
const createCheckoutSession = vi.fn();
const changePlan = vi.fn();
const cancelSubscription = vi.fn();
const createPortalSession = vi.fn();
const addPaymentMethod = vi.fn();
const setDefaultPaymentMethod = vi.fn();
const removePaymentMethod = vi.fn();

vi.mock('~/lib/api', () => ({
  apiClient: {
    getSubscription: (...a: unknown[]) => getSubscription(...a),
    listPaymentMethods: (...a: unknown[]) => listPaymentMethods(...a),
    createCheckoutSession: (...a: unknown[]) => createCheckoutSession(...a),
    changePlan: (...a: unknown[]) => changePlan(...a),
    cancelSubscription: (...a: unknown[]) => cancelSubscription(...a),
    createPortalSession: (...a: unknown[]) => createPortalSession(...a),
    addPaymentMethod: (...a: unknown[]) => addPaymentMethod(...a),
    setDefaultPaymentMethod: (...a: unknown[]) => setDefaultPaymentMethod(...a),
    removePaymentMethod: (...a: unknown[]) => removePaymentMethod(...a),
  },
}));

import SubscriptionRoute from '../subscription';

const SUBSCRIPTION: SubscriptionInfo = {
  id: 'sub-1',
  plan: 'team',
  status: 'active',
  seatsUsed: 3,
  seatsLimit: 10,
  currentPeriodEnd: '2026-05-19T00:00:00Z',
  cancelAtPeriodEnd: false,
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
];

describe('M7: Subscription route shell', () => {
  beforeEach(() => {
    getSubscription.mockResolvedValue(SUBSCRIPTION);
    listPaymentMethods.mockResolvedValue(CARDS);
  });

  afterEach(() => {
    cleanup();
    vi.clearAllMocks();
  });

  it('loads the subscription for the resolved org and renders current plan + seat usage', async () => {
    render(() => <SubscriptionRoute />);

    await waitFor(() => expect(screen.getByTestId('current-plan-section')).toBeTruthy());
    expect(getSubscription).toHaveBeenCalledWith('org-1');
    expect(listPaymentMethods).toHaveBeenCalledWith('org-1');
    expect(screen.getByTestId('current-plan-badge').textContent).toContain('Team');
    expect(screen.getByTestId('seat-usage').textContent).toBe('3 / 10 seats');
  });

  it('renders the three plan cards with the current plan disabled', async () => {
    render(() => <SubscriptionRoute />);
    await waitFor(() => expect(screen.getByTestId('plan-card-team')).toBeTruthy());

    expect(screen.getByTestId('plan-card-free').textContent).toContain('$0/month');
    expect(screen.getByTestId('plan-card-team').textContent).toContain('$15/seat/month');
    expect(screen.getByTestId('plan-card-enterprise').textContent).toContain('Custom');
    // The active (team) plan's action is the disabled "Current Plan".
    const teamAction = screen.getByTestId('plan-action-team') as HTMLButtonElement;
    expect(teamAction.disabled).toBe(true);
    expect(teamAction.textContent).toContain('Current Plan');
  });

  it('renders the payment-method list from the API', async () => {
    render(() => <SubscriptionRoute />);
    await waitFor(() => expect(screen.getByTestId('payment-methods-section')).toBeTruthy());

    expect(screen.getByText('Visa ending in 4242')).toBeTruthy();
    expect(screen.getByText('Default')).toBeTruthy();
    // No publishable key → the in-app add-card button is hidden.
    expect(screen.queryByTestId('add-card-button')).toBeNull();
  });
});
