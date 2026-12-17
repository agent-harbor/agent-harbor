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
import { fileURLToPath } from 'node:url';
import { createPlatformContractAliases } from './platform-contract-aliases';
import { ahRecordingPlugin } from './vite/ah-recording-plugin';
import { ahTuiCapturePlugin } from './vite/ah-tui-capture-plugin';
import { ahL10nPlugin } from '../shared/src/l10n/tooling/plugin';

const sharedSourceRoot = resolve(__dirname, '../shared/src');

// Platform feature-slot seam (mirrors app.config.ts). Tests import the
// always-present `@agent-harbor/platform-contract`; when the private submodule
// is checked out the contract viewmodel subpaths are aliased to the commercial
// implementations, otherwise they resolve to the contract's open-source stubs.
// This keeps the unit-test run green with the submodule PRESENT and ABSENT.
const platformSubmoduleSrc = resolve(__dirname, '../../platform/src');
const platformSubmodulePresent = existsSync(resolve(platformSubmoduleSrc, 'viewmodel/auth-vm.ts'));
const platformContractAliases = createPlatformContractAliases(platformSubmoduleSrc);

export default defineConfig({
  plugins: [
    // The l10n plugin, as in app.config.ts: t`…`, tn and msg compile in tests too.
    ahL10nPlugin({ root: fileURLToPath(new URL('../..', import.meta.url)) }),
    devtools({
      autoname: true,
    }),
    solid(),
    solidSvg({ defaultAsComponent: false }),
    // `ah-recording:<scenario>`: the recorded sessions the stand-ins replay,
    // recorded once and cached (WTA-AREQ13), the same plugin as Storybook's.
    ahRecordingPlugin(),
    // `ah-tui-capture:…`: the TUI's own views captured from recordings (WTA-AREQ15).
    ahTuiCapturePlugin(),
  ],
  test: {
    environment: 'jsdom',
    globals: true,
    setupFiles: ['./src/test/setup.ts'],
    // Interactive recordings take longer than a worker may wait on an import:
    // record the statically imported scenarios first (ah-recording-global-setup.ts).
    globalSetup: ['./vite/ah-recording-global-setup.ts'],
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
        // EXPERIMENTAL Plugin Framework: the browser-safe mini-LiveView client
        // runtime subpath (mirrors the alias in app.config.ts) so plugin
        // components can be unit-tested without resolving the package barrel.
        find: '@agent-harbor/plugin-host/client-runtime',
        replacement: resolve(__dirname, '../../js-libs/plugin-host/src/client-runtime.ts'),
      },
      {
        find: /^@agent-harbor\/webui-shared$/,
        replacement: resolve(sharedSourceRoot, 'index.ts'),
      },
      {
        find: /^@agent-harbor\/webui-shared\/(.*)$/,
        replacement: `${sharedSourceRoot}/$1`,
      },
      {
        find: /^@agent-harbor\/canvas-replay$/,
        replacement: resolve(__dirname, '../canvas-replay/src/index.ts'),
      },
      {
        find: /^@agent-harbor\/canvas-replay\/(.*)$/,
        replacement: `${resolve(__dirname, '../canvas-replay/src')}/$1`,
      },
    ],
  },
});
