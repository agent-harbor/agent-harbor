/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Subscription ViewModel (M7)
 *
 * Pure, framework-free logic for the subscription & plan UI: plan metadata,
 * upgrade/downgrade eligibility, seat-usage formatting, proration display, and
 * the immutable state machines that back the page load, the plan-change
 * confirmation, and the Stripe-Elements add-card flow. The SolidJS components
 * (`platform/src/subscription/*`) thread these pure functions through signals;
 * the VM unit tests drive the same functions without a DOM.
 *
 * The rest-client surface is declared structurally as {@link SubscriptionApi} so
 * the VM stays decoupled from the concrete `ApiClient` and is trivially mockable.
 * Every method goes over the browser cookie-session + CSRF transport
 * (`requestWithCookies`) in the real client.
 *
 * This module is mirrored by the open-source contract stub at
 * `js-libs/platform-contract/src/viewmodel/subscription-vm.ts`; keep the two in
 * sync so the `@agent-harbor/platform-contract/viewmodel/subscription-vm` seam is
 * type-compatible in both the submodule-present and submodule-absent builds.
 */

// =============================================================================
// Types
// =============================================================================

/** Available plan tiers. */
export type PlanTier = 'free' | 'team' | 'enterprise';

/** Metadata for a single plan tier (display copy + pricing). */
export interface PlanDetails {
  name: string;
  price: string;
  pricePerSeat: number | null;
  features: string[];
  highlighted: boolean;
}

// =============================================================================
// Plan definitions
// =============================================================================

/** Plan metadata for display in the plan comparison section. */
export const PLANS: Record<PlanTier, PlanDetails> = {
  free: {
    name: 'Free',
    price: '$0/month',
    pricePerSeat: null,
    features: ['Up to 2 seats', 'BYO executors', '100 tasks/month', 'Community support'],
    highlighted: false,
  },
  team: {
    name: 'Team',
    price: '$15/seat/month',
    pricePerSeat: 15,
    features: [
      'Unlimited seats',
      'Managed executors',
      'Unlimited tasks',
      'RBAC & audit logs',
      'Priority support',
    ],
    highlighted: true,
  },
  enterprise: {
    name: 'Enterprise',
    price: 'Custom',
    pricePerSeat: null,
    features: [
      'Everything in Team',
      'Dedicated executors',
      'SSO (SAML/OIDC)',
      'SLA guarantee',
      'Custom integrations',
    ],
    highlighted: false,
  },
};

/** Plan tiers in display order (free → team → enterprise). */
export const PLAN_TIERS: readonly PlanTier[] = ['free', 'team', 'enterprise'] as const;

// =============================================================================
// Plan tier ordering (internal)
// =============================================================================

const TIER_ORDER: Record<PlanTier, number> = { free: 0, team: 1, enterprise: 2 };

// =============================================================================
// Upgrade / downgrade logic
// =============================================================================

/**
 * Whether the user can upgrade from currentPlan to targetPlan via self-serve.
 * Only free -> team is a self-serve upgrade; enterprise requires contact.
 */
export function canUpgrade(currentPlan: PlanTier, targetPlan: PlanTier): boolean {
  return currentPlan === 'free' && targetPlan === 'team';
}

/**
 * Whether the user can downgrade from currentPlan to targetPlan.
 * Downgrading is moving to a lower tier.
 */
export function canDowngrade(currentPlan: PlanTier, targetPlan: PlanTier): boolean {
  return TIER_ORDER[currentPlan] > TIER_ORDER[targetPlan];
}

/**
 * Returns the action label for a plan card button.
 */
export function getUpgradeAction(
  currentPlan: PlanTier,
  targetPlan: PlanTier,
): 'upgrade' | 'downgrade' | 'current' | 'contact' {
  if (currentPlan === targetPlan) {
    return 'current';
  }
  if (targetPlan === 'enterprise') {
    return 'contact';
  }
  if (TIER_ORDER[targetPlan] > TIER_ORDER[currentPlan]) {
    return 'upgrade';
  }
  return 'downgrade';
}

/**
 * Whether moving from `currentPlan` to `targetPlan` requires a fresh Stripe
 * Checkout session (i.e. the org has no active paid subscription yet) versus an
 * in-place plan change. The free → paid jump always goes through checkout
 * because there is no subscription (or payment method) to amend; paid → paid is
 * an in-place `changePlan` with proration.
 */
