/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

export * from '@agent-harbor/webui-shared/services/sse-manager';

import {
  createEventSourceFactory,
  createSSEManagerLayer,
} from '@agent-harbor/webui-shared/services/sse-manager';
import { apiClient } from '../lib/api.js';

export const LiveSSEManager = createSSEManagerLayer(createEventSourceFactory(apiClient));
