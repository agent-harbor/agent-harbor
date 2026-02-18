/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Build information generated at build time.
 * This file serves as a placeholder for development.
 * It is overwritten by scripts/generate-build-info.ts during builds.
 */

export interface BuildInfo {
  /** Package version from package.json */
  version: string;
  /** Short git commit SHA */
  gitSha: string;
  /** Git branch name */
  gitBranch: string;
  /** Whether the working tree has uncommitted changes */
  gitDirty: boolean;
  /** Git describe output (includes tag info) */
  gitDescribe: string;
  /** Build timestamp (YYYY-MM-DD) */
  buildTimestamp: string;
  /** Whether this is a release build */
  isRelease: boolean;
}

// Development defaults - overwritten during build
export const buildInfo: BuildInfo = {
  version: '0.0.0-dev',
  gitSha: '',
  gitBranch: '',
  gitDirty: true,
  gitDescribe: '',
  buildTimestamp: 'development',
  isRelease: false,
};

/**
 * Generate version string for display.
 *
 * Format:
 * - Release: `0.1.0`
 * - Dev: `0.1.0-dev+a1b2c3d.main`
 * - Dirty: `0.1.0-dev+a1b2c3d.dirty`
 */
export function versionString(): string {
  if (buildInfo.isRelease) {
    return buildInfo.version;
  }

  let version = `${buildInfo.version}-dev`;

  if (buildInfo.gitSha) {
    version += `+${buildInfo.gitSha}`;

    if (buildInfo.gitDirty) {
      version += '.dirty';
    } else if (buildInfo.gitBranch) {
      // Sanitize branch name (replace / with -)
      version += `.${buildInfo.gitBranch.replace(/\//g, '-')}`;
    }
  }

  return version;
}

/**
 * Generate long version string with build details.
 *
 * Example: `0.1.0-dev+a1b2c3d.main (2026-02-18)`
 */
export function longVersionString(): string {
  const base = versionString();
  return `${base} (${buildInfo.buildTimestamp})`;
}