export function requiresCheckout(currentPlan: PlanTier, targetPlan: PlanTier): boolean {
  return currentPlan === 'free' && targetPlan !== 'free';
}

// =============================================================================
// Seat usage
// =============================================================================

/**
 * Formats seat usage for display.
 * @example "3 / 10 seats"
 */
export function formatSeatUsage(used: number, limit: number): string {
  return `${used} / ${limit} seats`;
}

/**
 * Returns seat usage as a percentage (0-100), clamped to [0, 100] so an
 * over-provisioned org never overflows the usage bar.
 */
export function getSeatUsagePercent(used: number, limit: number): number {
  if (limit <= 0) return 0;
  return Math.min(100, Math.max(0, Math.round((used / limit) * 100)));
}

/** Immutable view-model of the seat-usage strip. */
export interface SeatUsageDisplay {
  used: number;
  limit: number;
  /** Clamped 0-100 fill percentage for the usage bar. */
  percent: number;
  /** Pre-formatted "N / M seats" label. */
  label: string;
  /** Whether the org has consumed every seat on its plan. */
  atLimit: boolean;
}

/** Derive the full seat-usage display from the used/limit counts. */
export function seatUsageDisplay(used: number, limit: number): SeatUsageDisplay {
  return {
    used,
    limit,
    percent: getSeatUsagePercent(used, limit),
    label: formatSeatUsage(used, limit),
    atLimit: limit > 0 && used >= limit,
  };
}

// =============================================================================
// Date / money formatting
// =============================================================================

/**
 * Formats a billing period end date for display.
 * @example "Renews on Apr 19, 2026"
 */
export function formatPeriodEnd(dateStr: string): string {
  try {
    const date = new Date(dateStr);
    const formatted = date.toLocaleDateString('en-US', {
      year: 'numeric',
      month: 'short',
      day: 'numeric',
    });
    return `Renews on ${formatted}`;
  } catch {
    return `Renews on ${dateStr}`;
  }
}

/**
 * Formats an integer minor-currency amount (cents) as USD.
 * @example formatMoneyCents(1500) === "$15.00"
 */
export function formatMoneyCents(cents: number): string {
  const sign = cents < 0 ? '-' : '';
  const abs = Math.abs(cents);
  return `${sign}$${(abs / 100).toFixed(2)}`;
}

// =============================================================================
// Proration display
// =============================================================================

/**
 * Immutable view-model of the proration preview shown before confirming an
 * in-place plan change. The amounts are minor-currency (cents) and the
 * `creditApplied`/`amountDue` are derived from the unused portion of the current
 * period.
 */
export interface ProrationDisplay {
  /** Credit for the unused remainder of the current period (cents, ≥ 0). */
  creditApplied: number;
  /** Cost of the new plan for the remainder of the period (cents, ≥ 0). */
  newCharge: number;
  /** Net amount due now: max(0, newCharge - creditApplied) (cents). */
  amountDue: number;
  /** Pre-formatted "$X.XX" net-due label. */
  amountDueLabel: string;
  /** Human-readable summary line for the confirm dialog. */
  summary: string;
}

/**
 * Compute a proration preview for an in-place plan change. The new plan is
 * charged pro-rata for the days left in the period, and the unused portion of
 * the current plan is credited.
 *
 * @param currentPricePerSeatCents - per-seat price of the current plan (cents)
 * @param newPricePerSeatCents - per-seat price of the target plan (cents)
 * @param seats - number of seats being billed
 * @param daysRemaining - whole days left in the current billing period
 * @param daysInPeriod - total days in the billing period (defaults to 30)
 */
export function computeProration(
  currentPricePerSeatCents: number,
  newPricePerSeatCents: number,
  seats: number,
  daysRemaining: number,
  daysInPeriod = 30,
): ProrationDisplay {
  const period = daysInPeriod > 0 ? daysInPeriod : 30;
  const remaining = Math.max(0, Math.min(daysRemaining, period));
  const fraction = remaining / period;
  const creditApplied = Math.round(currentPricePerSeatCents * seats * fraction);
  const newCharge = Math.round(newPricePerSeatCents * seats * fraction);
  const amountDue = Math.max(0, newCharge - creditApplied);
  return {
    creditApplied,
    newCharge,
    amountDue,
    amountDueLabel: formatMoneyCents(amountDue),
    summary:
      `Prorated for ${remaining} of ${period} days: ${formatMoneyCents(newCharge)} new charge ` +
      `less ${formatMoneyCents(creditApplied)} credit = ${formatMoneyCents(amountDue)} due now.`,
  };
}

