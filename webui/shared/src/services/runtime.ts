/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { Layer } from 'effect';
import type { ApiClient } from './api-client.js';
import type { Clock } from './clock.js';
import type { SSEManager } from './sse-manager.js';
import type { Storage } from './storage.js';

/**
 * Composes host-provided service layers into the runtime used by shared
 * ViewModels and connected adapters.
 */
export function createRuntimeLayer(
  clock: Layer.Layer<Clock>,
  apiClient: Layer.Layer<ApiClient>,
  sseManager: Layer.Layer<SSEManager>,
  storage: Layer.Layer<Storage>,
) {
  return Layer.mergeAll(clock, apiClient, sseManager, storage);
}
