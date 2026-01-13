/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { defineConfig } from 'vite';
import solid from 'vite-plugin-solid';
import tailwindcss from '@tailwindcss/vite';
import solidSvg from 'vite-plugin-solid-svg';
import { livestoreDevtoolsPlugin } from '@livestore/devtools-vite';

export default defineConfig({
  plugins: [
    // LiveStore devtools - must be first to handle /_livestore routes
    livestoreDevtoolsPlugin({ schemaPath: './src/livestore/schema.ts' }),
    solid(),
    tailwindcss(),
    solidSvg({ defaultAsComponent: false }),
  ],
  server: {
    port: 3000,
    // Proxy API calls to a backend server if needed
    proxy: {
      '/api/v1': {
        target: process.env['API_SERVER_URL'] || 'http://localhost:3001',
        changeOrigin: true,
      },
    },
  },
  build: {
    target: 'esnext',
    outDir: 'dist',
  },
  // Vite optimizations for LiveStore dependencies
  optimizeDeps: {
    // Some LiveStore deps need to be pre-bundled
    include: ['@livestore/livestore', '@livestore/adapter-web'],
    // wa-sqlite needs to be excluded from pre-bundling
    exclude: ['@livestore/wa-sqlite'],
  },
});
