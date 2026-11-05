/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Vite configuration for Electron app
 *
 * This configuration sets up the Electron plugin for hot-reload development
 * and builds both main and renderer processes.
 */

import { defineConfig } from 'vite';
import electron, { type ElectronOptions } from 'vite-plugin-electron';
import solid from 'vite-plugin-solid';

/**
 * One preload script as its own build.
 *
 * A preload runs in a sandboxed renderer, which can `require` only `electron` and a few
 * built-ins, so it must stay a single self-contained file: Rollup's chunk splitting would
 * emit a shared chunk the sandbox cannot load. `inlineDynamicImports` is what forbids the
 * split, and Rollup rejects it with more than one input. The simple API of
 * vite-plugin-electron takes one preload build, hence the array API and one build each.
 *
 * The output settings are the ones that API applies: a CommonJS body under the `.mjs` name
 * this `type: module` package loads (`join(__dirname, 'renderer/preload.mjs')`). See
 * https://www.electronjs.org/docs/latest/tutorial/esm#preload-scripts
 */
function preloadBuild(name: string, entry: string): ElectronOptions {
  return {
    onstart: args => {
      args.reload();
    },
    vite: {
      build: {
        outDir: 'dist-electron/renderer',
        rollupOptions: {
          input: { [name]: entry },
          external: ['electron'],
          output: {
            format: 'cjs',
            inlineDynamicImports: true,
            entryFileNames: '[name].mjs',
            chunkFileNames: '[name].mjs',
            assetFileNames: '[name].[ext]',
          },
        },
      },
    },
  };
}

export default defineConfig(({ command }) => ({
  plugins: [
    solid(),
    electron([
      {
        // Main process entry point
        entry: 'src/main/index.ts',
        vite: {
          build: {
            outDir: 'dist-electron',
            rollupOptions: {
              // Mark packages as external that should be resolved from node_modules at runtime:
              // - electron: provided by the Electron runtime
              // - @agent-harbor/gui-core: native addon copied to dist-electron/node_modules/
              // - playwright, playwright-core: contain internally bundled dependencies
              //   (e.g., chromium-bidi) that break when re-bundled by vite/rollup
              external: [
                'electron',
                '@agent-harbor/gui-core',
                'chromium-bidi',
                /^chromium-bidi/,
                'playwright',
                'playwright-core',
                /^playwright\//,
              ],
            },
          },
        },
      },
      preloadBuild('preload', 'src/renderer/preload.ts'),
      // The Health window's own preload (M9): three calls, no other bridge.
      preloadBuild('health-preload', 'src/renderer/health/preload.ts'),
    ]),
  ],
  // This config builds the main process and the preloads only. The onboarding and Health
  // renderers have their own configs (vite.onboarding.config.ts, vite.health.config.ts), which
  // `yarn build:electron` runs; scripts/check-build-outputs.mjs refuses a build without them.
  // Only configure build for development/preview, disable for production build
  build:
    command === 'serve'
      ? {
          // Allow normal development builds
        }
      : undefined,
  server: {
    port: 5173,
  },
}));
