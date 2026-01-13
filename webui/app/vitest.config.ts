/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { defineConfig } from 'vitest/config';
import solid from 'vite-plugin-solid';
import devtools from 'solid-devtools/vite';
import solidSvg from 'vite-plugin-solid-svg';
import { resolve } from 'path';

export default defineConfig({
  plugins: [
    // @ts-expect-error -- Vite version mismatch between root and webui/app
    devtools({
      autoname: true,
    }),
    // @ts-expect-error -- Vite version mismatch between root and webui/app
    solid(),
    // @ts-expect-error -- Vite version mismatch between root and webui/app
    solidSvg({ defaultAsComponent: false }),
  ],
  test: {
    environment: 'jsdom',
    globals: true,
    setupFiles: ['./src/test/setup.ts'],
  },
  resolve: {
    alias: {
      '~': resolve(__dirname, './src'),
    },
  },
});
