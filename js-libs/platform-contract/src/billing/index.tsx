/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Open-source fallback for the commercial Billing & Invoices page (M8).
 *
 * Billing (invoice history, current-period cost summary, payment-method
 * management) is a platform (commercial) feature. The open-dashboard route shell
 * renders the real page ONLY when the platform `billing` capability is enabled
 * (`PlatformOnly`); in local/OSS mode the shell shows the UpgradeCTA instead and
 * this component is never mounted. It exists purely to keep the
 * `@agent-harbor/platform-contract/billing` import seam resolvable when the
 * private `platform/` submodule is absent (so the dashboard builds in the ABSENT
 * matrix configuration).
 *
 * It is a genuine, non-throwing component: if it ever did render, it shows a
 * clear "available on Agent Harbor Cloud" notice rather than crashing. When the
 * submodule IS present, the bundler aliases this subpath to the real
 * implementation in `platform/src/billing/`.
 */

import type { JSX } from 'solid-js';
import type { BillingApi } from '../viewmodel/billing-vm';
import type { StripeCardConfirmer } from '../viewmodel/subscription-vm';

export type { BillingApi, StripeCardConfirmer };

/** Mirrors the commercial `StripeLoader` so the seam is type-compatible. */
export type StripeLoader = (mountEl: HTMLElement) => Promise<StripeCardConfirmer>;

/** Mirrors the commercial `BillingPageProps` so the seam is type-compatible. */
export interface BillingPageProps {
  api: BillingApi;
  orgId: string;
  stripeLoader?: StripeLoader;
}

export function BillingPage(_props: BillingPageProps): JSX.Element {
  return (
    <div class="flex min-h-[60vh] items-center justify-center bg-surface-page px-4">
      <div class="w-full max-w-md rounded-lg border border-bdr bg-surface-card p-8 text-center">
        <h1 class="font-mono text-2xl font-bold text-brand-primary">Agent Harbor</h1>
        <p class="mt-4 text-sm text-secondary">
          Billing &amp; invoices are available on Agent Harbor Cloud.
        </p>
      </div>
    </div>
  );
}
