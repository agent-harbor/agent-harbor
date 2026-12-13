/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { readdirSync, statSync } from 'node:fs';
import { relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { defineConfig } from 'vite';
import solid from 'vite-plugin-solid';
import solidSvg from 'vite-plugin-solid-svg';

import { ahL10nPlugin } from './src/l10n/tooling/plugin';

const packageRoot = fileURLToPath(new URL('.', import.meta.url));
const sourceRoot = resolve(packageRoot, 'src');
const buildTarget = process.env['SHARED_BUILD_TARGET'] === 'server' ? 'server' : 'client';
const isServerBuild = buildTarget === 'server';

function collectSourceEntries(directory: string): Record<string, string> {
  const entries: Record<string, string> = {};

  for (const item of readdirSync(directory)) {
    const absolutePath = resolve(directory, item);
    const stat = statSync(absolutePath);

    if (stat.isDirectory()) {
      // Test-only code (tests and their fixtures) is not part of the library.
      if (item === '__tests__' || item === '__fixtures__') {
        continue;
      }
      // The l10n build step (the Vite plugin, PO tooling, key derivation) runs
      // in Node at build time and is imported by Vite configs by path; it is
      // not part of the browser library (specs/Localization.md § WebUI).
      if (item === 'tooling' && relative(sourceRoot, directory) === 'l10n') {
        continue;
      }

      Object.assign(entries, collectSourceEntries(absolutePath));
      continue;
    }

    // Tests and type tests (`*.type-test.ts`, checked by tsc and never run)
    // are not part of the library.
    if (!/\.(?:ts|tsx)$/.test(item) || /\.(?:test|type-test)\.(?:ts|tsx)$/.test(item)) {
      continue;
    }

    const entryName = relative(sourceRoot, absolutePath).replace(/\.(?:ts|tsx)$/, '');
    entries[entryName] = absolutePath;
  }

  return entries;
}

export default defineConfig({
  // The browser bundle is hydrated by SolidStart from the SSR bundle's HTML,
  // so it must be compiled with Solid's hydratable DOM output.
  //
  // `solidSvg` must be present for `components/common/Icon/iconsSources.ts`,
  // which globs the icon set with `query: '?component-solid'`. Without the
  // plugin Vite does not recognise that query and falls back to plain asset
  // handling, so each icon module exports a `data:image/svg+xml,…` STRING
  // instead of a component. `<Dynamic component={...}>` then hands that string
  // to `document.createElement`, which throws "is not a valid name". The plugin
  // reuses the resolved `solid` plugin's transform, so it inherits the
  // `ssr: true` setting above for the server build.
  plugins: [
    // The l10n plugin (specs/Localization.md § WebUI): t`…`, tn and msg compile in
    // this library and its tests. The rewritten calls import the runtime by its
    // source path, not by this package's own name, which a package cannot
    // import from itself; vitest.config.ts merges this list.
    ahL10nPlugin({
      root: fileURLToPath(new URL('../..', import.meta.url)),
      runtimeModule: fileURLToPath(new URL('./src/l10n/index.ts', import.meta.url)),
    }),
    solid({ ssr: true }),
    solidSvg({ defaultAsComponent: false }),
  ],
  build: {
    emptyOutDir: true,
    outDir: `dist/${buildTarget}`,
    ...(isServerBuild
      ? {
          ssr: true,
        }
      : {
          lib: {
            entry: collectSourceEntries(sourceRoot),
            formats: ['es'],
          },
        }),
    minify: false,
    rollupOptions: {
      ...(isServerBuild
        ? {
            input: collectSourceEntries(sourceRoot),
          }
        : {}),
      external: [
        /^@agent-harbor\/rest-client(?:\/.*)?$/,
        /^@agent-harbor\/sse-client(?:\/.*)?$/,
        /^effect(?:\/.*)?$/,
        /^shiki(?:\/.*)?$/,
        /^solid-js(?:\/.*)?$/,
        /^tom-select(?:\/.*)?$/,
      ],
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
