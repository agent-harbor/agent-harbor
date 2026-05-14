/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * SolidStart WebUI SSE connection glue.
 */

import { createSessionSubscriptionManager } from '@agent-harbor/webui-shared/lib/sse-manager';

import { apiClient } from './api.js';

const manager = createSessionSubscriptionManager(
  apiClient,
  typeof console !== 'undefined' ? console : undefined,
);

export const subscribeToSession = manager.subscribeToSession;
export const getConnectionStats = manager.getConnectionStats;
