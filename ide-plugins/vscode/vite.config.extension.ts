/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { builtinModules } from 'node:module';
import { resolve } from 'node:path';

import { defineConfig } from 'vite';

const externalNodeModules = new Set([
  ...builtinModules,
  ...builtinModules.map(name => `node:${name}`),
]);

export default defineConfig({
  build: {
    lib: {
      entry: resolve(__dirname, 'src/extension.ts'),
      formats: ['cjs'],
      fileName: () => 'extension.js',
    },
    outDir: 'dist',
    emptyOutDir: false,
    sourcemap: true,
    target: 'node20',
    rollupOptions: {
      external: id => id === 'vscode' || externalNodeModules.has(id),
      output: {
        entryFileNames: 'extension.js',
      },
    },
  },
});
