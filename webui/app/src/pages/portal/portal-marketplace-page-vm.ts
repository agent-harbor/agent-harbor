/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The portal marketplace page's ViewModel (`/portal/marketplace`;
 * WTA-AREQ4): the OSS framework's Extensions calls, and the platform's paid-Extension
 * calls with the viewer's organization (empty when they belong to none).
 */

import type { Accessor } from 'solid-js';
import type { MarketplaceApi as CommercialMarketplaceApi } from '@agent-harbor/platform-contract/marketplace';

import type { MarketplaceApi } from '../../components/marketplace/MarketplaceFramework';
import { createOrgPlatformPageVM, type OrgPlatformPageVM } from './org-platform-page-vm';

export interface PortalMarketplacePageVM extends OrgPlatformPageVM<CommercialMarketplaceApi> {
  extensions: MarketplaceApi;
}

export function createPortalMarketplacePageVM(
  services: { extensions: MarketplaceApi; marketplace: CommercialMarketplaceApi },
  options: { orgId: Accessor<string> },
): PortalMarketplacePageVM {
  return {
    ...createOrgPlatformPageVM(services.marketplace, { orgId: options.orgId }),
    extensions: services.extensions,
  };
}
