/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Vite configuration for onboarding wizard renderer
 *
 * This builds the SolidJS onboarding wizard as a separate entry point. The
 * wizard is drawn on the WebUI's design tokens and renders the WebUI's theme
 * step (`wizard.css` imports webui/app/src/app.css), so Tailwind runs here as
 * it does for the WebUI, and Solid is deduped so the WebUI components share the
 * wizard's runtime.
 */

import { createRequire } from 'module';
import { pathToFileURL } from 'url';
import { defineConfig, type PluginOption } from 'vite';
import solid from 'vite-plugin-solid';
import path from 'path';

// Tailwind is the WebUI's (webui/app declares it): the wizard compiles the
// WebUI's own stylesheet, so it uses the WebUI's Tailwind, resolved from the
// WebUI's workspace, rather than a second declaration whose lockfile change
// would need a repin of the Nix WebUI dependency pins (`just repin-webui-deps`).
const webuiRequire = createRequire(path.resolve(__dirname, '../webui/app/package.json'));
const { default: tailwindcss } = (await import(
  pathToFileURL(webuiRequire.resolve('@tailwindcss/vite')).href
)) as { default: () => PluginOption };

export default defineConfig({
  plugins: [tailwindcss(), solid()],
  resolve: { dedupe: ['solid-js'] },
  root: 'src/renderer/onboarding',
  base: './', // Use relative paths for file:// URL loading
  build: {
    outDir: path.resolve(__dirname, 'dist-electron/renderer/onboarding'),
    rollupOptions: {
      input: {
        index: path.resolve(__dirname, 'src/renderer/onboarding/index.html'),
      },
    },
    emptyOutDir: true,
  },
});
