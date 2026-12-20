/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { defineConfig } from 'vite';
import solid from 'vite-plugin-solid';

const packageRoot = fileURLToPath(new URL('.', import.meta.url));
const sourceRoot = resolve(packageRoot, 'src');

export default defineConfig({
  plugins: [solid()],
  build: {
    emptyOutDir: true,
    outDir: 'dist',
    lib: {
      entry: {
        index: resolve(sourceRoot, 'index.ts'),
        'codec/index': resolve(sourceRoot, 'codec/index.ts'),
        'data/index': resolve(sourceRoot, 'data/index.ts'),
        'engine/index': resolve(sourceRoot, 'engine/index.ts'),
        'layout/index': resolve(sourceRoot, 'layout/index.ts'),
        'playback/index': resolve(sourceRoot, 'playback/index.ts'),
        'render/index': resolve(sourceRoot, 'render/index.ts'),
        'ui/index': resolve(sourceRoot, 'ui/index.ts'),
        'embed/index': resolve(sourceRoot, 'embed/index.ts'),
        'export/index': resolve(sourceRoot, 'export/index.ts'),
        'fixtures/index': resolve(sourceRoot, 'fixtures/index.ts'),
      },
      formats: ['es'],
    },
    minify: false,
    rollupOptions: {
      external: [/^solid-js(?:\/.*)?$/],
      output: {
        chunkFileNames: 'chunks/[name]-[hash].js',
        entryFileNames: '[name].js',
        preserveModules: true,
        preserveModulesRoot: 'src',
      },
    },
    sourcemap: true,
    target: 'es2022',
  },
});
