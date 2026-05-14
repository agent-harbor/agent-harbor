/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { readdirSync, statSync } from 'node:fs';
import { relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { defineConfig } from 'vite';
import solid from 'vite-plugin-solid';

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
      if (item === '__tests__') {
        continue;
      }

      Object.assign(entries, collectSourceEntries(absolutePath));
      continue;
    }

    if (!/\.(?:ts|tsx)$/.test(item) || /\.test\.(?:ts|tsx)$/.test(item)) {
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
  plugins: [solid({ ssr: true })],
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
