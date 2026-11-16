// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The check beforePack.cjs runs before a Linux package is built: the AppImage
// must be built from OUR toolset (specs/Packaging.md § "The AppImage runtime
// and the electron-builder toolset").
//
// electron-builder 26 takes the AppImage toolset from the directory named by
// APPIMAGE_TOOLS_PATH and, when that variable is unset, downloads the stock
// `appimage@<version>` release without a word
// (app-builder-lib out/toolsets/linux.js `getAppImageTools`). The stock runtime
// has the teardown race our runtime fixes, so a build that silently fell back
// to it would ship the dead FUSE mount again. electron-builder itself checks
// nothing about the directory but that four paths exist, so this also checks
// that the runtime is the one the toolset's manifest names.

const crypto = module.require('node:crypto');
const fs = module.require('node:fs');
const path = module.require('node:path');

const TOOLSET_VERSION = '1.0.3';
const MANIFEST = 'agent-harbor-toolset.json';
const MANIFEST_SCHEMA = 'agent-harbor.appimage-toolset.v1';
// builder-util's Arch enum: ia32 = 0, x64 = 1, armv7l = 2, arm64 = 3, universal = 4.
const ARCH_NAMES = { 1: 'x64', 3: 'arm64' };

/**
 * Throw unless `env.APPIMAGE_TOOLS_PATH` names our toolset and its runtime for
 * `arch` (builder-util's Arch value) matches the toolset's manifest, and
 * `toolsets.appimage` is the layout the toolset has. Returns the runtime's
 * path and SHA-256.
 */
function checkAppImageToolset({ env, arch, appimageToolset }) {
  if (appimageToolset !== TOOLSET_VERSION) {
    throw new Error(
      `electron-builder.yml must set toolsets.appimage to "${TOOLSET_VERSION}" (it is ${JSON.stringify(appimageToolset)}): ` +
        'our toolset has that layout',
    );
  }
  const dir = env.APPIMAGE_TOOLS_PATH;
  if (dir === undefined || dir.trim() === '') {
    throw new Error(
      'APPIMAGE_TOOLS_PATH is unset: electron-builder would download the stock AppImage runtime. ' +
        'Build the toolset (nix build .#appimage-toolset) and point APPIMAGE_TOOLS_PATH at it, ' +
        'as the build-electron-linux-* recipes do.',
    );
  }
  if (!path.isAbsolute(dir)) {
    throw new Error(`APPIMAGE_TOOLS_PATH must be an absolute path: ${dir}`);
  }
  const archName = ARCH_NAMES[arch];
  if (archName === undefined) {
    throw new Error(`no AppImage runtime for architecture ${arch} in our toolset`);
  }
  const manifestPath = path.join(dir, MANIFEST);
  let manifest;
  try {
    manifest = JSON.parse(fs.readFileSync(manifestPath, 'utf8'));
  } catch (error) {
    throw new Error(
      `APPIMAGE_TOOLS_PATH is not our toolset: cannot read ${manifestPath}: ${error.message}`,
    );
  }
  if (manifest.schema !== MANIFEST_SCHEMA) {
    throw new Error(
      `${manifestPath}: schema ${JSON.stringify(manifest.schema)}, expected ${MANIFEST_SCHEMA}`,
    );
  }
  const expected =
    manifest.runtimes && manifest.runtimes[archName] && manifest.runtimes[archName].sha256;
  if (typeof expected !== 'string') {
    throw new Error(`${manifestPath} names no runtime for ${archName}`);
  }
  const runtime = path.join(dir, 'runtimes', `runtime-${archName}`);
  let actual;
  try {
    actual = crypto.createHash('sha256').update(fs.readFileSync(runtime)).digest('hex');
  } catch (error) {
    throw new Error(`cannot read the toolset's runtime ${runtime}: ${error.message}`);
  }
  if (actual !== expected) {
    throw new Error(
      `${runtime} (sha256 ${actual}) does not match the toolset manifest (sha256 ${expected})`,
    );
  }
  return { runtime, sha256: actual };
}

module.exports = { checkAppImageToolset, TOOLSET_VERSION };
