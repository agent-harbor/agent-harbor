/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

// The service worker's notes bundle (specs/Phone-PWA.md § The Service Worker):
// the page's own queue module, src/lib/notes/note-queue.ts, as the global
// `AHNotes` the worker (pwa/sw.js) calls. scripts/build-csr.sh builds it after
// the client bundle and prepends it to sw.js.
//
// It is built with the app's source resolution (source-aliases.ts) and the l10n
// plugin, as the app is (specs/Localization.md § Message API): the module's
// messages are `t` tags, which only the plugin compiles, and the shared WebUI
// package resolves to its sources, not to a `dist/` no build produces.

import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { defineConfig } from 'vite';
import { ahL10nPlugin } from '../shared/src/l10n/tooling/plugin';
import { sourceAliases } from './source-aliases';

const configDir = dirname(fileURLToPath(import.meta.url));

export default defineConfig({
  // No public/ copy: this build emits one file into dist/, beside the client.
  publicDir: false,
  resolve: { alias: sourceAliases(configDir) },
  plugins: [ahL10nPlugin({ root: resolve(configDir, '../..') })],
  build: {
    target: 'es2020',
    outDir: resolve(configDir, 'dist'),
    // dist/ already holds the client bundle and its staging tree.
    emptyOutDir: false,
    copyPublicDir: false,
    minify: false,
    sourcemap: false,
    lib: {
      entry: resolve(configDir, 'src/lib/notes/note-queue.ts'),
      formats: ['iife'],
      name: 'AHNotes',
      fileName: () => 'sw-notes.js',
    },
  },
});
