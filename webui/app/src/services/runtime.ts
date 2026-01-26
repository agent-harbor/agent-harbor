/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { Layer } from 'effect';
import { LiveClock } from './clock';
import { LiveApiClient } from './api-client';
import { LiveSSEManager } from './sse-manager';
import { LiveStorage } from './storage';

/**
 * Live layer for production use.
 * Composes all live service implementations.
 */
export const LiveLayer = Layer.mergeAll(LiveClock, LiveApiClient, LiveSSEManager, LiveStorage);

/**
 * Gets the live layer for production use.
 *
 * This function returns a Layer that combines all production service
 * implementations (LiveClock, LiveApiClient, LiveSSEManager, LiveStorage).
 *
 * @returns Layer with all live services
 */
export function getLiveRuntime() {
  return LiveLayer;
}

