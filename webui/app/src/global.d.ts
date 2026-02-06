/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/// <reference types="vite/client" />

/**
 * SolidJS hydration tracking object.
 * This is used internally by SolidJS to track hydration state.
 * We declare it here to support CSR-only rendering in entry-client-csr.tsx
 * where we initialize it to prevent hydration errors.
 */
interface SolidHydrationState {
  done: boolean;
  completed: Set<unknown>;
  events: unknown[];
  r: Record<string, unknown>;
}

declare global {
  /**
   * SolidJS hydration state - used in CSR mode to prevent hydration errors.
   */
  var _$HY: SolidHydrationState | undefined;
}

export {};
