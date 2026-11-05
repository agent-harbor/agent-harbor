// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// electron-builder beforePack hook: refuse to package a build without the preloads and
// renderers the windows load. Every installer recipe passes through here, including the
// ones that reuse an earlier build, so a recipe that skipped a build step cannot ship a
// window with no renderer.

const { execFileSync } = module.require('node:child_process');
const path = module.require('node:path');

exports.default = async function beforePack() {
  // A failed check makes execFileSync throw, which fails the electron-builder run. The
  // check prints what is missing on the inherited stderr.
  execFileSync(process.execPath, [path.resolve(__dirname, '../scripts/check-build-outputs.mjs')], {
    stdio: 'inherit',
  });
};
