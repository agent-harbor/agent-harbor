/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Resolve the Electron executable path.
 *
 * On NixOS the npm-installed binary cannot run (dynamic linker mismatch),
 * so prefer the nix-provided path exported by the dev shell via AH_ELECTRON_PATH.
 */

import { createRequire } from 'node:module';
import { fileURLToPath } from 'url';

const require = createRequire(fileURLToPath(import.meta.url));

export function resolveElectronExecutable(): string | undefined {
  if (process.env.AH_ELECTRON_PATH) {
    return process.env.AH_ELECTRON_PATH;
  }
  try {
    const binPath = require('electron') as unknown as string;
    return binPath;
  } catch {
    return undefined;
  }
}
