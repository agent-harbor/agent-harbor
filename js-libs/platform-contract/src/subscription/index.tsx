/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Open-source fallback for the commercial Subscription & Plan page (M7).
 *
 * Subscription management (plan comparison, upgrade/downgrade via Stripe
 * Checkout, payment methods via Stripe Elements) is a platform (commercial)
 * feature. The open-dashboard route shell renders the real page ONLY when the
 * platform `billing` capability is enabled (`PlatformOnly`); in local/OSS mode
 * the shell shows the UpgradeCTA instead and this component is never mounted. It
 * exists purely to keep the `@agent-harbor/platform-contract/subscription` import
 * seam resolvable when the private `platform/` submodule is absent (so the
 * dashboard builds in the ABSENT matrix configuration).
 *
 * It is a genuine, non-throwing component: if it ever did render, it shows a
 * clear "available on Agent Harbor Cloud" notice rather than crashing. When the
 * submodule IS present, the bundler aliases this subpath to the real
 * implementation in `platform/src/subscription/`.
 */

import type { JSX } from 'solid-js';
import type { SubscriptionApi, StripeCardConfirmer } from '../viewmodel/subscription-vm';

export type { SubscriptionApi, StripeCardConfirmer };

/** Mirrors the commercial `StripeLoader` so the seam is type-compatible. */
export type StripeLoader = (mountEl: HTMLElement) => Promise<StripeCardConfirmer>;

/** Mirrors the commercial `SubscriptionPageProps` so the seam is type-compatible. */
export interface SubscriptionPageProps {
  api: SubscriptionApi;
  orgId: string;
  stripeLoader?: StripeLoader;
}

export function SubscriptionPage(_props: SubscriptionPageProps): JSX.Element {
  return (
    <div class="flex min-h-[60vh] items-center justify-center bg-surface-page px-4">
      <div class="w-full max-w-md rounded-lg border border-bdr bg-surface-card p-8 text-center">
        <h1 class="font-mono text-2xl font-bold text-brand-primary">Agent Harbor</h1>
        <p class="mt-4 text-sm text-secondary">
          Subscription management is available on Agent Harbor Cloud.
        </p>
      </div>
    </div>
  );
}
