/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The billing page (`/portal/billing`, M8): invoices, the period's cost
 * summary and payment methods. It needs the platform's `billing` capability
 * (elsewhere, the upgrade card) and an organization; the page is the
 * platform's, through the `@agent-harbor/platform-contract/billing` seam
 * (without the platform submodule, the contract's notice).
 */

import { Show, type JSX } from 'solid-js';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { BillingPage, type StripeLoader } from '@agent-harbor/platform-contract/billing';

import { PlatformOnly } from '../../components/platform/PlatformOnly';
import type { BillingPageVM } from './billing-page-vm';
import { NoOrganization } from './NoOrganization';

/** The optional `stripeLoader` prop (an explicit `undefined` is not assignable). */
export function stripeLoaderProp(
  loader: StripeLoader | undefined,
): { stripeLoader: StripeLoader } | Record<string, never> {
  return loader ? { stripeLoader: loader } : {};
}

export function BillingPageView(props: { vm: BillingPageVM }): JSX.Element {
  return (
    <PlatformOnly feature="billing" featureLabel={format(t`Billing & Invoices`)}>
      <Show when={props.vm.orgId()} fallback={<NoOrganization title={t`Billing & Invoices`} />}>
        {orgId => (
          // The loader prop is optional: absent, the page hides the add-card button.
          <BillingPage
            api={props.vm.api}
            orgId={orgId()}
            {...stripeLoaderProp(props.vm.stripeLoader())}
          />
        )}
      </Show>
    </PlatformOnly>
  );
}
