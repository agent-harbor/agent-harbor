/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The platform admin pages' live services: the REST client.
 */

import { apiClient } from '../../lib/api';
import type { AdminPlatformApi } from './platform-services';

export function createLiveAdminPlatformApi(): AdminPlatformApi {
  return apiClient;
}
