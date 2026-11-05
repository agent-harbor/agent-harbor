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
import electronRenderer from 'vite-plugin-electron-renderer';
import solid from 'vite-plugin-solid';

/**
 * One preload build per preload script.
 *
 * A preload runs in a sandboxed renderer (`webPreferences.sandbox` is on by
 * default since Electron 20), which can `require` only `electron` and a few
 * built-ins, so each preload must be a single CommonJS file with no chunks.
 * That needs `inlineDynamicImports: true`, and Rollup refuses that option
 * for a build with more than one input ("multiple inputs are not supported
 * when output.inlineDynamicImports is true"). `vite-plugin-electron/simple`
 * accepts a single preload build, so two inputs (the main window's and the
 * Health window's) failed the whole preload build and left
 * `dist-electron/renderer/preload.mjs` unbuilt (issues/2026-11-05-the-packaged-
 * macos-app-has-no-preload-scripts.org). The output options are the ones
 * `vite-plugin-electron/simple` sets for its preload (CJS in a `.mjs` file,
 * since this package is `type: module`):
 * https://github.com/electron-vite/vite-plugin-electron/blob/v0.28.8/src/simple.ts
 * https://www.electronjs.org/docs/latest/tutorial/esm#preload-scripts
 */
function preloadBuild(name: string, entry: string): ElectronOptions {
  return {
    onstart(args) {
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
      // The main window's preload (also used by the onboarding wizard).
      preloadBuild('preload', 'src/renderer/preload.ts'),
      // The Health window's own preload (M9): three calls, no other bridge.
      preloadBuild('health-preload', 'src/renderer/health/preload.ts'),
    ]),
    // Renderer polyfills, as `vite-plugin-electron/simple`'s `renderer` option
    // installed them. The onboarding wizard and the Health window have their
    // own Vite configs (vite.onboarding.config.ts, vite.health.config.ts);
    // the main WebUI is served by `ah webui`, not built here.
    electronRenderer(),
  ],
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
