/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The sibling coding-agent harness is not a yarn workspace, so its package
 * name resolves only through the tsconfig `paths` alias; mirror it here so
 * the tests load the shared file APIs and the code executor.
 */

import { fileURLToPath } from 'node:url';
import { defineConfig } from 'vitest/config';

export default defineConfig({
  resolve: {
    alias: {
      '@agent-harbor/coding-agent-harness': fileURLToPath(
        new URL('../coding-agent-harness/src/index.ts', import.meta.url),
      ),
    },
  },
});
