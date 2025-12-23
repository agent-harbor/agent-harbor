/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type { StorybookConfig } from 'storybook-solidjs-vite';
import { dirname } from 'path';
import { fileURLToPath } from 'url';
import type { UserConfig } from 'vite';
import solidSvg from 'vite-plugin-solid-svg';

function getAbsolutePath(value: string): any {
  return dirname(fileURLToPath(import.meta.resolve(`${value}/package.json`)));
}

const config: StorybookConfig = {
  stories: ['../src/**/*.mdx', '../src/**/*.stories.@(js|jsx|mjs|ts|tsx)'],
  addons: [
    '@storybook/addon-docs',
    '@storybook/addon-a11y',
    '@storybook/addon-storysource',
    '@storybook/addon-designs',
  ],
  framework: getAbsolutePath('storybook-solidjs-vite'),
  async viteFinal(config: UserConfig) {
    // Add vite-plugin-solid-svg to handle SVG imports as SolidJS components
    config.plugins = config.plugins || [];
    config.plugins.push(solidSvg({ defaultAsComponent: false }));
    return config;
  },
  staticDirs: ['../public'],
};

export default config;
