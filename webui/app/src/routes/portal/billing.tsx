/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Billing & Invoices Page (thin route shell, M8).
 *
 * Gates on the `billing` platform capability (UpgradeCTA in local/non-platform
 * mode) and, in commercial mode, renders the real `BillingPage` from the
 * platform submodule via the `@agent-harbor/platform-contract/billing` seam
 * (pages/portal/BillingPageView). The shell supplies the billing calls
 * (`usePortalPlatformServices`), the org id resolved from the platform context,
 * and the capabilities' publishable key for the Stripe loader; all billing
 * logic (load, invoice sorting/filtering, cost summary, payment-method
 * management, the Stripe-Elements add-card flow) lives in the commercial
 * component + its viewmodel.
 *
 * Stripe is owned at the app boundary: the live services build the
 * `StripeLoader` (the only place `@stripe/stripe-js` is imported, via
 * `~/lib/stripe`) and the page passes it down, so the platform submodule
 * never depends on the Stripe SDK directly — exactly the M7 subscription
 * pattern.
 */

import { Title } from '@solidjs/meta';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import { usePlatform } from '~/contexts/PlatformContext';
import { BillingPageView } from '~/pages/portal/BillingPageView';
import { createBillingPageVM } from '~/pages/portal/billing-page-vm';
import { usePortalPlatformServices } from '~/pages/portal/platform-services-context';

export default function BillingRoute() {
  const { user, capabilities } = usePlatform();
  const vm = createBillingPageVM(usePortalPlatformServices(), {
    orgId: () => user()?.orgId ?? '',
    stripePublishableKey: () => capabilities().stripePublishableKey ?? undefined,
  });
  return (
    <>
      <Title>{format(t`Billing & Invoices - Agent Harbor`)}</Title>
      <BillingPageView vm={vm} />
    </>
  );
}
