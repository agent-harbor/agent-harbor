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

import { ahRecordingPlugin } from '../vite/ah-recording-plugin';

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
  // Host names Storybook answers besides localhost, comma-separated
  // (`AH_STORYBOOK_ALLOWED_HOSTS=arch.home.arpa`): for serving it to another
  // machine through a forwarder, which keeps the browser's Host header.
  ...(process.env['AH_STORYBOOK_ALLOWED_HOSTS']
    ? {
        core: {
          allowedHosts: process.env['AH_STORYBOOK_ALLOWED_HOSTS']
            .split(',')
            .map(h => h.trim())
            .filter(Boolean),
        },
      }
    : {}),
  async viteFinal(config: UserConfig) {
    // Mirror the tsconfig "paths" aliases so Storybook's Vite build can resolve
    // imports like `~/services/clock` which map to `./src/*` in the project.
    config.resolve = config.resolve || {};
    const platformSubmoduleSrc = resolve(__dirname, '../../../platform/src');
    const platformSubmodulePresent = existsSync(
      resolve(platformSubmoduleSrc, 'viewmodel/auth-vm.ts'),
    );
    // Platform feature-slot seam (mirrors app.config.ts / vitest.config.ts).
    // When the private submodule is present, the contract viewmodel subpaths are
    // aliased to the commercial implementations; otherwise the contract package
    // resolves to its open-source stubs. Storybook only renders platform
    // *stories* when the submodule is present (see the `stories` glob above), so
    // these aliases never dangle.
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
    ];
    const platformContractAliases: Record<string, string> = platformSubmodulePresent
      ? {
          // Commercial auth page components (M2) — mirrors app.config.ts.
          '@agent-harbor/platform-contract/auth': resolve(platformSubmoduleSrc, 'auth/index.ts'),
          // Commercial onboarding wizard (M3) — mirrors app.config.ts.
          '@agent-harbor/platform-contract/onboarding': resolve(
            platformSubmoduleSrc,
            'onboarding/index.ts',
          ),
          // Commercial Team Management page (M5) — mirrors app.config.ts.
          '@agent-harbor/platform-contract/team': resolve(platformSubmoduleSrc, 'team/index.ts'),
          // Commercial Subscription & Plan page (M7) — mirrors app.config.ts.
          '@agent-harbor/platform-contract/subscription': resolve(
            platformSubmoduleSrc,
            'subscription/index.ts',
          ),
          // Commercial Billing & Invoices page (M8) — mirrors app.config.ts.
          '@agent-harbor/platform-contract/billing': resolve(
            platformSubmoduleSrc,
            'billing/index.ts',
          ),
          // Commercial Enhanced Usage Dashboard (M9) — mirrors app.config.ts.
          '@agent-harbor/platform-contract/usage': resolve(platformSubmoduleSrc, 'usage/index.ts'),
          ...Object.fromEntries(
            PLATFORM_CONTRACT_VIEWMODELS.map(name => [
              `@agent-harbor/platform-contract/viewmodel/${name}`,
              resolve(platformSubmoduleSrc, `viewmodel/${name}.ts`),
            ]),
          ),
        }
      : {};
    const prefixAliases: Record<string, string> = {
      '~': resolve(__dirname, '../src'),
      ...platformContractAliases,
      // The bare `@agent-harbor/platform` alias is installed only when the
      // submodule is present (platform stories import its page components).
      ...(platformSubmodulePresent
        ? { '@agent-harbor/platform': resolve(__dirname, '../../../platform') }
        : {}),
      // Pure SVG-rendering module from the Electron app — no Electron deps,
      // safe to import in a browser/Storybook context.
      '@agent-harbor/tray-activity': resolve(
        __dirname,
        '../../../electron-app/src/main/tray-activity.ts',
      ),
      // EXPERIMENTAL Plugin Framework: the browser-safe mini-LiveView client
      // runtime (mirrors app.config.ts / vitest.config.ts), so plugin panel
      // stories mount frames exactly as LivePluginPanels does.
      '@agent-harbor/plugin-host/client-runtime': resolve(
        __dirname,
        '../../../js-libs/plugin-host/src/client-runtime.ts',
      ),
    };

    // Vite accepts either object or array alias form; normalise to the array
    // form so the `webui-shared` entries below can use regex `find` patterns.
    const inheritedAlias = config.resolve.alias;
    const inheritedEntries = Array.isArray(inheritedAlias)
      ? inheritedAlias
      : Object.entries((inheritedAlias as Record<string, string>) ?? {}).map(
          ([find, replacement]) => ({ find, replacement }),
        );

    const sharedSourceRoot = resolve(__dirname, '../../shared/src');

    config.resolve.alias = [
      ...inheritedEntries,
      ...Object.entries(prefixAliases).map(([find, replacement]) => ({ find, replacement })),
      // Resolve the shared WebUI package from SOURCE, exactly as app.config.ts
      // and vitest.config.ts do. Its published `dist/` is built by
      // webui/shared/vite.config.ts, which has no `vite-plugin-solid-svg`, so
      // the `?component-solid` icon imports there degrade into data-URI
      // strings. Rendering one of those through `<Dynamic component={...}>`
      // makes Solid call `document.createElement('data:image/svg+xml,…')`,
      // which throws "is not a valid name". Building from source runs the
      // icons through the solidSvg plugin registered below instead.
      {
        find: /^@agent-harbor\/webui-shared$/,
        replacement: resolve(sharedSourceRoot, 'index.ts'),
      },
      {
        find: /^@agent-harbor\/webui-shared\/(.*)$/,
        replacement: `${sharedSourceRoot}/$1`,
      },
    ];

    // Add vite-plugin-solid-svg to handle SVG imports as SolidJS components
    config.plugins = config.plugins || [];
    config.plugins.push(solidSvg({ defaultAsComponent: false }));
    // `ah-recording:<scenario>`: the recorded sessions the stand-ins replay,
    // recorded once and cached under target/webui-recordings/ (WTA-AREQ13),
    // the same plugin as Vitest's.
    config.plugins.push(ahRecordingPlugin());
    return config;
  },
  // A content directory's URL serves its `index.html`, as the REST route does
  // (`…/feedback/{id}/content/`); the static server below lists no index.
  experimental_devServer: app =>
    app.use((req, _res, next) => {
      const [path, query] = (req.url ?? '').split('?');
      if (path?.startsWith('/feedback-content/') && path.endsWith('/')) {
        req.url = `${path}index.html${query === undefined ? '' : `?${query}`}`;
      }
      next();
    }),
  staticDirs: [
    '../public',
    // The stand-in feedback requests' content directories (specs/Agent-Feedback.md
    // § Content directory), served as files the way the REST route serves
    // `.../feedback/{id}/content/{path}`: the agent's pages load in the
    // sandboxed iframe and their attachments resolve by relative path.
    { from: '../src/stories/fixtures/feedback-content', to: '/feedback-content' },
  ],
};

export default config;
