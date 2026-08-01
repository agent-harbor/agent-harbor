/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Jest configuration for @storybook/test-runner.
 *
 * The runner globs for `test-runner-jest*` in the Storybook config dir and in
 * the cwd, and uses the first match instead of its bundled default (see
 * `executeJestPlaywright` in @storybook/test-runner). We need one override.
 *
 * The bundled default leaves `roots` unset, so Jest falls back to `[rootDir]`,
 * and `rootDir` is the monorepo root. Jest then walks the ENTIRE repo looking
 * for snapshot files and finds ~1000 Rust `insta` snapshots under
 * `tests/e2e-tests/**\/snapshots/*.snap`. It reports them as obsolete and exits
 * non-zero — so the suite could never exit 0, no matter how green the stories
 * were, which is what kept it out of CI.
 *
 * Scoping `roots` to the two directories that actually contain stories fixes
 * the exit code without narrowing coverage. Keep this list in sync with the
 * `stories` globs in `.storybook/main.ts`.
 */

import { existsSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

import { getJestConfig } from '@storybook/test-runner';

const __dirname = dirname(fileURLToPath(import.meta.url));

const appRoot = resolve(__dirname, 'src');
// The commercial platform submodule is optional; `.storybook/main.ts` only
// includes its stories when the checkout is present, so a dangling root here
// would make Jest fail to resolve a configured path on an open-source clone.
const platformRoot = resolve(__dirname, '../../platform/src');

const roots = [appRoot, ...(existsSync(platformRoot) ? [platformRoot] : [])];

/** @type {import('@jest/types').Config.InitialOptions} */
export default {
  ...getJestConfig(),
  roots,
};