// =============================================================================
// Payment method formatting
// =============================================================================

/**
 * Formats a card for display.
 * @example "Visa ending in 4242"
 */
export function formatCardDisplay(brand: string, last4: string): string {
  const capitalizedBrand = brand.charAt(0).toUpperCase() + brand.slice(1);
  return `${capitalizedBrand} ending in ${last4}`;
}

/** Formats a card expiry as "MM/YYYY". */
export function formatCardExpiry(month: number, year: number): string {
  return `${month.toString().padStart(2, '0')}/${year}`;
}

// =============================================================================
// Rest-client surface (structural) + payment / subscription shapes
// =============================================================================

/** A current subscription as rendered by the UI (mirrors `SubscriptionInfo`). */
export interface Subscription {
  id: string;
  plan: PlanTier;
  status: string;
  seatsUsed: number;
  seatsLimit: number;
  currentPeriodEnd: string;
  cancelAtPeriodEnd: boolean;
}

/** A saved payment method as rendered by the UI (mirrors `PaymentMethod`). */
export interface PaymentCard {
  id: string;
  cardBrand: string;
  cardLast4: string;
  cardExpMonth: number;
  cardExpYear: number;
  isDefault: boolean;
}

/**
 * Minimal slice of the rest-client the subscription page needs — declared
 * structurally so the VM and components stay decoupled and trivially mockable.
 * Every method goes over the cookie-session + CSRF transport in the real client.
 */
export interface SubscriptionApi {
  getSubscription(orgId: string): Promise<Subscription>;
  listPaymentMethods(orgId: string): Promise<PaymentCard[]>;
  createCheckoutSession(orgId: string, plan: string): Promise<{ url: string; sessionId: string }>;
  changePlan(orgId: string, plan: string): Promise<Subscription>;
  cancelSubscription(orgId: string): Promise<void>;
  createPortalSession(orgId: string): Promise<{ url: string }>;
  addPaymentMethod(orgId: string): Promise<{ clientSecret: string }>;
  setDefaultPaymentMethod(orgId: string, paymentMethodId: string): Promise<void>;
  removePaymentMethod(orgId: string, paymentMethodId: string): Promise<void>;
}

/** Extract a user-facing message from an unknown thrown error. */
export function subscriptionErrorMessage(err: unknown, fallback: string): string {
  if (err instanceof Error && err.message) return err.message;
  if (typeof err === 'string' && err.length > 0) return err;
  return fallback;
}

// =============================================================================
// Page load state
// =============================================================================

/** Lifecycle of the initial subscription + payment-method load. */
export type SubscriptionLoadStatus = 'loading' | 'loaded' | 'error';

/** Immutable snapshot of the loaded subscription page data. */
export interface SubscriptionData {
  status: SubscriptionLoadStatus;
  subscription: Subscription | null;
  paymentMethods: PaymentCard[];
  /** Banner-level load/transport error (empty when none). */
  error: string;
}

/** The initial (loading) subscription data state. */
export function initialSubscriptionData(): SubscriptionData {
  return { status: 'loading', subscription: null, paymentMethods: [], error: '' };
}

/**
 * Load the subscription + payment methods for an org in parallel. Returns the
 * next {@link SubscriptionData}; on failure the status is `error` and the message
 * is surfaced for a banner. Pure with respect to the injected `api`.
 */
export async function loadSubscription(
  api: SubscriptionApi,
  orgId: string,
): Promise<SubscriptionData> {
  try {
    const [subscription, paymentMethods] = await Promise.all([
      api.getSubscription(orgId),
      api.listPaymentMethods(orgId),
    ]);
    return { status: 'loaded', subscription, paymentMethods, error: '' };
  } catch (err) {
    return {
      status: 'error',
      subscription: null,
      paymentMethods: [],
      error: subscriptionErrorMessage(err, 'Failed to load subscription. Please try again.'),
    };
  }
}

// =============================================================================
// Plan-change action
// =============================================================================

/**
 * Outcome of starting a plan change. A free → paid transition needs a redirect
 * to Stripe Checkout (`redirectUrl` populated); a paid → paid change is applied
 * in place and returns the updated `subscription`.
 */
export interface PlanChangeResult {
  ok: boolean;
  /** Populated when the caller must redirect the browser to Stripe Checkout. */
  redirectUrl: string | null;
  /** Populated on a successful in-place change. */
  subscription: Subscription | null;
  /** Error message on failure (empty otherwise). */
  error: string;
}

