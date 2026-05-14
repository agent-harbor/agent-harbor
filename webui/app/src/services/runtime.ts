/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { createRuntimeLayer } from '@agent-harbor/webui-shared/services/runtime';

import { LiveApiClient } from './api-client.js';
import { LiveClock } from './clock.js';
import { LiveSSEManager } from './sse-manager.js';
import { LiveStorage } from './storage.js';

export const LiveLayer = createRuntimeLayer(LiveClock, LiveApiClient, LiveSSEManager, LiveStorage);

export function getLiveRuntime() {
  return LiveLayer;
}
