/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The billing page's ViewModel (`/portal/billing`, M8; WTA-AREQ4): what the
 * platform's billing page is handed: the billing calls, the viewer's
 * organization, and Stripe's card entry when the deployment has a
 * publishable key (without it, the page uses the Stripe Customer Portal).
 */

import { createMemo, type Accessor } from 'solid-js';
import type { BillingApi, StripeLoader } from '@agent-harbor/platform-contract/billing';

import type { PortalPlatformServices } from './platform-services';

export interface BillingPageVM {
  api: BillingApi;
  /** The viewer's organization; empty when they belong to none. */
  orgId: Accessor<string>;
  stripeLoader: Accessor<StripeLoader | undefined>;
}

export function createBillingPageVM(
  services: Pick<PortalPlatformServices, 'billing' | 'stripeLoader'>,
  options: { orgId: Accessor<string>; stripePublishableKey: Accessor<string | undefined> },
): BillingPageVM {
  return {
    api: services.billing,
    orgId: options.orgId,
    // Built once per publishable key.
    stripeLoader: createMemo(() => services.stripeLoader(options.stripePublishableKey())),
  };
}
