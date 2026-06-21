/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { defineConfig } from 'vitest/config';
import solid from 'vite-plugin-solid';
import devtools from 'solid-devtools/vite';
import solidSvg from 'vite-plugin-solid-svg';
import { resolve } from 'path';
import { existsSync } from 'node:fs';

const sharedSourceRoot = resolve(__dirname, '../shared/src');

// Platform feature-slot seam (mirrors app.config.ts). Tests import the
// always-present `@agent-harbor/platform-contract`; when the private submodule
// is checked out the contract viewmodel subpaths are aliased to the commercial
// implementations, otherwise they resolve to the contract's open-source stubs.
// This keeps the unit-test run green with the submodule PRESENT and ABSENT.
const platformSubmoduleSrc = resolve(__dirname, '../../platform/src');
const platformSubmodulePresent = existsSync(
  resolve(platformSubmoduleSrc, 'viewmodel/auth-vm.ts'),
);
const PLATFORM_CONTRACT_VIEWMODELS = [
  'auth-vm',
  'team-vm',
  'billing-vm',
  'subscription-vm',
  'onboarding-vm',
  'executors-vm',
  'org-settings-vm',
  'usage-vm',
  'admin-customers-vm',
  'admin-revenue-vm',
  'device-verification-vm',
  'security-vm',
] as const;
const platformContractAliases = platformSubmodulePresent
  ? PLATFORM_CONTRACT_VIEWMODELS.map(name => ({
      find: `@agent-harbor/platform-contract/viewmodel/${name}`,
      replacement: resolve(platformSubmoduleSrc, `viewmodel/${name}.ts`),
    }))
  : [];

export default defineConfig({
  plugins: [
    devtools({
      autoname: true,
    }),
    solid(),
    solidSvg({ defaultAsComponent: false }),
  ],
  test: {
    environment: 'jsdom',
    globals: true,
    setupFiles: ['./src/test/setup.ts'],
  },
  resolve: {
    alias: [
      { find: '~', replacement: resolve(__dirname, './src') },
      // Contract subpath aliases first so they win over bare package resolution.
      ...platformContractAliases,
      {
        find: '@agent-harbor/rest-client',
        replacement: resolve(__dirname, '../../js-libs/rest-client/src/index.ts'),
      },
      {
        find: '@agent-harbor/sse-client',
        replacement: resolve(__dirname, '../../js-libs/sse-client/src/index.ts'),
      },
      {
        find: /^@agent-harbor\/webui-shared$/,
        replacement: resolve(sharedSourceRoot, 'index.ts'),
      },
      {
        find: /^@agent-harbor\/webui-shared\/(.*)$/,
        replacement: `${sharedSourceRoot}/$1`,
      },
    ],
  },
});
