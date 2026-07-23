/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Marketplace feature-slot (thin route shell, PM2 / EX17 re-gate).
 *
 * RE-GATED per `specs/Public/Extras-Marketplace-WebUI.md`: the OSS Marketplace
 * FRAMEWORK (browse / install / enable-disable of free & OSS Extras, options +
 * default editors, disabled card, self-hosted-admin catalog management) renders
 * UNCONDITIONALLY — it is OSS-available and no longer wrapped in `PlatformOnly`.
 * Only the commercial paid-Extra purchase / entitlement flow and the
 * multi-tenant admin (the `MarketplacePage` from the platform submodule via the
 * `@agent-harbor/platform-contract/marketplace` seam) stay behind
 * `<PlatformOnly feature="billing">`, degrading to an `UpgradeCTA` in OSS while
 * the framework around it renders.
 *
 * This replaces today's whole-route `<PlatformOnly feature="billing">` that
 * showed only an upgrade CTA for the entire marketplace in the OSS edition.
 *
 * No Stripe loader is threaded through — the paid-Extra purchase flow is a plain
 * Stripe Checkout REDIRECT (the returned URL from `createExtraCheckout`), so the
 * shell never imports `@stripe/stripe-js`.
 */

import { Show } from 'solid-js';
import { Title } from '@solidjs/meta';
import { MarketplacePage } from '@agent-harbor/platform-contract/marketplace';
import { apiClient } from '~/lib/api';
import { MarketplaceFramework } from '~/components/marketplace/MarketplaceFramework';
import { PlatformOnly } from '~/components/platform/PlatformOnly';
import { usePlatform } from '~/contexts/PlatformContext';

/**
 * The commercial purchase / entitlement + multi-tenant-admin surface. Renders the
 * real `MarketplacePage` from the platform submodule; gated behind `billing`.
 */
function CommercialMarketplace() {
  const { user } = usePlatform();
  const orgId = () => user()?.orgId ?? '';

  return (
    <Show
      when={orgId()}
      fallback={
        <p class="mx-auto max-w-5xl px-4 py-4 font-mono text-sm text-secondary">
          You are not part of an organization yet.
        </p>
      }
    >
      <MarketplacePage api={apiClient} orgId={orgId()} />
    </Show>
  );
}

export default function MarketplaceRoute() {
  return (
    <>
      <Title>Marketplace - Agent Harbor</Title>
      {/* OSS framework — always rendered (browse / install / manage). */}
      <MarketplaceFramework />
      {/* Commercial-only — paid purchase / entitlement + multi-tenant admin. */}
      <PlatformOnly feature="billing" featureLabel="Paid Extras & multi-tenant admin">
        <CommercialMarketplace />
      </PlatformOnly>
    </>
  );
}
