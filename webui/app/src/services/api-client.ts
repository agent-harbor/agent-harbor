/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

export * from '@agent-harbor/webui-shared/services/api-client';

import { createApiClientLayer } from '@agent-harbor/webui-shared/services/api-client';
import { apiClient } from '../lib/api.js';

export const LiveApiClient = createApiClientLayer(apiClient);
