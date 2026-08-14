/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * ah-lib holds the loop bodies, so it needs its own tests. It deliberately has
 * no `package.json`: the whole tree is embedded into the `ah` binary by
 * rust-embed, and a `node_modules/` here would be embedded with it. Vitest and
 * every dependency resolve from the repo root instead.
 */

import { defineConfig } from 'vitest/config';

export default defineConfig({
  test: {
    include: ['tests/**/*.test.ts'],
    globals: false,
    environment: 'node',
    testTimeout: 20000,
  },
});
