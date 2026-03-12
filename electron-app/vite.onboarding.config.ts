/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Vite configuration for onboarding wizard renderer
 *
 * This builds the SolidJS onboarding wizard as a separate entry point.
 */

import { defineConfig } from 'vite';
import solid from 'vite-plugin-solid';
import path from 'path';

export default defineConfig({
  plugins: [solid()],
  root: 'src/renderer/onboarding',
  base: './', // Use relative paths for file:// URL loading
  build: {
    outDir: path.resolve(__dirname, 'dist-electron/renderer/onboarding'),
    rollupOptions: {
      input: {
        index: path.resolve(__dirname, 'src/renderer/onboarding/index.html'),
      },
    },
    emptyOutDir: true,
  },
});
