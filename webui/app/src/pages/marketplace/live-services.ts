/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Marketplace page's live services: the API client.
 */

import { liveDepartmentConnectorsServices } from '../../components/marketplace/DepartmentConnectors';
import { apiClient } from '../../lib/api';
import type { MarketplaceServices } from './services';

export function createLiveMarketplaceServices(): MarketplaceServices {
  return { extensions: apiClient, connectors: liveDepartmentConnectorsServices };
}
