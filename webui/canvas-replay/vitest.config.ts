/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { fileURLToPath } from 'node:url';
import { defineConfig, mergeConfig } from 'vitest/config';

import viteConfig from './vite.config';

const sourceRoot = fileURLToPath(new URL('./src', import.meta.url));

export default mergeConfig(
  viteConfig,
  defineConfig({
    test: {
      environment: 'node',
      include: ['src/**/*.test.ts', 'src/**/*.test.tsx'],
      alias: [
        { find: /^@agent-harbor\/canvas-replay\/(.*)$/, replacement: `${sourceRoot}/$1` },
        { find: /^@agent-harbor\/canvas-replay$/, replacement: `${sourceRoot}/index.ts` },
      ],
    },
  }),
);
