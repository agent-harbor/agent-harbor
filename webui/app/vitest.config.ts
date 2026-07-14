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
const platformSubmodulePresent = existsSync(resolve(platformSubmoduleSrc, 'viewmodel/auth-vm.ts'));
const PLATFORM_CONTRACT_VIEWMODELS = [
  'auth-vm',
  'team-vm',
  'billing-vm',
  'subscription-vm',
  'marketplace-vm',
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
  ? [
      // Commercial auth page components (M2) — mirrors app.config.ts.
      {
        find: '@agent-harbor/platform-contract/auth',
        replacement: resolve(platformSubmoduleSrc, 'auth/index.ts'),
      },
      // Commercial onboarding wizard (M3) — mirrors app.config.ts.
      {
        find: '@agent-harbor/platform-contract/onboarding',
        replacement: resolve(platformSubmoduleSrc, 'onboarding/index.ts'),
      },
      // Commercial Team Management page (M5) — mirrors app.config.ts.
      {
        find: '@agent-harbor/platform-contract/team',
        replacement: resolve(platformSubmoduleSrc, 'team/index.ts'),
      },
      // Commercial Subscription & Plan page (M7) — mirrors app.config.ts.
      {
        find: '@agent-harbor/platform-contract/subscription',
        replacement: resolve(platformSubmoduleSrc, 'subscription/index.ts'),
      },
      // Commercial Marketplace feature-slot (PM2) — mirrors app.config.ts.
      {
        find: '@agent-harbor/platform-contract/marketplace',
        replacement: resolve(platformSubmoduleSrc, 'marketplace/index.ts'),
      },
      // Commercial Billing & Invoices page (M8) — mirrors app.config.ts.
      {
        find: '@agent-harbor/platform-contract/billing',
        replacement: resolve(platformSubmoduleSrc, 'billing/index.ts'),
      },
      // Commercial Enhanced Usage Dashboard (M9) — mirrors app.config.ts.
      {
        find: '@agent-harbor/platform-contract/usage',
        replacement: resolve(platformSubmoduleSrc, 'usage/index.ts'),
      },
      // Commercial Managed Executors page (M11) — mirrors app.config.ts.
      {
        find: '@agent-harbor/platform-contract/executors',
        replacement: resolve(platformSubmoduleSrc, 'executors/index.ts'),
      },
      // Commercial Organization Settings page (M13) — mirrors app.config.ts.
      {
        find: '@agent-harbor/platform-contract/settings',
        replacement: resolve(platformSubmoduleSrc, 'settings/index.ts'),
      },
      // Commercial Admin pages (M12).
      {
        find: '@agent-harbor/platform-contract/admin',
        replacement: resolve(platformSubmoduleSrc, 'admin/index.ts'),
      },
      ...PLATFORM_CONTRACT_VIEWMODELS.map(name => ({
        find: `@agent-harbor/platform-contract/viewmodel/${name}`,
        replacement: resolve(platformSubmoduleSrc, `viewmodel/${name}.ts`),
      })),
    ]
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
    // Default include (the app's own *.test.* files) PLUS the commercial
    // platform viewmodel unit tests when the submodule is checked out. The
    // platform/ package has no test runner of its own; its pure viewmodel
    // tests (e.g. the M2 auth state-machine tests `test_signup_form_validation`
    // / `test_signin_form_state`) run here, through the same contract-seam
    // aliases the route shells use. When the submodule is absent the glob
    // matches nothing, so the open dashboard's suite is unaffected.
    include: [
      'src/**/*.{test,spec}.?(c|m)[jt]s?(x)',
      ...(platformSubmodulePresent
        ? ['../../platform/src/**/__tests__/*.{test,spec}.?(c|m)[jt]s?(x)']
        : []),
    ],
  },
  resolve: {
    dedupe: ['solid-js'],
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
