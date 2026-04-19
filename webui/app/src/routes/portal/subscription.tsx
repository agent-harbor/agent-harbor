/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Subscription & Plan Management Page (M7)
 *
 * Displays current plan info, seat usage, plan comparison cards,
 * and payment method management via Stripe Customer Portal.
 */

import { createSignal, For, Show } from 'solid-js';
import { Title } from '@solidjs/meta';
import { PlatformOnly } from '~/components/platform/PlatformOnly';
import {
  PLANS,
  getUpgradeAction,
  formatSeatUsage,
  getSeatUsagePercent,
  formatPeriodEnd,
  formatCardDisplay,
  type PlanTier,
} from '@agent-harbor/platform/src/viewmodel/subscription-vm';
import { apiClient } from '~/lib/api';
import type { SubscriptionInfo, PaymentMethod } from '~/lib/api';

// =============================================================================
// Mock data — will be replaced with real API calls once org context is wired
// =============================================================================

const MOCK_ORG_ID = 'org-1';

const MOCK_SUBSCRIPTION: SubscriptionInfo = {
  id: 'sub-1',
  plan: 'team',
  status: 'active',
  seatsUsed: 3,
  seatsLimit: 10,
  currentPeriodEnd: '2026-05-19T00:00:00Z',
  cancelAtPeriodEnd: false,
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
];

// =============================================================================
// Component
// =============================================================================

