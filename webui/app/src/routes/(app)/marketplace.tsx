/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * EX17 — the in-app Marketplace route. Renders the OSS Marketplace FRAMEWORK
 * (browse / install / manage) unconditionally: the framework is OSS-available,
 * so this route is NOT gated behind `PlatformOnly`. The commercial
 * paid-purchase / entitlement flow lives in the portal `MarketplacePage`
 * (`portal/marketplace.tsx`), the only surface still wrapped in `PlatformOnly`.
 */

import { Title } from '@solidjs/meta';
import { MarketplaceFramework } from '~/components/marketplace/MarketplaceFramework';

export default function MarketplaceRoute() {
  return (
    <>
      <Title>Marketplace — Agent Harbor</Title>
      <MarketplaceFramework />
    </>
  );
}
