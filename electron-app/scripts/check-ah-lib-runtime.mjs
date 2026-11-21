#!/usr/bin/env node
/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Refuse an Electron build without ah-lib's compiled workflows and the Node.js packages they
 * load.
 *
 * Every bundle ships `ah-lib/` and, beside it, `ah-lib/node_modules` from
 * `target/ah-lib-runtime/node_modules` (electron-builder.yml). electron-builder skips a missing
 * `extraResources` source without a word, and `ah-lib/dist/` is a build output, not a tracked
 * file. So a recipe that did not run `just stage-ah-lib-runtime` would ship an app whose
 * `ah exec <workflow>` cannot start. This runs in electron-builder's `beforePack` hook, which
 * every packaging recipe passes through.
 *
 * Usage: check-ah-lib-runtime.mjs [<repository root>]
 */

import { readFileSync, statSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import process, { argv } from 'node:process';
import { fileURLToPath } from 'node:url';

function isFile(path) {
  try {
    return statSync(path).isFile();
  } catch {
    return false;
  }
}

function problems(root) {
  const found = [];
  if (!isFile(join(root, 'ah-lib/dist/workflows/implement.js'))) {
    found.push('ah-lib/dist/workflows/implement.js (ah-lib is not compiled)');
  }
  // scripts/stage-ah-lib-runtime.py writes the manifest last, after every package.
  const staged = join(root, 'target/ah-lib-runtime');
  let packages = [];
  try {
    packages = JSON.parse(readFileSync(join(staged, 'manifest.json'), 'utf8')).packages ?? [];
  } catch {
    found.push('target/ah-lib-runtime/manifest.json (the runtime packages are not staged)');
  }
  for (const name of packages) {
    if (!isFile(join(staged, 'node_modules', name, 'package.json'))) {
      found.push(`target/ah-lib-runtime/node_modules/${name}/package.json`);
    }
  }
  return found;
}

const root = resolve(argv[2] ?? join(dirname(fileURLToPath(import.meta.url)), '../..'));
const missing = problems(root);
if (missing.length === 0) {
  console.log('[check-ah-lib-runtime] ah-lib/dist and its runtime packages are present');
} else {
  console.error(`Electron build is missing ah-lib's run-time files under ${root}:`);
  missing.forEach(entry => console.error(`  ${entry}`));
  console.error('Run `just stage-ah-lib-runtime` (it compiles ah-lib first).');
  // exitCode, not exit(): writes to a pipe are asynchronous on Windows, where calling exit()
  // can lose the report. https://nodejs.org/api/process.html#a-note-on-process-io
  process.exitCode = 1;
}
