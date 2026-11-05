#!/usr/bin/env node
/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Refuse an Electron build that is missing a file the main process loads at run time.
 *
 * The windows name these files by path (`join(__dirname, 'renderer/...')`), and nothing at
 * build or package time connects those paths to the Vite configs that produce them. A missing
 * preload or renderer therefore ships silently and shows up only when a user opens the window.
 * This runs at the end of `yarn build:electron` and again in electron-builder's `beforePack`
 * hook, the one point every packaging recipe passes through, whichever build step it ran.
 *
 * Usage: check-build-outputs.mjs [<dist-electron directory>]
 *        check-build-outputs.mjs --list
 */

import { statSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import process, { argv } from 'node:process';
import { fileURLToPath } from 'node:url';

// Every run-time output, relative to `dist-electron/`. `tests/electron_build_outputs_test.py`
// compares this list with the paths the main process really loads, so a new window cannot be
// left out of it.
const EXPECTED_OUTPUTS = [
  'index.js',
  'renderer/preload.mjs',
  'renderer/health-preload.mjs',
  'renderer/onboarding/index.html',
  'renderer/health/index.html',
];

function isNonEmptyFile(path) {
  try {
    const stats = statSync(path);
    return stats.isFile() && stats.size > 0;
  } catch {
    return false;
  }
}

function checkOutputs(distDir) {
  const missing = EXPECTED_OUTPUTS.filter(output => !isNonEmptyFile(join(distDir, output)));
  if (missing.length === 0) {
    console.log(`[check-build-outputs] ${EXPECTED_OUTPUTS.length} run-time outputs present`);
    return true;
  }
  // Name every missing output, so one failed run reports them all.
  console.error(`Electron build is missing run-time outputs under ${distDir}:`);
  missing.forEach(output => console.error(`  ${output}`));
  console.error('Run `yarn build:electron` in electron-app/ and fix the step that failed.');
  return false;
}

if (argv[2] === '--list') {
  console.log(JSON.stringify(EXPECTED_OUTPUTS));
} else {
  const distDir = resolve(
    argv[2] ?? join(dirname(fileURLToPath(import.meta.url)), '../dist-electron'),
  );
  // exitCode, not exit(): writes to a pipe are asynchronous on Windows, where calling exit()
  // can lose the report. https://nodejs.org/api/process.html#a-note-on-process-io
  if (!checkOutputs(distDir)) {
    process.exitCode = 1;
  }
}
