// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: Apache-2.0
//
// TPWI M29 unit C3 only: the embed SDK on `https://ide.codetracer.test`.
//
// `include` names the one file, so this configuration cannot silently grow a
// second row, and a typo in the name fails with "no test files found" rather
// than passing vacuously. The timeouts are raised because the suite starts an
// HTTPS origin and a browser; `pool: 'forks'` keeps the browser and the server
// in a process of their own.
import { defineConfig } from 'vitest/config';

export default defineConfig({
  test: {
    include: ['tests/t_the_embed_sdk_agrees_with_upstreams_own_manifest_vectors.test.ts'],
    testTimeout: 120_000,
    hookTimeout: 180_000,
    pool: 'forks',
    // One file, one process: the origin binds a port and the browser is shared
    // across the arms, so parallelism here would only duplicate both.
    fileParallelism: false,
  },
});
