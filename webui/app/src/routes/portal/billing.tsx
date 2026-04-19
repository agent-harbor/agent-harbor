/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Billing & Invoices Page (M8)
 *
 * Displays current period charges summary, payment methods management,
 * and invoice history with PDF download links.
 */

import { createSignal, For, Show } from 'solid-js';
import { Title } from '@solidjs/meta';
import { PlatformOnly } from '~/components/platform/PlatformOnly';
import {
  formatCurrency,
  formatInvoiceDate,
  getInvoiceStatusColor,
  getInvoiceStatusLabel,
  formatPeriodRange,
  formatHours,
} from '@agent-harbor/platform/src/viewmodel/billing-vm';
import { formatCardDisplay } from '@agent-harbor/platform/src/viewmodel/subscription-vm';
import { apiClient } from '~/lib/api';
import type { Invoice, BillingPeriodSummary, PaymentMethod } from '~/lib/api';

// =============================================================================
// Mock data — will be replaced with real API calls once org context is wired
// =============================================================================

const MOCK_ORG_ID = 'org-1';

const MOCK_BILLING_SUMMARY: BillingPeriodSummary = {
  seatCharges: { count: 5, ratePerSeat: 1500, total: 7500 },
  executorCharges: [
    { machineClass: 'small (2 vCPU)', hours: 24.5, ratePerHour: 50, total: 1225 },
    { machineClass: 'large (8 vCPU)', hours: 8, ratePerHour: 200, total: 1600 },
  ],
  totalEstimate: 10325,
  periodStart: '2026-04-01T00:00:00Z',
  periodEnd: '2026-04-30T00:00:00Z',
};

