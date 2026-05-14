/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { defineConfig } from 'vitest/config';
import solid from 'vite-plugin-solid';
import devtools from 'solid-devtools/vite';
import solidSvg from 'vite-plugin-solid-svg';
import { resolve } from 'path';

const sharedSourceRoot = resolve(__dirname, '../shared/src');

export default defineConfig({
  plugins: [
    devtools({
      autoname: true,
    }),
    solid(),
    solidSvg({ defaultAsComponent: false }),
  ],
  test: {
    environment: 'jsdom',
    globals: true,
    setupFiles: ['./src/test/setup.ts'],
  },
  resolve: {
    alias: [
      { find: '~', replacement: resolve(__dirname, './src') },
      { find: '@agent-harbor/platform', replacement: resolve(__dirname, '../../platform') },
      {
        find: '@agent-harbor/rest-client',
        replacement: resolve(__dirname, '../../js-libs/rest-client/src/index.ts'),
      },
      {
        find: '@agent-harbor/sse-client',
        replacement: resolve(__dirname, '../../js-libs/sse-client/src/index.ts'),
      },
      {
        find: /^@agent-harbor\/webui-shared$/,
        replacement: resolve(sharedSourceRoot, 'index.ts'),
      },
      {
        find: /^@agent-harbor\/webui-shared\/(.*)$/,
        replacement: `${sharedSourceRoot}/$1`,
      },
    ],
  },
});
