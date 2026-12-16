/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type { StorybookConfig } from 'storybook-solidjs-vite';
import { dirname, extname, resolve } from 'path';
import { existsSync, readFileSync } from 'fs';
import { fileURLToPath } from 'url';
import type { UserConfig } from 'vite';
import solidSvg from 'vite-plugin-solid-svg';

import { ahRecordingPlugin } from '../vite/ah-recording-plugin';
import { ahTuiCapturePlugin } from '../vite/ah-tui-capture-plugin';
import { ahL10nPlugin } from '../../shared/src/l10n/tooling/plugin';
import {
  FEEDBACK_KIT_STATIC_ROOT,
  feedbackKitStaticPath,
} from '../src/stories/fixtures/feedback-templates';

const __dirname = dirname(fileURLToPath(import.meta.url));

function getAbsolutePath(value: string): any {
  return dirname(fileURLToPath(import.meta.resolve(`${value}/package.json`)));
}

/** The feedback kit (assets/feedback-kit/), the one copy the REST server serves too. */
const FEEDBACK_KIT_DIR = resolve(__dirname, '../../../assets/feedback-kit');
const CONTENT_TYPES: Record<string, string> = {
  '.css': 'text/css; charset=utf-8',
  '.js': 'application/javascript; charset=utf-8',
  '.md': 'text/markdown; charset=utf-8',
  '.html': 'text/html; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.png': 'image/png',
  '.webm': 'video/webm',
  '.json': 'application/json',
};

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
    // imports like `~/lib/api` which map to `./src/*` in the project.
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
      // Resolve `@agent-harbor/rest-client` and `@agent-harbor/sse-client` from
      // SOURCE, mirroring `source-aliases.ts` and `vitest.config.ts`, so
      // Storybook never hits a stale `dist/` missing newer exports such as
      // `TASK_EXECUTOR_LABEL`.
      {
        find: /^@agent-harbor\/rest-client$/,
        replacement: resolve(__dirname, '../../../js-libs/rest-client/src/index.ts'),
      },
      {
        find: /^@agent-harbor\/sse-client$/,
        replacement: resolve(__dirname, '../../../js-libs/sse-client/src/index.ts'),
      },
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
    // The l10n plugin, as in app.config.ts: stories render t`…`, tn and msg.
    config.plugins.push(ahL10nPlugin({ root: resolve(__dirname, '../../..') }));
    config.plugins.push(solidSvg({ defaultAsComponent: false }));
    // `ah-recording:<scenario>`: the recorded sessions the stand-ins replay,
    // recorded once and cached under target/webui-recordings/ (WTA-AREQ13),
    // the same plugin as Vitest's.
    config.plugins.push(ahRecordingPlugin());
    // `ah-tui-capture:<scenario>/<theme>/<script>`: the TUI's own views, the
    // real viewer replaying a recording under a key script (WTA-AREQ15).
    config.plugins.push(ahTuiCapturePlugin());
    return config;
  },
  // The feedback kit at the REST server's own paths: `/api/v1/feedback-kit.css`,
  // `/api/v1/feedback-client.js`, `/api/v1/feedback-kit.md`, and each stand-in
  // request's content directory (`/api/v1/tasks/{t}/feedback/{id}/content/…`,
  // its template; a directory serves its `index.html`), from the static copy
  // of assets/feedback-kit/ below (stories/fixtures/feedback-templates.ts).
  experimental_devServer: app =>
    app.use((req, res, next) => {
      const path = (req.url ?? '').split('?')[0] ?? '';
      const file = feedbackKitStaticPath(path);
      if (!file) return next();
      // Served here: the static mounts below match the path the request came with.
      const onDisk = resolve(FEEDBACK_KIT_DIR, file.slice(`${FEEDBACK_KIT_STATIC_ROOT}/`.length));
      if (!onDisk.startsWith(`${FEEDBACK_KIT_DIR}/`) || !existsSync(onDisk)) return next();
      res.setHeader('Content-Type', CONTENT_TYPES[extname(onDisk)] ?? 'application/octet-stream');
      res.setHeader('X-Content-Type-Options', 'nosniff');
      res.end(readFileSync(onDisk));
    }),
  staticDirs: [
    '../public',
    // The feedback kit (specs/Agent-Feedback.md § The feedback kit): its
    // stylesheet, helper, reference and templates, the one copy the REST
    // server serves too. The stand-in requests' content directories are its
    // templates, so the agent's pages load in the sandboxed iframe and their
    // attachments resolve by relative path.
    { from: '../../../assets/feedback-kit', to: '/feedback-kit' },
  ],
};

export default config;
