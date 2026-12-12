/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Marketplace feature-slot (thin route shell, PM2 / EX17 re-gate).
 *
 * RE-GATED per `specs/Extensions-Marketplace-WebUI.md`: the OSS Marketplace
 * FRAMEWORK (browse / install / enable-disable of free & OSS Extensions, options +
 * default editors, disabled card, self-hosted-admin catalog management) renders
 * UNCONDITIONALLY — it is OSS-available and no longer wrapped in `PlatformOnly`.
 * Only the commercial paid-Extension purchase / entitlement flow and the
 * multi-tenant admin (the `MarketplacePage` from the platform submodule via the
 * `@agent-harbor/platform-contract/marketplace` seam) stay behind
 * `<PlatformOnly feature="billing">`, degrading to an `UpgradeCTA` in OSS while
 * the framework around it renders.
 *
 * This replaces today's whole-route `<PlatformOnly feature="billing">` that
 * showed only an upgrade CTA for the entire marketplace in the OSS edition.
 *
 * The page is pages/portal/PortalMarketplacePageView; the route supplies the
 * framework's Extensions calls (`useMarketplaceServices`), the commercial calls
 * (`usePortalPlatformServices`) and the org id from the platform context.
 *
 * No Stripe loader is threaded through — the paid-Extension purchase flow is a plain
 * Stripe Checkout REDIRECT (the returned URL from `createExtensionCheckout`), so the
 * shell never imports `@stripe/stripe-js`.
 */

import { Title } from '@solidjs/meta';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import { usePlatform } from '~/contexts/PlatformContext';
import { useMarketplaceServices } from '~/pages/marketplace/services-context';
import { PortalMarketplacePageView } from '~/pages/portal/PortalMarketplacePageView';
import { usePortalPlatformServices } from '~/pages/portal/platform-services-context';
import { createPortalMarketplacePageVM } from '~/pages/portal/portal-marketplace-page-vm';

export default function MarketplaceRoute() {
  const { user } = usePlatform();
  const vm = createPortalMarketplacePageVM(
    {
      extensions: useMarketplaceServices().extensions,
      marketplace: usePortalPlatformServices().marketplace,
    },
    { orgId: () => user()?.orgId ?? '' },
  );
  return (
    <>
      <Title>{format(t`Marketplace - Agent Harbor`)}</Title>
      <PortalMarketplacePageView vm={vm} />
    </>
  );
}
