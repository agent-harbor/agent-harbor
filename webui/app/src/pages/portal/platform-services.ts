/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * What the portal's platform pages (billing, subscription, executors, usage,
 * team, organization settings, the commercial marketplace) are given
 * (WTA-AREQ4): the calls each commercial page makes behind its
 * `@agent-harbor/platform-contract/*` seam, and Stripe's card entry. The live
 * set is the REST client and `lib/stripe`; a story or test supplies stand-ins
 * (`stand-ins/portal-platform.ts`).
 */

import type { BillingApi, StripeLoader } from '@agent-harbor/platform-contract/billing';
import type { ExecutorApi } from '@agent-harbor/platform-contract/executors';
import type { SubscriptionApi } from '@agent-harbor/platform-contract/subscription';
import type { MarketplaceApi as CommercialMarketplaceApi } from '@agent-harbor/platform-contract/marketplace';
import type { UsageApi } from '@agent-harbor/platform-contract/usage';
import type { OrgConfigApi, OrgSettingsApi } from '@agent-harbor/platform-contract/settings';
import type { TeamManagementApi, TeamApi } from '@agent-harbor/platform-contract/team';

export interface PortalPlatformServices {
  billing: BillingApi;
  subscription: SubscriptionApi;
  executors: ExecutorApi;
  marketplace: CommercialMarketplaceApi;
  usage: UsageApi;
  orgConfig: OrgConfigApi;
  teamManagement: TeamManagementApi;
  team: TeamApi;
  orgSettings: OrgSettingsApi;
  /** Stripe card entry for the deployment's publishable key; absent when Stripe is unconfigured. */
  stripeLoader: (publishableKey: string | undefined) => StripeLoader | undefined;
}
