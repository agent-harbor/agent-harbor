/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The subscription page's ViewModel (`/portal/subscription`, M7;
 * WTA-AREQ4): what the platform's subscription page is handed: the
 * subscription calls, the viewer's organization, and Stripe's card entry
 * when the deployment has a publishable key.
 */

import { createMemo, type Accessor } from 'solid-js';
import type { StripeLoader } from '@agent-harbor/platform-contract/billing';
import type { SubscriptionApi } from '@agent-harbor/platform-contract/subscription';

import type { PortalPlatformServices } from './platform-services';

export interface SubscriptionPageVM {
  api: SubscriptionApi;
  /** The viewer's organization; empty when they belong to none. */
  orgId: Accessor<string>;
  stripeLoader: Accessor<StripeLoader | undefined>;
}

export function createSubscriptionPageVM(
  services: Pick<PortalPlatformServices, 'subscription' | 'stripeLoader'>,
  options: { orgId: Accessor<string>; stripePublishableKey: Accessor<string | undefined> },
): SubscriptionPageVM {
  return {
    api: services.subscription,
    orgId: options.orgId,
    // Built once per publishable key.
    stripeLoader: createMemo(() => services.stripeLoader(options.stripePublishableKey())),
  };
}
