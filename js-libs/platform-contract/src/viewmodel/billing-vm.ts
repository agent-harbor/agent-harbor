/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Billing ViewModel (M8)
 *
 * Pure, framework-free logic for the billing & invoices UI: currency/cents
 * formatting, invoice status display, period formatting, invoice-list sorting +
 * date-range filtering, the current-period cost summary (seats + executor
 * breakdown), payment-method display, and the immutable page-load state machine.
 * The SolidJS components in `platform/src/billing/*` thread these pure functions
 * through signals; the VM unit tests drive the same functions without a DOM.
 *
 * The rest-client surface is declared structurally as {@link BillingApi} so the
 * VM stays decoupled from the concrete `ApiClient` and is trivially mockable.
 * Every method goes over the browser cookie-session + CSRF transport
 * (`requestWithCookies`) in the real client.
 *
 * This module is mirrored by the open-source contract stub at
 * `js-libs/platform-contract/src/viewmodel/billing-vm.ts`; keep the two in sync
 * so the `@agent-harbor/platform-contract/viewmodel/billing-vm` seam is
 * type-compatible in both the submodule-present and submodule-absent builds.
 */

import type { BillingPeriodSummary, Invoice, PaymentMethod } from '@agent-harbor/rest-client';

// =============================================================================
// Types
// =============================================================================

/** Invoice status values. */
export type InvoiceStatus = 'draft' | 'open' | 'paid' | 'void' | 'uncollectible';

// =============================================================================
// Currency formatting
// =============================================================================

/**
 * Formats an amount in cents as a currency string.
 * @example formatCurrency(1250) => "$12.50"
 * @example formatCurrency(0) => "$0.00"
 */
export function formatCurrency(cents: number, currency: string = 'usd'): string {
  const amount = cents / 100;
  const symbol = currency.toLowerCase() === 'usd' ? '$' : currency.toUpperCase() + ' ';
  // Use toFixed(2) for consistent formatting
  const absAmount = Math.abs(amount);
  const formatted = `${symbol}${absAmount.toFixed(2)}`;
  return cents < 0 ? `-${formatted}` : formatted;
}

// =============================================================================
// Date formatting
// =============================================================================

/**
 * Formats an ISO date string for invoice display.
 * @example formatInvoiceDate("2026-04-19T00:00:00Z") => "Apr 19, 2026"
 */
export function formatInvoiceDate(dateStr: string): string {
  try {
    const date = new Date(dateStr);
    return date.toLocaleDateString('en-US', {
      year: 'numeric',
      month: 'short',
      day: 'numeric',
    });
  } catch {
    return dateStr;
  }
}

/**
 * Formats a billing period date range for display.
 * @example formatPeriodRange("2026-03-01T00:00:00Z", "2026-03-31T00:00:00Z") => "Mar 1 – Mar 31, 2026"
 */
export function formatPeriodRange(start: string, end: string): string {
  try {
    const startDate = new Date(start);
    const endDate = new Date(end);

    const startMonth = startDate.toLocaleDateString('en-US', { month: 'short' });
    const endMonth = endDate.toLocaleDateString('en-US', { month: 'short' });
    const startDay = startDate.getUTCDate();
    const endDay = endDate.getUTCDate();
    const endYear = endDate.getUTCFullYear();

    return `${startMonth} ${startDay} – ${endMonth} ${endDay}, ${endYear}`;
  } catch {
    return `${start} – ${end}`;
  }
}

// =============================================================================
// Invoice status display
// =============================================================================

/**
 * Returns a Tailwind color class name for an invoice status badge.
 */
export function getInvoiceStatusColor(status: InvoiceStatus): string {
  switch (status) {
    case 'paid':
      return 'green';
    case 'open':
      return 'yellow';
    case 'void':
    case 'uncollectible':
      return 'red';
    case 'draft':
    default:
      return 'gray';
  }
}

/**
 * Returns a human-readable label for an invoice status.
 */
export function getInvoiceStatusLabel(status: InvoiceStatus): string {
  switch (status) {
    case 'paid':
      return 'Paid';
    case 'open':
      return 'Open';
    case 'void':
      return 'Void';
    case 'uncollectible':
      return 'Uncollectible';
    case 'draft':
      return 'Draft';
    default:
      return status;
  }
}

// =============================================================================
// Charge calculations
// =============================================================================

/**
 * Calculates total charges from a billing period summary.
 */
export function calculateTotalCharges(summary: BillingPeriodSummary): number {
  const seatTotal = summary.seatCharges.total;
  const executorTotal = summary.executorCharges.reduce((sum, charge) => sum + charge.total, 0);
  return seatTotal + executorTotal;
}

/**
 * Formats hours for display.
 * @example formatHours(1) => "1 hr"
 * @example formatHours(12.5) => "12.5 hrs"
 * @example formatHours(0) => "0 hrs"
 */
export function formatHours(hours: number): string {
  if (hours === 1) return '1 hr';
  return `${hours} hrs`;
}

