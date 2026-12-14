/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The subscription page (`/portal/subscription`, M7): the plan, seats,
 * plan changes and cancellation. It needs the platform's `billing`
 * capability (elsewhere, the upgrade card) and an organization; the page is
 * the platform's, through the `@agent-harbor/platform-contract/subscription`
 * seam (without the platform submodule, the contract's notice).
 */

import { Show, type JSX } from 'solid-js';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { SubscriptionPage } from '@agent-harbor/platform-contract/subscription';

import { PlatformOnly } from '../../components/platform/PlatformOnly';
import { stripeLoaderProp } from './BillingPageView';
import { NoOrganization } from './NoOrganization';
import type { SubscriptionPageVM } from './subscription-page-vm';

export function SubscriptionPageView(props: { vm: SubscriptionPageVM }): JSX.Element {
  return (
    <PlatformOnly feature="billing" featureLabel={format(t`Subscription Management`)}>
      <Show
        when={props.vm.orgId()}
        fallback={<NoOrganization title={t`Subscription Management`} />}
      >
        {orgId => (
          <SubscriptionPage
            api={props.vm.api}
            orgId={orgId()}
            {...stripeLoaderProp(props.vm.stripeLoader())}
          />
        )}
      </Show>
    </PlatformOnly>
  );
}