export default function SubscriptionRoute() {
  const [subscription, setSubscription] = createSignal<SubscriptionInfo>(MOCK_SUBSCRIPTION);
  const [paymentMethods] = createSignal<PaymentMethod[]>(MOCK_PAYMENT_METHODS);
  const [showCancelConfirm, setShowCancelConfirm] = createSignal(false);
  const [actionError, setActionError] = createSignal('');
  const [cancelling, setCancelling] = createSignal(false);

  const currentPlan = () => subscription().plan;
  const isPaidPlan = () => currentPlan() !== 'free';

  // ---------------------------------------------------------------------------
  // Handlers
  // ---------------------------------------------------------------------------

  async function handleUpgrade(plan: PlanTier) {
    setActionError('');
    try {
      const { url } = await apiClient.createCheckoutSession(MOCK_ORG_ID, plan);
      window.location.href = url;
    } catch (err: unknown) {
      setActionError(err instanceof Error ? err.message : 'Failed to start checkout');
    }
  }

  async function handleCancelSubscription() {
    setActionError('');
    setCancelling(true);
    try {
      await apiClient.cancelSubscription(MOCK_ORG_ID);
      setSubscription(prev => ({ ...prev, cancelAtPeriodEnd: true }));
      setShowCancelConfirm(false);
    } catch (err: unknown) {
      setActionError(err instanceof Error ? err.message : 'Failed to cancel subscription');
    } finally {
      setCancelling(false);
    }
  }

  async function handleManagePaymentMethods() {
    setActionError('');
    try {
      const { url } = await apiClient.createPortalSession(MOCK_ORG_ID);
      window.location.href = url;
    } catch (err: unknown) {
      setActionError(err instanceof Error ? err.message : 'Failed to open billing portal');
    }
  }

  function handleContactSales() {
    window.location.href = 'mailto:sales@agent-harbor.com?subject=Enterprise Plan Inquiry';
  }

  // ---------------------------------------------------------------------------
  // Render
  // ---------------------------------------------------------------------------

  const planTiers: PlanTier[] = ['free', 'team', 'enterprise'];

  return (
    <>
      <Title>Subscription Management - Agent Harbor</Title>
      <PlatformOnly feature="billing" featureLabel="Subscription Management">
        <div class="mx-auto max-w-5xl px-4 py-8">
          {/* Header */}
          <div class="mb-6">
            <h1 class="font-mono text-2xl font-bold text-gray-200">Subscription Management</h1>
            <p class="mt-1 font-mono text-sm text-gray-400">
              Manage your plan, seats, and payment methods
            </p>
          </div>

          {/* Action error */}
          <Show when={actionError()}>
            <div class="mb-4 rounded-md border border-red-800 bg-red-900/20 px-4 py-3 text-sm text-red-400">
              {actionError()}
            </div>
          </Show>

          {/* Current Plan Section */}
          <div
            class="mb-8 rounded-lg border border-gray-800 bg-[#0d1117] p-6"
            data-testid="current-plan-section"
          >
            <div class="mb-4 flex items-center justify-between">
              <div class="flex items-center gap-3">
                <h2 class="font-mono text-lg font-semibold text-gray-200">Current Plan</h2>
                <span class="rounded-full bg-cyan-900/40 px-3 py-0.5 font-mono text-xs font-semibold text-cyan-400 border border-cyan-700">
                  {PLANS[currentPlan()].name}
                </span>
              </div>
              <Show when={isPaidPlan() && !subscription().cancelAtPeriodEnd}>
                <button
                  type="button"
                  onClick={() => setShowCancelConfirm(true)}
                  class="rounded-md border border-red-800 px-3 py-1.5 font-mono text-xs text-red-400 transition-colors hover:bg-red-900/30 hover:text-red-300"
                >
                  Cancel Subscription
                </button>
              </Show>
              <Show when={subscription().cancelAtPeriodEnd}>
                <span class="font-mono text-xs text-yellow-400">Cancels at end of period</span>
              </Show>
            </div>

            {/* Seat usage bar */}
            <div class="mb-3">
              <div class="mb-1 flex items-center justify-between">
                <span class="font-mono text-sm text-gray-400">Seat Usage</span>
                <span class="font-mono text-sm text-gray-200">
                  {formatSeatUsage(subscription().seatsUsed, subscription().seatsLimit)}
                </span>
              </div>
              <div class="h-2 w-full overflow-hidden rounded-full bg-gray-800">
                <div
                  class="h-full rounded-full bg-cyan-400 transition-all"
                  style={{
                    width: `${getSeatUsagePercent(subscription().seatsUsed, subscription().seatsLimit)}%`,
                  }}
                />
              </div>
            </div>

            {/* Renewal date */}
            <p class="font-mono text-sm text-gray-400">
              {formatPeriodEnd(subscription().currentPeriodEnd)}
            </p>
          </div>

          {/* Plan Comparison Section */}
          <div class="mb-8" data-testid="plan-comparison-section">
            <h2 class="mb-4 font-mono text-lg font-semibold text-gray-200">Plans</h2>
            <div class="grid gap-4 md:grid-cols-3">
              <For each={planTiers}>
                {tier => {
                  const plan = PLANS[tier];
                  const action = () => getUpgradeAction(currentPlan(), tier);
                  return (
                    <div
                      class={`rounded-lg border p-6 ${
                        plan.highlighted
                          ? 'border-cyan-700 bg-cyan-900/10'
                          : 'border-gray-800 bg-[#0d1117]'
                      }`}
                      data-testid={`plan-card-${tier}`}
                    >
                      <h3 class="mb-1 font-mono text-lg font-bold text-gray-200">{plan.name}</h3>
                      <p class="mb-4 font-mono text-sm text-gray-400">{plan.price}</p>
                      <ul class="mb-6 space-y-2">
                        <For each={plan.features}>
                          {feature => (
                            <li class="flex items-start gap-2 font-mono text-sm text-gray-300">
                              <span class="mt-0.5 text-cyan-400">&#10003;</span>
                              {feature}
                            </li>
                          )}
                        </For>
                      </ul>
                      {action() === 'current' ? (
                        <button
                          type="button"
                          disabled
                          class="w-full rounded-md bg-gray-800 px-4 py-2 font-mono text-sm font-semibold text-gray-500 cursor-not-allowed"
                        >
                          Current Plan
                        </button>
                      ) : action() === 'upgrade' ? (
                        <button
                          type="button"
                          onClick={() => handleUpgrade(tier)}
                          class="w-full rounded-md bg-cyan-600 px-4 py-2 font-mono text-sm font-semibold text-white transition-colors hover:bg-cyan-500"
                        >
                          Upgrade
                        </button>
                      ) : action() === 'contact' ? (
                        <button
                          type="button"
                          onClick={handleContactSales}
                          class="w-full rounded-md border border-gray-700 px-4 py-2 font-mono text-sm font-semibold text-gray-200 transition-colors hover:border-gray-600 hover:text-white"
                        >
                          Contact Sales
                        </button>
                      ) : (
                        <button
                          type="button"
                          onClick={() => handleUpgrade(tier)}
                          class="w-full rounded-md border border-gray-700 px-4 py-2 font-mono text-sm font-semibold text-gray-200 transition-colors hover:border-gray-600 hover:text-white"
                        >
                          Downgrade
                        </button>
                      )}
                    </div>
                  );
                }}
              </For>
            </div>
          </div>

          {/* Payment Methods Section */}
          <div
            class="rounded-lg border border-gray-800 bg-[#0d1117] p-6"
            data-testid="payment-methods-section"
          >
            <div class="mb-4 flex items-center justify-between">
              <h2 class="font-mono text-lg font-semibold text-gray-200">Payment Methods</h2>
              <button
                type="button"
                onClick={handleManagePaymentMethods}
                class="rounded-md bg-cyan-600 px-4 py-2 font-mono text-sm font-semibold text-white transition-colors hover:bg-cyan-500"
              >
                Manage Payment Methods
              </button>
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
                      </div>
                      <Show when={pm.isDefault}>
                        <span class="rounded-full bg-cyan-900/40 px-2 py-0.5 font-mono text-xs text-cyan-400 border border-cyan-700">
                          Default
                        </span>
                      </Show>
                    </div>
                  )}
                </For>
              </div>
            </Show>
          </div>

          {/* Cancel Confirmation Modal */}
          <Show when={showCancelConfirm()}>
            <div class="fixed inset-0 z-50 flex items-center justify-center bg-black/60">
              <div class="w-full max-w-md rounded-lg border border-gray-800 bg-[#0d1117] p-6">
                <h2 class="mb-2 font-mono text-lg font-bold text-gray-200">Cancel Subscription?</h2>
                <p class="mb-4 font-mono text-sm text-gray-400">
                  Your subscription will remain active until the end of the current billing period.
                  After that, you'll be downgraded to the Free plan.
                </p>
                <div class="flex justify-end gap-3">
                  <button
                    type="button"
                    onClick={() => setShowCancelConfirm(false)}
                    class="rounded-md border border-gray-700 px-4 py-2 font-mono text-sm text-gray-400 transition-colors hover:text-gray-200"
                  >
                    Keep Subscription
                  </button>
                  <button
                    type="button"
                    disabled={cancelling()}
                    onClick={handleCancelSubscription}
                    class="rounded-md bg-red-600 px-4 py-2 font-mono text-sm font-semibold text-white transition-colors hover:bg-red-500 disabled:opacity-50"
                  >
                    {cancelling() ? 'Cancelling...' : 'Confirm Cancel'}
                  </button>
                </div>
              </div>
            </div>
          </Show>
        </div>
      </PlatformOnly>
    </>
  );
}
