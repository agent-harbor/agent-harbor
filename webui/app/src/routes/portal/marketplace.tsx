/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Marketplace feature-slot (thin route shell, PM2).
 *
 * Gates on the `billing` platform capability (UpgradeCTA in local/non-platform
 * mode) and, in commercial mode, renders the real `MarketplacePage` from the
 * platform submodule via the `@agent-harbor/platform-contract/marketplace` seam.
 * The shell injects the `apiClient` and the org id resolved from the platform
 * context; all marketplace logic (catalog load, entitlement state, purchase
 * routing) lives in the commercial component + its viewmodel.
 *
 * Unlike the Subscription shell, no Stripe loader is threaded through — the
 * paid-Extra purchase flow is a plain Stripe Checkout REDIRECT (the returned URL
 * from `createExtraCheckout`), so the shell never imports `@stripe/stripe-js`.
 */

import { Show } from 'solid-js';
import { Title } from '@solidjs/meta';
import { MarketplacePage } from '@agent-harbor/platform-contract/marketplace';
import { apiClient } from '~/lib/api';
import { PlatformOnly } from '~/components/platform/PlatformOnly';
import { usePlatform } from '~/contexts/PlatformContext';

function MarketplaceContent() {
  const { user } = usePlatform();
  const orgId = () => user()?.orgId ?? '';

  return (
    <Show
      when={orgId()}
      fallback={
        <div class="mx-auto max-w-5xl px-4 py-8">
          <h1 class="font-mono text-2xl font-bold text-primary">Marketplace</h1>
          <p class="mt-4 font-mono text-sm text-secondary">
            You are not part of an organization yet.
          </p>
        </div>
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
      <PlatformOnly feature="billing" featureLabel="Marketplace">
        <MarketplaceContent />
      </PlatformOnly>
    </>
  );
}
