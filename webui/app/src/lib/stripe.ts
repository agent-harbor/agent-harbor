/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Stripe.js boundary for the M7 subscription UI.
 *
 * The commercial `PaymentMethodForm` (in the platform submodule) is Stripe-SDK
 * agnostic: it receives a `StripeLoader` factory via props. This module is the
 * ONLY place the dashboard imports `@stripe/stripe-js`; it keeps Stripe at the
 * route-shell boundary so the platform submodule never statically depends on the
 * SDK and the open-source (submodule-absent) build stays clean.
 *
 * The loader mounts a Stripe Elements **Payment Element** in setup mode into the
 * modal's container and returns a confirmer whose `confirm(clientSecret)` runs
 * `stripe.confirmSetup({ elements, clientSecret, redirect: 'if_required' })`.
 * The raw card data is captured by Stripe's cross-origin iframe and confirmed
 * directly with Stripe — it never touches our servers (PCI scope minimisation).
 *
 * For e2e/storybook the SDK is mocked at this boundary: when
 * `window.__AH_STRIPE_MOCK__` is present (installed by the test harness via
 * `page.addInitScript`), the loader uses it instead of the real `loadStripe`.
 * See `webui/e2e-tests/tests/subscription-management.spec.ts`.
 *
 * @see https://docs.stripe.com/payments/save-and-reuse?platform=web
 * @see https://docs.stripe.com/js/setup_intents/confirm_setup
 */

import { loadStripe, type Stripe } from '@stripe/stripe-js';
import type { StripeCardConfirmer } from '@agent-harbor/platform-contract/subscription';
import { format, t } from '@agent-harbor/webui-shared/l10n';

/**
 * Shape of a test double the harness can inject on `window` to stand in for the
 * real Stripe SDK. It mirrors only the slice this boundary uses.
 */
export interface StripeMock {
  loadStripe(publishableKey: string): Promise<{
    elements(opts: { mode: 'setup'; currency: string }): {
      create(type: 'payment'): { mount(el: HTMLElement): void };
    };
    confirmSetup(opts: {
      elements: unknown;
      clientSecret: string;
      redirect: 'if_required';
    }): Promise<{
      error?: { message?: string };
      setupIntent?: { payment_method?: string | null };
    }>;
  }>;
}

declare global {
  interface Window {
    /** Test-only Stripe double installed by the e2e harness. */
    __AH_STRIPE_MOCK__?: StripeMock;
  }
}

/**
 * Build a `StripeLoader` bound to a publishable key. The route shell passes the
 * result to the commercial `SubscriptionPage` via props. Returns `undefined`
 * when no publishable key is configured so the page hides the add-card button
 * and falls back to the Stripe Customer Portal.
 */
export function makeStripeLoader(
  publishableKey: string | undefined,
): ((mountEl: HTMLElement) => Promise<StripeCardConfirmer>) | undefined {
  if (!publishableKey) return undefined;

  return async (mountEl: HTMLElement): Promise<StripeCardConfirmer> => {
    // Test seam: prefer an injected mock over the real SDK when present.
    const mock = typeof window !== 'undefined' ? window.__AH_STRIPE_MOCK__ : undefined;
    if (mock) {
      const stripe = await mock.loadStripe(publishableKey);
      const elements = stripe.elements({ mode: 'setup', currency: 'usd' });
      elements.create('payment').mount(mountEl);
      return {
        async confirm(clientSecret: string) {
          const result = await stripe.confirmSetup({
            elements,
            clientSecret,
            redirect: 'if_required',
          });
          if (result.error) {
            return {
              ok: false as const,
              error: result.error.message ?? format(t`Card confirmation failed`),
            };
          }
          return {
            ok: true as const,
            paymentMethodId: result.setupIntent?.payment_method ?? 'pm_unknown',
          };
        },
      };
    }

    const stripe: Stripe | null = await loadStripe(publishableKey);
    if (!stripe) {
      throw new Error(format(t`Stripe.js failed to load.`));
    }
    const elements = stripe.elements({ mode: 'setup', currency: 'usd' });
    const paymentElement = elements.create('payment');
    paymentElement.mount(mountEl);

    return {
      async confirm(clientSecret: string) {
        const result = await stripe.confirmSetup({
          elements,
          clientSecret,
          redirect: 'if_required',
        });
        if (result.error) {
          return {
            ok: false as const,
            error: result.error.message ?? format(t`Card confirmation failed`),
          };
        }
        const pm = result.setupIntent?.payment_method;
        const paymentMethodId = typeof pm === 'string' ? pm : (pm?.id ?? 'pm_unknown');
        return { ok: true as const, paymentMethodId };
      },
    };
  };
}
