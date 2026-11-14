// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// SDS21 deliverable 4: flip the hardened Electron fuses on the packaged binary.
//
// Invoked from the electron-builder `afterPack` hook on EVERY platform (the
// spec requires the fuses "on all platforms", and the Linux GUI build in
// particular). It runs after the app directory is assembled and before
// electron-builder signs it, so the flipped fuses are covered by the final
// signature — the same inside-out ordering afterPack.cjs relies on for the
// macOS FSKit extension. See
// <https://www.electronjs.org/docs/latest/tutorial/fuses>.
//
// The values come from build-resources/fuses.config.cjs (the single source of
// truth). `@electron/fuses` must be present (it is a devDependency); a missing
// module is a hard build error, not a silent skip — shipping an unhardened
// binary would defeat the deliverable.

const path = module.require('node:path');

const { FUSE_VERSION, HARDENED_FUSES } = module.require('./fuses.config.cjs');

/**
 * Resolve the path to the packaged Electron binary whose fuses must be flipped.
 * electron-builder's afterPack `context` gives the output directory and the
 * product/executable name; the binary's location differs per platform.
 */
function electronBinaryPath(context) {
  const outDir = context.appOutDir;
  const productFilename = context.packager.appInfo.productFilename;
  switch (context.electronPlatformName) {
    case 'darwin':
    case 'mas':
      return path.join(outDir, `${productFilename}.app`, 'Contents', 'MacOS', productFilename);
    case 'win32':
      return path.join(outDir, `${productFilename}.exe`);
    default: {
      // Linux: electron-builder names the binary by the executableName, falling
      // back to the lowercased product name.
      const exe = context.packager.executableName || productFilename.toLowerCase();
      return path.join(outDir, exe);
    }
  }
}

/**
 * The hardened values keyed by their index in the V1 fuse wire, e.g.
 * `{ "0": false, "1": true, ... }`, for checks that read the wire itself
 * (scripts/linux-background-package.py verify). Throws on a name
 * `@electron/fuses` does not know, as `flipHardenedFuses` does.
 */
function hardenedFuseWire() {
  const { FuseV1Options } = module.require('@electron/fuses');
  const wire = {};
  for (const [name, value] of Object.entries(HARDENED_FUSES)) {
    if (!(name in FuseV1Options)) {
      throw new Error(`unknown Electron fuse "${name}" in fuses.config.cjs`);
    }
    wire[String(FuseV1Options[name])] = value;
  }
  return wire;
}

/**
 * Flip the hardened fuses on the packaged binary for `context`, or on
 * `binary` when given (the Linux hook passes the renamed Electron executable
 * when its dispatcher is already installed). Returns the binary's path so the
 * caller can log it.
 */
async function flipHardenedFuses(context, binary = electronBinaryPath(context)) {
  // Loaded lazily and by its real entrypoint so this file can be required by
  // the config check without pulling in the native-ish packaging dep.
  const fuses = module.require('@electron/fuses');
  const { flipFuses, FuseVersion, FuseV1Options } = fuses;

  if (FUSE_VERSION !== '1') {
    throw new Error(`unsupported fuse version ${FUSE_VERSION}; this hook targets V1`);
  }

  // Map the string keys in the shared config onto the FuseV1Options enum,
  // failing loudly on any key @electron/fuses does not know (a typo must not
  // silently leave a fuse at its insecure default).
  const flips = { version: FuseVersion.V1 };
  for (const [name, value] of Object.entries(HARDENED_FUSES)) {
    if (!(name in FuseV1Options)) {
      throw new Error(`unknown Electron fuse "${name}" in fuses.config.cjs`);
    }
    flips[FuseV1Options[name]] = value;
  }

  await flipFuses(binary, flips);
  return binary;
}

module.exports = { electronBinaryPath, flipHardenedFuses, hardenedFuseWire };
