/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Where the macOS app bundle ships the privileged daemon's installer.
 *
 * Both macOS bundles put the binary at `Contents/Resources/cli/ah-fs-snapshots-daemon`:
 * electron-builder's `extraResources` (`electron-builder.yml`, one entry per
 * architecture with the same destination) and the Nix app (`nix/macos-app.nix`
 * `cliPortable`). Each bundle is one architecture (specs/Packaging.md, macOS
 * app bundle), so there is no arch-suffixed copy to choose between. The
 * installer stages the binary out of the bundle and never writes inside it
 * (`crates/ah-fs-snapshots-daemon/src/install.rs`).
 *
 * This module has no Electron dependency, so its tests run under plain Node.
 */

import { join } from 'path';

/** The daemon binary's path relative to the app's `Resources/` directory. */
export const DAEMON_BINARY_RELATIVE_PATH = join('cli', 'ah-fs-snapshots-daemon');

/**
 * The daemon binary inside a packaged app.
 *
 * @param resourcesPath - The app's `Contents/Resources` (Electron's `process.resourcesPath`).
 * @returns Absolute path to the bundled `ah-fs-snapshots-daemon`.
 */
export function daemonBinaryPath(resourcesPath: string): string {
  return join(resourcesPath, DAEMON_BINARY_RELATIVE_PATH);
}