// =============================================================================
// Invoice list sorting + filtering
// =============================================================================

/** Sort direction for the invoice table. */
export type InvoiceSortDir = 'newest' | 'oldest';

/**
 * Returns a NEW array of invoices sorted by creation date. `newest` (default)
 * puts the most recent invoice first; `oldest` reverses it. Pure — never mutates
 * the input array. Invoices with an unparseable `createdAt` sort to the end
 * (treated as epoch 0) so the table never throws on bad data.
 */
export function sortInvoices(invoices: Invoice[], dir: InvoiceSortDir = 'newest'): Invoice[] {
  const ts = (iso: string): number => {
    const t = new Date(iso).getTime();
    return Number.isNaN(t) ? 0 : t;
  };
  const sorted = [...invoices].sort((a, b) => ts(b.createdAt) - ts(a.createdAt));
  return dir === 'oldest' ? sorted.reverse() : sorted;
}

/**
 * Filters invoices to those created within the inclusive `[startDate, endDate]`
 * window. Either bound may be empty (`''`) to leave that side open. Bounds are
 * ISO date/instant strings; comparison is on the invoice `createdAt` instant.
 * Pure — returns a new array.
 */
export function filterInvoicesByDate(
  invoices: Invoice[],
  startDate: string,
  endDate: string,
): Invoice[] {
  const start = startDate ? new Date(startDate).getTime() : Number.NEGATIVE_INFINITY;
  // Treat a bare `YYYY-MM-DD` end bound as the end of that day so an invoice
  // created later the same day is still included.
  const rawEnd = endDate ? new Date(endDate).getTime() : Number.POSITIVE_INFINITY;
  const end =
    endDate && /^\d{4}-\d{2}-\d{2}$/.test(endDate) && !Number.isNaN(rawEnd)
      ? rawEnd + (24 * 60 * 60 * 1000 - 1)
      : rawEnd;
  const lo = Number.isNaN(start) ? Number.NEGATIVE_INFINITY : start;
  const hi = Number.isNaN(end) ? Number.POSITIVE_INFINITY : end;
  return invoices.filter(inv => {
    const t = new Date(inv.createdAt).getTime();
    if (Number.isNaN(t)) return false;
    return t >= lo && t <= hi;
  });
}

/** Immutable display row for a single invoice in the history table. */
export interface InvoiceRow {
  id: string;
  /** "INV-0001" or "—" when the invoice has no number yet. */
  number: string;
  /** Pre-formatted creation date, e.g. "Apr 19, 2026". */
  date: string;
  /** Pre-formatted amount-due, e.g. "$98.00". */
  amount: string;
  status: InvoiceStatus;
  /** Pre-resolved status badge color (green/yellow/red/gray). */
  statusColor: string;
  /** Pre-resolved status label, e.g. "Paid". */
  statusLabel: string;
  /**
   * The URL the "Download PDF" anchor points at, or null when no PDF is
   * available. Prefers the Stripe-hosted `pdfUrl`; falls back to the
   * same-origin billing PDF endpoint when a resolver is supplied.
   */
  pdfHref: string | null;
}

/**
 * Project an {@link Invoice} into its immutable {@link InvoiceRow}. The optional
 * `pdfUrlFor` resolver (typically `api.getInvoicePdfUrl` bound to the org) is
 * used as a fallback when the invoice carries no Stripe-hosted `pdfUrl`.
 */
export function invoiceRow(
  invoice: Invoice,
  pdfUrlFor?: (invoiceId: string) => string,
): InvoiceRow {
  const pdfHref = invoice.pdfUrl ?? (pdfUrlFor ? pdfUrlFor(invoice.id) : null);
  return {
    id: invoice.id,
    number: invoice.number ?? '—',
    date: formatInvoiceDate(invoice.createdAt),
    amount: formatCurrency(invoice.amountDue, invoice.currency),
    status: invoice.status,
    statusColor: getInvoiceStatusColor(invoice.status),
    statusLabel: getInvoiceStatusLabel(invoice.status),
    pdfHref,
  };
}

// =============================================================================
// Current-period cost summary
// =============================================================================

/** Immutable display row for one executor machine-class charge. */
export interface ExecutorChargeRow {
  machineClass: string;
  /** Raw hours (for assertions / sums). */
  hours: number;
  /** Pre-formatted hours, e.g. "24.5 hrs". */
  hoursLabel: string;
  /** Pre-formatted per-hour rate, e.g. "$0.50". */
  rateLabel: string;
  /** Pre-formatted subtotal, e.g. "$12.25". */
  total: string;
}

/** Immutable view-model of the current-period cost summary. */
export interface CostSummaryDisplay {
  /** Pre-formatted billing-period range, e.g. "Apr 1 – Apr 30, 2026". */
  periodLabel: string;
  /** Number of billed seats. */
  seatCount: number;
  /** Pre-formatted per-seat rate, e.g. "$15.00". */
  seatRateLabel: string;
  /** Pre-formatted seat subtotal, e.g. "$75.00". */
  seatTotal: string;
  /** Per-machine-class executor breakdown rows. */
  executors: ExecutorChargeRow[];
  /** Total executor hours across all classes. */
  totalExecutorHours: number;
  /** Pre-formatted grand total, e.g. "$103.25". */
  totalLabel: string;
  /** Raw grand total in cents (re-derived from the line items, not trusted). */
  totalCents: number;
}

