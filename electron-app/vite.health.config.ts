/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Vite configuration for the Health window's renderer (M9). Built like the onboarding
 * wizard (`vite.onboarding.config.ts`): a separate entry point with relative paths,
 * loaded from file://.
 */

import { defineConfig } from 'vite';
import solid from 'vite-plugin-solid';
import path from 'path';

export default defineConfig({
  plugins: [solid()],
  // One Solid: the WebUI's shared motion module (lib/motion) holds Solid signals.
  resolve: { dedupe: ['solid-js'] },
  root: 'src/renderer/health',
  base: './',
  build: {
    outDir: path.resolve(__dirname, 'dist-electron/renderer/health'),
    rollupOptions: {
      input: {
        index: path.resolve(__dirname, 'src/renderer/health/index.html'),
      },
    },
    emptyOutDir: true,
  },
});
