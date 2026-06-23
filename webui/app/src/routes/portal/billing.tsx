/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Billing & Invoices Page (thin route shell, M8).
 *
 * Gates on the `billing` platform capability (UpgradeCTA in local/non-platform
 * mode) and, in commercial mode, renders the real `BillingPage` from the
 * platform submodule via the `@agent-harbor/platform-contract/billing` seam. The
 * shell injects the `apiClient`, the org id resolved from the platform context,
 * and a Stripe loader built from the capabilities' publishable key; all billing
 * logic (load, invoice sorting/filtering, cost summary, payment-method
 * management, the Stripe-Elements add-card flow) lives in the commercial
 * component + its viewmodel.
 *
 * Stripe is owned here at the route-shell boundary: this shell builds the
 * `StripeLoader` (the only place `@stripe/stripe-js` is imported, via
 * `~/lib/stripe`) and passes it down, so the platform submodule never depends on
 * the Stripe SDK directly — exactly the M7 subscription pattern.
 */

import { Show, createMemo } from 'solid-js';
import { Title } from '@solidjs/meta';
import { BillingPage } from '@agent-harbor/platform-contract/billing';
import { apiClient } from '~/lib/api';
import { makeStripeLoader } from '~/lib/stripe';
import { PlatformOnly } from '~/components/platform/PlatformOnly';
import { usePlatform } from '~/contexts/PlatformContext';

function BillingContent() {
  const { user, capabilities } = usePlatform();
  const orgId = () => user()?.orgId ?? '';
  // Build the Stripe loader once from the publishable key the access point
  // surfaces in the capabilities payload. Undefined when Stripe is unconfigured.
  const stripeLoader = createMemo(() =>
    makeStripeLoader(capabilities().stripePublishableKey ?? undefined),
  );
  // Only forward `stripeLoader` when one is available — the prop is optional and
  // the app compiles with `exactOptionalPropertyTypes`, so an explicit
  // `undefined` is not assignable. Absent → the page hides the add-card button
  // and uses the Stripe Customer Portal instead.
  const loaderProp = createMemo(() => {
    const loader = stripeLoader();
    return loader ? { stripeLoader: loader } : {};
  });

  return (
    <Show
      when={orgId()}
      fallback={
        <div class="mx-auto max-w-5xl px-4 py-8">
          <h1 class="font-mono text-2xl font-bold text-primary">Billing &amp; Invoices</h1>
          <p class="mt-4 font-mono text-sm text-secondary">
            You are not part of an organization yet.
          </p>
        </div>
      }
    >
      <BillingPage api={apiClient} orgId={orgId()} {...loaderProp()} />
    </Show>
  );
}

export default function BillingRoute() {
  return (
    <>
      <Title>Billing &amp; Invoices - Agent Harbor</Title>
      <PlatformOnly feature="billing" featureLabel="Billing & Invoices">
        <BillingContent />
      </PlatformOnly>
    </>
  );
}
