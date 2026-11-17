// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// electron-builder beforePack hook: refuse to package a build without the preloads and
// renderers the windows load. Every installer recipe passes through here, including the
// ones that reuse an earlier build, so a recipe that skipped a build step cannot ship a
// window with no renderer.
//
// On Linux it also refuses a build without our AppImage toolset (appimage-toolset.cjs):
// without APPIMAGE_TOOLS_PATH electron-builder would put the stock runtime into the
// AppImage without a word.

const { execFileSync } = module.require('node:child_process');
const path = module.require('node:path');
const { checkAppImageToolset } = module.require('./appimage-toolset.cjs');

exports.default = async function beforePack(context) {
  // A failed check makes execFileSync throw, which fails the electron-builder run. The
  // check prints what is missing on the inherited stderr.
  execFileSync(process.execPath, [path.resolve(__dirname, '../scripts/check-build-outputs.mjs')], {
    stdio: 'inherit',
  });
  if (context.electronPlatformName === 'linux') {
    const toolsets = context.packager.config.toolsets || {};
    const { runtime, sha256 } = checkAppImageToolset({
      env: process.env,
      arch: context.arch,
      appimageToolset: toolsets.appimage,
    });
    console.log(`  AppImage runtime: ${runtime} (sha256 ${sha256})`);
  }
};
