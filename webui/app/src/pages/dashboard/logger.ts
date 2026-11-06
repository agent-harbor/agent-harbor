/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The dashboard's logger: quiet while testing, so the console stays readable.
 */

export const dashboardLogger = {
  log: (...args: unknown[]) => {
    const isQuietMode = process.env['QUIET_MODE'] === 'true' || process.env['NODE_ENV'] === 'test';
    if (!isQuietMode) {
      console.log(...args);
    }
  },
};