/**
 * Start the plan change for `targetPlan`. Routes free → paid through Stripe
 * Checkout (returns the redirect URL) and paid → paid through the in-place
 * `changePlan` (returns the updated subscription). Enterprise is never started
 * here (the UI shows "Contact Sales"); calling with `enterprise` is a no-op
 * error so the contract is total.
 */
export async function startPlanChange(
  api: SubscriptionApi,
  orgId: string,
  currentPlan: PlanTier,
  targetPlan: PlanTier,
): Promise<PlanChangeResult> {
  if (targetPlan === 'enterprise') {
    return {
      ok: false,
      redirectUrl: null,
      subscription: null,
      error: 'Enterprise plans require contacting sales.',
    };
  }
  try {
    if (requiresCheckout(currentPlan, targetPlan)) {
      const { url } = await api.createCheckoutSession(orgId, targetPlan);
      return { ok: true, redirectUrl: url, subscription: null, error: '' };
    }
    const subscription = await api.changePlan(orgId, targetPlan);
    return { ok: true, redirectUrl: null, subscription, error: '' };
  } catch (err) {
    return {
      ok: false,
      redirectUrl: null,
      subscription: null,
      error: subscriptionErrorMessage(err, 'Failed to change plan'),
    };
  }
}

// =============================================================================
// Add-payment-method (Stripe Elements SetupIntent) flow
// =============================================================================

/**
 * The browser side of the Stripe Elements SetupIntent confirmation, declared
 * structurally so the VM does not depend on `@stripe/stripe-js` directly. The
 * concrete implementation in {@link PaymentMethodForm} wraps Stripe.js
 * `confirmSetup`; tests/storybook inject a fake. Returns the new payment-method
 * id on success or an error message on failure (declined card, validation, etc).
 */
export interface StripeCardConfirmer {
  confirm(
    clientSecret: string,
  ): Promise<{ ok: true; paymentMethodId: string } | { ok: false; error: string }>;
}

/** Lifecycle of the add-card modal. */
export type AddCardStatus = 'idle' | 'creating-intent' | 'confirming' | 'done' | 'error';

/** Immutable snapshot of the add-card modal. */
export interface AddCardState {
  open: boolean;
  status: AddCardStatus;
  /** SetupIntent client secret once created (empty until then). */
  clientSecret: string;
  /** Error message from the last attempt (empty when none). */
  error: string;
}

/** The initial (closed) add-card state. */
export function initialAddCardState(): AddCardState {
  return { open: false, status: 'idle', clientSecret: '', error: '' };
}

/** Open the add-card modal with a fresh form. */
export function openAddCard(): AddCardState {
  return { ...initialAddCardState(), open: true };
}

/** Result of the add-card flow. */
export interface AddCardResult {
  ok: boolean;
  /** Next modal state (idle+closed on success, error carried on failure). */
  state: AddCardState;
  /** The newly-added payment-method id on success. */
  paymentMethodId: string | null;
}

/**
 * Run the full add-card flow:
 *   1. Ask ah-billing to create a Stripe SetupIntent (returns a client secret).
 *   2. Confirm the card with Stripe.js (Stripe Elements) via the injected
 *      {@link StripeCardConfirmer} — the raw card data never reaches our servers.
 *
 * On success the modal closes and the new payment-method id is returned (so the
 * caller can refresh the list); on any failure the modal stays open carrying the
 * error. Pure with respect to the injected `api` + `confirmer`.
 */
export async function submitAddCard(
  api: SubscriptionApi,
  orgId: string,
  confirmer: StripeCardConfirmer,
): Promise<AddCardResult> {
  let clientSecret: string;
  try {
    const intent = await api.addPaymentMethod(orgId);
    clientSecret = intent.clientSecret;
  } catch (err) {
    return {
      ok: false,
      state: {
        open: true,
        status: 'error',
        clientSecret: '',
        error: subscriptionErrorMessage(err, 'Failed to start adding a card'),
      },
      paymentMethodId: null,
    };
  }

  const confirmation = await confirmer.confirm(clientSecret);
  if (!confirmation.ok) {
    return {
      ok: false,
      state: {
        open: true,
        status: 'error',
        clientSecret,
        error: confirmation.error || 'Card confirmation failed',
      },
      paymentMethodId: null,
    };
  }
  return {
    ok: true,
    state: initialAddCardState(),
    paymentMethodId: confirmation.paymentMethodId,
  };
}