/**
 * Derive the full current-period cost summary display from the rest-client
 * {@link BillingPeriodSummary}. The grand total is RE-DERIVED from the line
 * items via {@link calculateTotalCharges} rather than trusting the server's
 * `totalEstimate`, so the UI total always reconciles with the seats + executor
 * rows it actually renders.
 */
export function costSummaryDisplay(summary: BillingPeriodSummary): CostSummaryDisplay {
  const executors: ExecutorChargeRow[] = summary.executorCharges.map(charge => ({
    machineClass: charge.machineClass,
    hours: charge.hours,
    hoursLabel: formatHours(charge.hours),
    rateLabel: formatCurrency(charge.ratePerHour),
    total: formatCurrency(charge.total),
  }));
  const totalExecutorHours = summary.executorCharges.reduce((sum, c) => sum + c.hours, 0);
  const totalCents = calculateTotalCharges(summary);
  return {
    periodLabel: formatPeriodRange(summary.periodStart, summary.periodEnd),
    seatCount: summary.seatCharges.count,
    seatRateLabel: formatCurrency(summary.seatCharges.ratePerSeat),
    seatTotal: formatCurrency(summary.seatCharges.total),
    executors,
    totalExecutorHours,
    totalLabel: formatCurrency(totalCents),
    totalCents,
  };
}

// =============================================================================
// Payment method display
// =============================================================================
//
// Card formatting (`formatCardDisplay` / `formatCardExpiry`) is shared with the
// M7 subscription UI and lives in `subscription-vm.ts`; the billing components
// import it from there to keep the helpers DRY and avoid an ambiguous re-export
// from the aggregated `@agent-harbor/platform-contract` barrel.

// =============================================================================
// Rest-client surface (structural)
// =============================================================================

/**
 * Minimal slice of the rest-client the billing page needs — declared
 * structurally so the VM and components stay decoupled and trivially mockable.
 * Every async method goes over the cookie-session + CSRF transport in the real
 * client. `getInvoicePdfUrl` is synchronous (it only builds a same-origin URL).
 */
export interface BillingApi {
  listInvoices(
    orgId: string,
    params?: { limit?: number; offset?: number; startDate?: string; endDate?: string },
  ): Promise<Invoice[]>;
  getInvoicePdfUrl(orgId: string, invoiceId: string): string;
  getBillingPeriodSummary(orgId: string): Promise<BillingPeriodSummary>;
  listPaymentMethods(orgId: string): Promise<PaymentMethod[]>;
  addPaymentMethod(orgId: string): Promise<{ clientSecret: string }>;
  setDefaultPaymentMethod(orgId: string, paymentMethodId: string): Promise<void>;
  removePaymentMethod(orgId: string, paymentMethodId: string): Promise<void>;
  createPortalSession(orgId: string): Promise<{ url: string }>;
}

/** Extract a user-facing message from an unknown thrown error. */
export function billingErrorMessage(err: unknown, fallback: string): string {
  if (err instanceof Error && err.message) return err.message;
  if (typeof err === 'string' && err.length > 0) return err;
  return fallback;
}

// =============================================================================
// Page load state
// =============================================================================

/** Lifecycle of the initial billing-page load. */
export type BillingLoadStatus = 'loading' | 'loaded' | 'error';

/** Immutable snapshot of the loaded billing-page data. */
export interface BillingData {
  status: BillingLoadStatus;
  summary: BillingPeriodSummary | null;
  invoices: Invoice[];
  paymentMethods: PaymentMethod[];
  /** Banner-level load/transport error (empty when none). */
  error: string;
}

/** The initial (loading) billing data state. */
export function initialBillingData(): BillingData {
  return { status: 'loading', summary: null, invoices: [], paymentMethods: [], error: '' };
}

/**
 * Load the current-period summary, invoices, and payment methods for an org in
 * parallel. Invoices are returned pre-sorted newest-first. On failure the status
 * is `error` and the message is surfaced for a banner. Pure with respect to the
 * injected `api`.
 */
export async function loadBilling(api: BillingApi, orgId: string): Promise<BillingData> {
  try {
    const [summary, invoices, paymentMethods] = await Promise.all([
      api.getBillingPeriodSummary(orgId),
      api.listInvoices(orgId),
      api.listPaymentMethods(orgId),
    ]);
    return {
      status: 'loaded',
      summary,
      invoices: sortInvoices(invoices, 'newest'),
      paymentMethods,
      error: '',
    };
  } catch (err) {
    return {
      status: 'error',
      summary: null,
      invoices: [],
      paymentMethods: [],
      error: billingErrorMessage(err, 'Failed to load billing data. Please try again.'),
    };
  }
}
