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
import electron from 'vite-plugin-electron/simple';
import solid from 'vite-plugin-solid';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';

const require = createRequire(import.meta.url);

/**
 * Resolve Electron executable path using Node's module resolver (PnP-aware)
 * This is more robust than scanning .yarn/unplugged directories.
 */
function resolveElectronCli(): string | undefined {
  // Preferred: exact path to Electron's CLI entry
  try {
    return require.resolve('electron/cli.js');
  } catch {
    // Continue through the PnP-aware resolution fallbacks below.
  }

  // Fallback for Node >= 20: import.meta.resolve returns a file URL
  try {
    const url = import.meta.resolve('electron/cli.js');
    return fileURLToPath(url);
  } catch {
    // Continue to the package's exported executable path.
  }

  // Last resort: the 'electron' package exports the binary path as a string
  try {
    const binPath = require('electron') as unknown as string;
    return binPath;
  } catch {
    // Electron is optional for configuration-only consumers.
  }

  return undefined;
}

const electronPath = resolveElectronCli();

export default defineConfig(({ command }) => ({
  plugins: [
    solid(),
    electron({
      // vite-plugin-electron will spawn this executable
      ...(electronPath ? { electronPath } : {}),
      main: {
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
      preload: {
        // Preload script entry point
        input: {
          preload: 'src/renderer/preload.ts',
          // The Health window's own preload (M9): three calls, no other bridge.
          'health-preload': 'src/renderer/health/preload.ts',
        },
        vite: {
          build: {
            outDir: 'dist-electron/renderer',
            rollupOptions: {
              external: ['electron'],
            },
          },
        },
      },
      // Renderer build for onboarding wizard (M30)
      // Main WebUI is loaded from mock server / ah webui, but wizard needs its own build
      renderer: {
        entry: 'src/renderer/onboarding/index.html',
        vite: {
          build: {
            outDir: 'dist-electron/renderer/onboarding',
            rollupOptions: {
              input: {
                index: 'src/renderer/onboarding/index.html',
              },
            },
          },
        },
      },
    }),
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
