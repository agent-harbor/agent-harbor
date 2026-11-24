/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Stand-in services for the portal's platform pages (WTA-AREQ10;
 * `pages/portal/platform-services.ts`): one organization on the team plan
 * with two invoices, this period's seat and executor charges and two cards,
 * kept in memory so a story's edits (a default card, a card removed) show.
 * Stripe is unconfigured, so the pages offer the Customer Portal.
 */

import type { BillingApi } from '@agent-harbor/platform-contract/billing';
import type { Invoice, PaymentMethod } from '@agent-harbor/rest-client';

import type { PortalPlatformServices } from '../pages/portal/platform-services';

export const STAND_IN_ORG_ID = 'org-1';

export const STAND_IN_INVOICES: Invoice[] = ['2026-09', '2026-10'].map((month, i) => ({
  id: `inv-${i + 1}`,
  number: `INV-000${i + 1}`,
  amountDue: 9500 + i * 1200,
  amountPaid: 9500 + i * 1200,
  currency: 'usd',
  status: 'paid',
  periodStart: `${month}-01T00:00:00Z`,
  periodEnd: `${month}-28T00:00:00Z`,
  pdfUrl: null,
  createdAt: `${month}-28T00:00:00Z`,
}));

function createStandInBillingApi(): BillingApi {
  let cards: PaymentMethod[] = [
    {
      id: 'pm-1',
      cardBrand: 'visa',
      cardLast4: '4242',
      cardExpMonth: 8,
      cardExpYear: 2028,
      isDefault: true,
    },
    {
      id: 'pm-2',
      cardBrand: 'mastercard',
      cardLast4: '4444',
      cardExpMonth: 2,
      cardExpYear: 2027,
      isDefault: false,
    },
  ];
  return {
    listInvoices: async () => STAND_IN_INVOICES,
    getInvoicePdfUrl: (_orgId, invoiceId) => `#invoice-${invoiceId}`,
    getBillingPeriodSummary: async () => ({
      seatCharges: { count: 5, ratePerSeat: 1500, total: 7500 },
      executorCharges: [
        { machineClass: 'small (2 vCPU)', hours: 120, ratePerHour: 10, total: 1200 },
        { machineClass: 'large (8 vCPU)', hours: 20, ratePerHour: 40, total: 800 },
      ],
      totalEstimate: 9500,
      periodStart: '2026-11-01T00:00:00Z',
      periodEnd: '2026-11-30T23:59:59Z',
    }),
    listPaymentMethods: async () => cards,
    addPaymentMethod: async () => ({ clientSecret: 'seti_stand_in_secret' }),
    setDefaultPaymentMethod: async (_orgId, id) => {
      cards = cards.map(card => ({ ...card, isDefault: card.id === id }));
    },
    removePaymentMethod: async (_orgId, id) => {
      cards = cards.filter(card => card.id !== id);
    },
    createPortalSession: async () => ({ url: '#stripe-customer-portal' }),
  };
}

export function createStandInPortalPlatformServices(): PortalPlatformServices {
  return {
    billing: createStandInBillingApi(),
    stripeLoader: () => undefined,
  };
}
