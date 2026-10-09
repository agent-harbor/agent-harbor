/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import solid from 'vite-plugin-solid';
import { defineConfig } from 'vitest/config';

export default defineConfig({
  // Solid compiled for the server, so webview components render to HTML in
  // the node environment (`renderToString`) without an editor or a browser.
  // `ssr: true` also keeps the plugin from switching the environment to
  // jsdom, which the extension-host tests must not run under.
  plugins: [solid({ ssr: true })],
  test: {
    environment: 'node',
    include: ['src/**/*.test.ts'],
    restoreMocks: true,
  },
});
