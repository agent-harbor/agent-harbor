/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Open-source fallback for the commercial Marketplace feature-slot (PM2).
 *
 * The in-product Marketplace (per-Extension SKU catalog, entitlement state, paid
 * purchase via Stripe Checkout) is a platform (commercial) feature. The
 * open-dashboard route shell renders the real page ONLY when the platform
 * `billing` capability is enabled (`PlatformOnly`); in local/OSS mode the shell
 * shows the UpgradeCTA instead and this component is never mounted. It exists
 * purely to keep the `@agent-harbor/platform-contract/marketplace` import seam
 * resolvable when the private `platform/` submodule is absent (so the dashboard
 * builds in the ABSENT matrix configuration).
 *
 * It is a genuine, non-throwing component: if it ever did render, it shows a
 * clear "available on Agent Harbor Cloud" notice rather than crashing. When the
 * submodule IS present, the bundler aliases this subpath to the real
 * implementation in `platform/src/marketplace/`.
 */

import type { JSX } from 'solid-js';
import type { MarketplaceApi } from '../viewmodel/marketplace-vm';

export type { MarketplaceApi };

/** Mirrors the commercial `MarketplacePageProps` so the seam is type-compatible. */
export interface MarketplacePageProps {
  api: MarketplaceApi;
  orgId: string;
}

export function MarketplacePage(_props: MarketplacePageProps): JSX.Element {
  return (
    <div class="flex min-h-[60vh] items-center justify-center bg-surface-page px-4">
      <div class="w-full max-w-md rounded-lg border border-bdr bg-surface-card p-8 text-center">
        <h1 class="font-mono text-2xl font-bold text-brand-primary">Agent Harbor</h1>
        <p class="mt-4 text-sm text-secondary">
          The Marketplace is available on Agent Harbor Cloud.
        </p>
      </div>
    </div>
  );
}