const MOCK_PAYMENT_METHODS: PaymentMethod[] = [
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

const MOCK_INVOICES: Invoice[] = [
  {
    id: 'inv-3',
    number: 'INV-0003',
    amountDue: 9800,
    amountPaid: 0,
    currency: 'usd',
    status: 'open',
    periodStart: '2026-03-01T00:00:00Z',
    periodEnd: '2026-03-31T00:00:00Z',
    pdfUrl: null,
    createdAt: '2026-04-01T00:00:00Z',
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
    pdfUrl: 'https://stripe.com/invoice/inv-2.pdf',
    createdAt: '2026-03-01T00:00:00Z',
  },
  {
    id: 'inv-1',
    number: 'INV-0001',
    amountDue: 7500,
    amountPaid: 7500,
    currency: 'usd',
    status: 'paid',
    periodStart: '2026-01-01T00:00:00Z',
    periodEnd: '2026-01-31T00:00:00Z',
    pdfUrl: 'https://stripe.com/invoice/inv-1.pdf',
    createdAt: '2026-02-01T00:00:00Z',
  },
];

// =============================================================================
// Helpers
// =============================================================================

function statusBadgeClasses(color: string): string {
  switch (color) {
    case 'green':
      return 'bg-green-900/40 text-green-400 border-green-700';
    case 'yellow':
      return 'bg-yellow-900/40 text-yellow-400 border-yellow-700';
    case 'red':
      return 'bg-red-900/40 text-red-400 border-red-700';
    default:
      return 'bg-gray-800 text-gray-400 border-gray-600';
  }
}

// =============================================================================
// Component
// =============================================================================

export default function BillingRoute() {
  const [billingSummary] = createSignal<BillingPeriodSummary>(MOCK_BILLING_SUMMARY);
  const [paymentMethods, setPaymentMethods] = createSignal<PaymentMethod[]>(MOCK_PAYMENT_METHODS);
  const [invoices, setInvoices] = createSignal<Invoice[]>(MOCK_INVOICES);
  const [actionError, setActionError] = createSignal('');
  const [loadingMore, setLoadingMore] = createSignal(false);

  // ---------------------------------------------------------------------------
  // Handlers
  // ---------------------------------------------------------------------------

  async function handleManageInStripe() {
    setActionError('');
    try {
      const { url } = await apiClient.createPortalSession(MOCK_ORG_ID);
      window.location.href = url;
    } catch (err: unknown) {
      setActionError(err instanceof Error ? err.message : 'Failed to open billing portal');
    }
  }

  async function handleSetDefault(paymentMethodId: string) {
    setActionError('');
    try {
      await apiClient.setDefaultPaymentMethod(MOCK_ORG_ID, paymentMethodId);
      setPaymentMethods(prev => prev.map(pm => ({ ...pm, isDefault: pm.id === paymentMethodId })));
    } catch (err: unknown) {
      setActionError(err instanceof Error ? err.message : 'Failed to set default payment method');
    }
  }

  async function handleRemovePaymentMethod(paymentMethodId: string) {
    setActionError('');
    try {
      await apiClient.removePaymentMethod(MOCK_ORG_ID, paymentMethodId);
      setPaymentMethods(prev => prev.filter(pm => pm.id !== paymentMethodId));
    } catch (err: unknown) {
      setActionError(err instanceof Error ? err.message : 'Failed to remove payment method');
    }
  }

  async function handleAddPaymentMethod() {
    setActionError('');
    try {
      // In a real implementation this would open a Stripe Elements form
      // using the returned client secret
      await apiClient.addPaymentMethod(MOCK_ORG_ID);
    } catch (err: unknown) {
      setActionError(err instanceof Error ? err.message : 'Failed to add payment method');
    }
  }

  async function handleLoadMore() {
    setLoadingMore(true);
    try {
      const more = await apiClient.listInvoices(MOCK_ORG_ID, {
        limit: 10,
        offset: invoices().length,
      });
      setInvoices(prev => [...prev, ...more]);
    } catch (err: unknown) {
      setActionError(err instanceof Error ? err.message : 'Failed to load invoices');
    } finally {
      setLoadingMore(false);
    }
  }

  // ---------------------------------------------------------------------------
  // Render
  // ---------------------------------------------------------------------------

  return (
    <>
      <Title>Billing & Invoices - Agent Harbor</Title>
      <PlatformOnly feature="billing" featureLabel="Billing & Invoices">
        <div class="mx-auto max-w-5xl px-4 py-8">
          {/* Header */}
          <div class="mb-6">
            <h1 class="font-mono text-2xl font-bold text-gray-200">Billing & Invoices</h1>
            <p class="mt-1 font-mono text-sm text-gray-400">
              View charges, manage payment methods, and download invoices
            </p>
          </div>

          {/* Action error */}
          <Show when={actionError()}>
            <div class="mb-4 rounded-md border border-red-800 bg-red-900/20 px-4 py-3 text-sm text-red-400">
              {actionError()}
            </div>
          </Show>

          {/* Current Period Summary Section */}
          <div
            class="mb-8 rounded-lg border border-gray-800 bg-[#0d1117] p-6"
            data-testid="current-period-section"
          >
            <div class="mb-4 flex items-center justify-between">
              <h2 class="font-mono text-lg font-semibold text-gray-200">Current Period Estimate</h2>
              <span class="font-mono text-xs text-gray-500">
                {formatPeriodRange(billingSummary().periodStart, billingSummary().periodEnd)}
              </span>
            </div>

            {/* Seat charges */}
            <div class="mb-4">
              <div class="mb-2 flex items-center justify-between">
                <span class="font-mono text-sm text-gray-400">Seat Charges</span>
                <span class="font-mono text-sm text-gray-200">
                  {formatCurrency(billingSummary().seatCharges.total)}
                </span>
              </div>
              <p class="font-mono text-xs text-gray-500">
                {billingSummary().seatCharges.count} seats ×{' '}
                {formatCurrency(billingSummary().seatCharges.ratePerSeat)}/seat
              </p>
            </div>

            {/* Executor charges */}
            <Show when={billingSummary().executorCharges.length > 0}>
              <div class="mb-4">
                <span class="mb-2 block font-mono text-sm text-gray-400">Executor Charges</span>
                <table class="w-full">
                  <thead>
                    <tr class="border-b border-gray-800/50">
                      <th class="pb-2 text-left font-mono text-xs font-semibold uppercase text-gray-500">
                        Machine Class
                      </th>
                      <th class="pb-2 text-right font-mono text-xs font-semibold uppercase text-gray-500">
                        Hours
                      </th>
                      <th class="pb-2 text-right font-mono text-xs font-semibold uppercase text-gray-500">
                        Rate
                      </th>
                      <th class="pb-2 text-right font-mono text-xs font-semibold uppercase text-gray-500">
                        Subtotal
                      </th>
                    </tr>
                  </thead>
                  <tbody>
                    <For each={billingSummary().executorCharges}>
                      {charge => (
                        <tr class="border-b border-gray-800/30 last:border-0">
                          <td class="py-2 font-mono text-xs text-gray-300">
                            {charge.machineClass}
                          </td>
                          <td class="py-2 text-right font-mono text-xs text-gray-400">
                            {formatHours(charge.hours)}
                          </td>
                          <td class="py-2 text-right font-mono text-xs text-gray-400">
                            {formatCurrency(charge.ratePerHour)}/hr
                          </td>
                          <td class="py-2 text-right font-mono text-xs text-gray-200">
                            {formatCurrency(charge.total)}
                          </td>
                        </tr>
                      )}
                    </For>
                  </tbody>
                </table>
              </div>
            </Show>

            {/* Total */}
            <div class="border-t border-gray-800 pt-3">
              <div class="flex items-center justify-between">
                <span class="font-mono text-sm font-semibold text-gray-200">Estimated Total</span>
                <span class="font-mono text-lg font-bold text-cyan-400">
                  {formatCurrency(billingSummary().totalEstimate)}
                </span>
              </div>
            </div>
          </div>

          {/* Payment Methods Section */}
          <div
            class="mb-8 rounded-lg border border-gray-800 bg-[#0d1117] p-6"
            data-testid="payment-methods-section"
          >
            <div class="mb-4 flex items-center justify-between">
              <h2 class="font-mono text-lg font-semibold text-gray-200">Payment Methods</h2>
              <div class="flex gap-2">
                <button
                  type="button"
                  onClick={handleAddPaymentMethod}
                  class="rounded-md border border-gray-700 px-3 py-1.5 font-mono text-xs text-gray-300 transition-colors hover:border-gray-600 hover:text-white"
                >
                  Add Payment Method
                </button>
                <button
                  type="button"
                  onClick={handleManageInStripe}
                  class="rounded-md bg-cyan-600 px-4 py-2 font-mono text-sm font-semibold text-white transition-colors hover:bg-cyan-500"
                >
                  Manage in Stripe
                </button>
              </div>
            </div>
            <Show
              when={paymentMethods().length > 0}
              fallback={<p class="font-mono text-sm text-gray-500">No payment methods on file</p>}
            >
              <div class="space-y-3">
                <For each={paymentMethods()}>
                  {pm => (
                    <div class="flex items-center justify-between rounded-md border border-gray-800 bg-gray-900/50 px-4 py-3">
                      <div class="flex items-center gap-3">
                        <span class="font-mono text-sm text-gray-200">
                          {formatCardDisplay(pm.cardBrand, pm.cardLast4)}
                        </span>
                        <span class="font-mono text-xs text-gray-500">
                          Exp {pm.cardExpMonth.toString().padStart(2, '0')}/{pm.cardExpYear}
                        </span>
                        <Show when={pm.isDefault}>
                          <span class="rounded-full bg-cyan-900/40 px-2 py-0.5 font-mono text-xs text-cyan-400 border border-cyan-700">
                            Default
                          </span>
                        </Show>
                      </div>
                      <div class="flex items-center gap-2">
                        <Show when={!pm.isDefault}>
                          <button
                            type="button"
                            onClick={() => handleSetDefault(pm.id)}
                            class="rounded px-2 py-1 font-mono text-xs text-gray-400 transition-colors hover:text-cyan-400"
                          >
                            Set Default
                          </button>
                        </Show>
                        <Show when={!pm.isDefault}>
                          <button
                            type="button"
                            onClick={() => handleRemovePaymentMethod(pm.id)}
                            class="rounded px-2 py-1 font-mono text-xs text-red-400 transition-colors hover:bg-red-900/30 hover:text-red-300"
                          >
                            Remove
                          </button>
                        </Show>
                      </div>
                    </div>
                  )}
                </For>
              </div>
            </Show>
          </div>

          {/* Invoice History Section */}
          <div
            class="rounded-lg border border-gray-800 bg-[#0d1117] p-6"
            data-testid="invoice-history-section"
          >
            <h2 class="mb-4 font-mono text-lg font-semibold text-gray-200">Invoice History</h2>
            <div class="overflow-x-auto">
              <table class="w-full">
                <thead>
                  <tr class="border-b border-gray-800">
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-gray-400">
                      Invoice #
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-gray-400">
                      Date
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-gray-400">
                      Amount
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-gray-400">
                      Status
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-gray-400">
                      Actions
                    </th>
                  </tr>
                </thead>
                <tbody>
                  <For each={invoices()}>
                    {invoice => (
                      <tr class="border-b border-gray-800/50 last:border-0">
                        <td class="px-4 py-3 font-mono text-sm text-gray-200">
                          {invoice.number ?? '—'}
                        </td>
                        <td class="px-4 py-3 font-mono text-sm text-gray-400">
                          {formatInvoiceDate(invoice.createdAt)}
                        </td>
                        <td class="px-4 py-3 font-mono text-sm text-gray-200">
                          {formatCurrency(invoice.amountDue, invoice.currency)}
                        </td>
                        <td class="px-4 py-3">
                          <span
                            class={`inline-block rounded border px-2 py-0.5 font-mono text-xs ${statusBadgeClasses(getInvoiceStatusColor(invoice.status))}`}
                          >
                            {getInvoiceStatusLabel(invoice.status)}
                          </span>
                        </td>
                        <td class="px-4 py-3">
                          <Show when={invoice.pdfUrl}>
                            <a
                              href={invoice.pdfUrl!}
                              target="_blank"
                              rel="noopener noreferrer"
                              class="font-mono text-xs text-cyan-400 transition-colors hover:text-cyan-300"
                            >
                              Download PDF
                            </a>
                          </Show>
                        </td>
                      </tr>
                    )}
                  </For>
                  <Show when={invoices().length === 0}>
                    <tr>
                      <td colspan="5" class="px-4 py-8 text-center font-mono text-sm text-gray-500">
                        No invoices yet
                      </td>
                    </tr>
                  </Show>
                </tbody>
              </table>
            </div>

            {/* Load More */}
            <div class="mt-4 flex justify-center">
              <button
                type="button"
                disabled={loadingMore()}
                onClick={handleLoadMore}
                class="rounded-md border border-gray-700 px-4 py-2 font-mono text-sm text-gray-400 transition-colors hover:border-gray-600 hover:text-gray-200 disabled:opacity-50"
              >
                {loadingMore() ? 'Loading...' : 'Load More'}
              </button>
            </div>
          </div>
        </div>
      </PlatformOnly>
    </>
  );
}
