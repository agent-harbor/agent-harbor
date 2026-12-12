/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * EX17 — the in-app Marketplace route. Renders the OSS Marketplace FRAMEWORK
 * (browse / install / manage) unconditionally: the framework is OSS-available,
 * so this route is NOT gated behind `PlatformOnly`. The commercial
 * paid-purchase / entitlement flow lives in the portal `MarketplacePage`
 * (`portal/marketplace.tsx`), the only surface still wrapped in `PlatformOnly`.
 *
 * Its second tab is the read-only **Department Connectors** catalog and
 * proposal queue (Department SaaS Connectors M6,
 * `specs/Department-SaaS-Connectors.md` "WebUI Surface").
 */

import { Title } from '@solidjs/meta';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import { MarketplacePageView } from '../../pages/marketplace/MarketplacePageView';
import { createMarketplacePageVM } from '../../pages/marketplace/marketplace-page-vm';
import { useMarketplaceServices } from '../../pages/marketplace/services-context';

export default function MarketplaceRoute() {
  const vm = createMarketplacePageVM(useMarketplaceServices());
  return (
    <>
      <Title>{format(t`Marketplace — Agent Harbor`)}</Title>
      <MarketplacePageView vm={vm} />
    </>
  );
}
