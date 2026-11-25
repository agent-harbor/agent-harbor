/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The version string every surface of the app reports: `<version> (<revision>)`
 * (specs/Packaging.md § "Version and revision stamp").
 *
 * - The version is `app.getVersion()`, the `version` of the packaged app's
 *   `package.json`.
 * - The revision is the 12-character commit the app was built from, which the
 *   packaging step writes into the same `package.json` as
 *   `agentHarbor.revision`: electron-builder's beforePack hook
 *   (build-resources/source-revision.cjs) through `extraMetadata`, and
 *   nix/macos-app.nix through scripts/assemble-macos-app.py. A development run
 *   has no stamp and reports `unknown`.
 *
 * Neither value is compiled into the main-process bundle, so the bundle does not
 * change with every commit and no build edits a tracked file to stamp it.
 */

import { readFileSync } from 'fs';
import { join } from 'path';

/** The value reported when the app carries no revision stamp. */
export const UNKNOWN_REVISION = 'unknown';

const REVISION_PATTERN = /^[0-9a-f]{12}$/;

/**
 * The `agentHarbor.revision` of `<appPath>/package.json`, or `unknown` when the
 * file, the field or a well-formed 12-character commit is missing. Electron's
 * `fs` reads through `app.asar`, so `appPath` is `app.getAppPath()` as is.
 */
export function readSourceRevision(appPath: string): string {
  try {
    const metadata: unknown = JSON.parse(readFileSync(join(appPath, 'package.json'), 'utf8'));
    const revision = (metadata as { agentHarbor?: { revision?: unknown } } | null)?.agentHarbor
      ?.revision;
    return typeof revision === 'string' && REVISION_PATTERN.test(revision)
      ? revision
      : UNKNOWN_REVISION;
  } catch {
    return UNKNOWN_REVISION;
  }
}

/**
 * `<version> (<revision>)` for an app whose root is `appPath`. Callers pass
 * `app.getVersion()` and `app.getAppPath()`; this module does not import
 * Electron, so it runs under the unit tests as is.
 */
export function appVersionString(version: string, appPath: string): string {
  return `${version} (${readSourceRevision(appPath)})`;
}
