/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * What the Marketplace page reaches (WTA-AREQ3, WTA-AREQ10): the Extensions
 * framework's calls and the Department Connectors tab's. The route supplies
 * the live set, a story the stand-in (`stand-ins/marketplace.ts`).
 */

import type { DepartmentConnectorsTabServices } from '../../components/marketplace/DepartmentConnectors';
import type { MarketplaceApi } from '../../components/marketplace/MarketplaceFramework';

export interface MarketplaceServices {
  extensions: MarketplaceApi;
  connectors: DepartmentConnectorsTabServices;
}
