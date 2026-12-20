/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Self-contained zero-backend static site Vite build (`ICSR-AREQ10`).
 * Emits `dist/static/` (`index.html` + bundled JS/CSS with SolidJS bundled in)
 * ready to serve from any plain static HTTP host / CDN (Show HN,
 * `docs.agent-harbor.com`, S3/Cloudflare R2) with HTTP `Range` `.ahrc` loading.
 */

import { renameSync, existsSync } from 'node:fs';
import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { defineConfig, type Plugin } from 'vite';
import solid from 'vite-plugin-solid';

const packageRoot = fileURLToPath(new URL('.', import.meta.url));
const staticOutDir = resolve(packageRoot, 'dist/static');

/** Rename emitted `static.html` to `index.html` for clean static-host `/` serving. */
function renameStaticHtmlToIndex(): Plugin {
  return {
    name: 'ah-rename-static-html-to-index',
    closeBundle() {
      const from = resolve(staticOutDir, 'static.html');
      const to = resolve(staticOutDir, 'index.html');
      if (existsSync(from)) {
        renameSync(from, to);
      }
    },
  };
}

export default defineConfig({
  base: './',
  plugins: [solid(), renameStaticHtmlToIndex()],
  build: {
    outDir: 'dist/static',
    emptyOutDir: true,
    target: 'es2022',
    sourcemap: true,
    minify: 'esbuild',
    rollupOptions: {
      input: resolve(packageRoot, 'static.html'),
      output: {
        inlineDynamicImports: true,
        entryFileNames: 'assets/canvas-replay-[hash].js',
        assetFileNames: 'assets/[name]-[hash][extname]',
      },
    },
  },
});
