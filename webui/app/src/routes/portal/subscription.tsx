/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Subscription & Plan Management Page (thin route shell, M7).
 *
 * Gates on the `billing` platform capability (UpgradeCTA in local/non-platform
 * mode) and, in commercial mode, renders the real `SubscriptionPage` from the
 * platform submodule via the `@agent-harbor/platform-contract/subscription` seam.
 * (pages/portal/SubscriptionPageView). The shell supplies the subscription
 * calls (`usePortalPlatformServices`), the org id resolved from the platform
 * context, and the capabilities' publishable key for the Stripe loader; all
 * subscription logic (load, plan-change routing, proration, Stripe-Elements
 * add-card flow) lives in the commercial component + its viewmodel.
 *
 * Stripe is owned here at the route-shell boundary: this shell builds the
 * `StripeLoader` (the only place `@stripe/stripe-js` is imported, via
 * `~/lib/stripe`) and passes it down, so the platform submodule never depends on
 * the Stripe SDK directly.
 */

import { Title } from '@solidjs/meta';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import { usePlatform } from '~/contexts/PlatformContext';
import { SubscriptionPageView } from '~/pages/portal/SubscriptionPageView';
import { createSubscriptionPageVM } from '~/pages/portal/subscription-page-vm';
import { usePortalPlatformServices } from '~/pages/portal/platform-services-context';

export default function SubscriptionRoute() {
  const { user, capabilities } = usePlatform();
  const vm = createSubscriptionPageVM(usePortalPlatformServices(), {
    orgId: () => user()?.orgId ?? '',
    stripePublishableKey: () => capabilities().stripePublishableKey ?? undefined,
  });
  return (
    <>
      <Title>{format(t`Subscription Management - Agent Harbor`)}</Title>
      <SubscriptionPageView vm={vm} />
    </>
  );
}
