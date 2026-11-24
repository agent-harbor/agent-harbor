/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The portal platform pages' live services: the REST client, and Stripe built
 * at this boundary (`lib/stripe`, the only importer of `@stripe/stripe-js`),
 * so the platform submodule never depends on the Stripe SDK.
 */

import { apiClient } from '../../lib/api';
import { makeStripeLoader } from '../../lib/stripe';
import type { PortalPlatformServices } from './platform-services';

export function createLivePortalPlatformServices(): PortalPlatformServices {
  return {
    billing: apiClient,
    subscription: apiClient,
    executors: apiClient,
    marketplace: apiClient,
    usage: apiClient,
    orgConfig: apiClient,
    teamManagement: apiClient,
    team: apiClient,
    orgSettings: apiClient,
    stripeLoader: publishableKey => makeStripeLoader(publishableKey),
  };
}
