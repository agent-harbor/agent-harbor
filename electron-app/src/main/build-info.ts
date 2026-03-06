/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Fallback build metadata for local/dev workflows.
 * CI/release builds overwrite this file via:
 *   yarn generate-build-info
 */

export interface BuildInfo {
  version: string;
  commit: string;
  branch: string;
  commitDate: string;
  dirty: boolean;
}

export const buildInfo: BuildInfo = {
  version: '0.0.0-dev',
  commit: 'unknown',
  branch: 'unknown',
  commitDate: 'unknown',
  dirty: false,
};

export const longVersionString = `${buildInfo.version} (${buildInfo.commit})`;
