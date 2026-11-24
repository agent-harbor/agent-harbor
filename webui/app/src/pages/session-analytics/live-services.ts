/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Session Analytics page's live services: the REST client.
 */

import { apiClient } from '../../lib/api';
import type { SessionAnalyticsPageServices } from './services';

export function createLiveSessionAnalyticsPageServices(): SessionAnalyticsPageServices {
  return { api: apiClient };
}
