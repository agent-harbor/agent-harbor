/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/// <reference types="vite/client" />

/**
 * SolidJS internal hydration state object.
 * Used to signal whether SSR hydration data is present and track hydration progress.
 */
interface SolidHydrationState {
  /** Whether hydration is complete */
  done: boolean;
  /** Set of completed hydration IDs */
  completed: Set<string>;
  /** Pending hydration events */
  events: unknown[];
  /** Hydration registry */
  r: Record<string, unknown>;
}

declare global {
  /**
   * SolidJS hydration state, set by the server during SSR.
   * In CSR-only mode, this can be manually initialized to prevent hydration errors.
   */
   
  var _$HY: SolidHydrationState | undefined;
}

export {};
