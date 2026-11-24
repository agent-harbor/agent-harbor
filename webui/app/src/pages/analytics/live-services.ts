/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Analytics page's live services: the API client and the platform
 * context's capabilities and viewer.
 */

import { apiClient } from '../../lib/api';
import type { PlatformCapabilities, PlatformUser } from '../../contexts/PlatformContext';
import type { AnalyticsServices } from './services';

export function createLiveAnalyticsServices(platform: {
  capabilities: () => PlatformCapabilities;
  user: () => PlatformUser | null;
}): AnalyticsServices {
  return { api: apiClient, capabilities: platform.capabilities, user: platform.user };
}
