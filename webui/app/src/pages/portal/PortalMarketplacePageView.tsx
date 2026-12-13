/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The portal's marketplace page (`/portal/marketplace`, PM2 / EX17,
 * specs/Extensions-Marketplace-WebUI.md): the OSS Marketplace framework (browse,
 * install, enable or disable free and OSS Extensions, their options and
 * defaults) always, and below it, behind the platform's `billing`
 * capability (elsewhere, the upgrade card), the platform's paid-Extension
 * purchase and multi-tenant admin for the viewer's organization through the
 * `@agent-harbor/platform-contract/marketplace` seam.
 */

import { Show, type JSX } from 'solid-js';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { MarketplacePage } from '@agent-harbor/platform-contract/marketplace';

import { MarketplaceFramework } from '../../components/marketplace/MarketplaceFramework';
import { PlatformOnly } from '../../components/platform/PlatformOnly';
import type { PortalMarketplacePageVM } from './portal-marketplace-page-vm';

export function PortalMarketplacePageView(props: { vm: PortalMarketplacePageVM }): JSX.Element {
  return (
    <>
      <MarketplaceFramework api={props.vm.extensions} />
      <PlatformOnly
        feature="billing"
        featureLabel={format(t`Paid Extensions & multi-tenant admin`)}
      >
        <Show
          when={props.vm.orgId()}
          fallback={
            <p class="max-w-2xl text-sm text-secondary" data-testid="portal-no-organization">
              {format(t`You are not part of an organization yet.`)}
            </p>
          }
        >
          {orgId => <MarketplacePage api={props.vm.api} orgId={orgId()} />}
        </Show>
      </PlatformOnly>
    </>
  );
}
