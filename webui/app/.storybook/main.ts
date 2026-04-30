/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type { StorybookConfig } from 'storybook-solidjs-vite';
import { dirname, resolve } from 'path';
import { existsSync } from 'fs';
import { fileURLToPath } from 'url';
import type { UserConfig } from 'vite';
import solidSvg from 'vite-plugin-solid-svg';

const __dirname = dirname(fileURLToPath(import.meta.url));

function getAbsolutePath(value: string): any {
  return dirname(fileURLToPath(import.meta.resolve(`${value}/package.json`)));
}

const config: StorybookConfig = {
  stories: [
    '../src/**/*.mdx',
    '../src/**/*.stories.@(js|jsx|mjs|ts|tsx)',
    // Include platform stories when the submodule is checked out
    ...(existsSync(resolve(__dirname, '../../../platform/src'))
      ? ['../../../platform/src/**/*.stories.@(js|jsx|mjs|ts|tsx)']
      : []),
  ],
  addons: [
    getAbsolutePath('@storybook/addon-docs'),
    getAbsolutePath('@storybook/addon-a11y'),
    getAbsolutePath('@storybook/addon-designs'),
  ],
  framework: getAbsolutePath('storybook-solidjs-vite'),
  async viteFinal(config: UserConfig) {
    // Mirror the tsconfig "paths" aliases so Storybook's Vite build can resolve
    // imports like `~/services/clock` which map to `./src/*` in the project.
    config.resolve = config.resolve || {};
    config.resolve.alias = {
      ...(config.resolve.alias as Record<string, string>),
      '~': resolve(__dirname, '../src'),
      '@agent-harbor/platform': resolve(__dirname, '../../../platform'),
      // Pure SVG-rendering module from the Electron app — no Electron deps,
      // safe to import in a browser/Storybook context.
      '@agent-harbor/tray-activity': resolve(
        __dirname,
        '../../../electron-app/src/main/tray-activity.ts',
      ),
    };

    // Add vite-plugin-solid-svg to handle SVG imports as SolidJS components
    config.plugins = config.plugins || [];
    config.plugins.push(solidSvg({ defaultAsComponent: false }));
    return config;
  },
  staticDirs: ['../public'],
};

export default config;
