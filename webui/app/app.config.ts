/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { defineConfig } from '@solidjs/start/config';
import tailwindcss from '@tailwindcss/vite';
import { dirname, resolve } from 'node:path';
import { existsSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import solidSvg from 'vite-plugin-solid-svg';
import { checker } from 'vite-plugin-checker';
import { resolveServerApiTarget } from './src/lib/api-target';

const configDir = dirname(fileURLToPath(import.meta.url));
const sharedSourceRoot = resolve(configDir, '../shared/src');

// -----------------------------------------------------------------------------
// Platform feature-slot seam (M0a — Architectural Separation)
//
// The open-source dashboard's thin route shells import the ALWAYS-PRESENT
// contract package `@agent-harbor/platform-contract`, never a bare
// `@agent-harbor/platform/...` specifier. The private `platform/` git submodule
// is optional: open-source users never check it out.
//
// We do NOT rely on `import(...).catch()` for the seam: `.catch()` only handles
// a *runtime* promise rejection, but the bundler (Rollup/Vite) still has to
// *resolve* every static/dynamic specifier at build time when it builds the
// module graph. A bare `@agent-harbor/platform/...` import would therefore fail
// the build whenever the submodule is absent — regardless of any `.catch()`.
//
// Instead we alias the contract's implementation:
//   - submodule PRESENT  → contract subpaths resolve to the commercial
//                          `@agent-harbor/platform` viewmodels.
//   - submodule ABSENT   → no alias is installed; the contract resolves to its
//                          own open-source stub viewmodels (always present in
//                          this open repo). The dashboard builds and runs.
//
// CI builds the full matrix (client + SSR + tests + production packaging) in
// BOTH configurations via `just webui-build-matrix`, so "works without the
// platform package" is a verified build, not an assumption.
// -----------------------------------------------------------------------------
const platformSubmoduleRoot = resolve(configDir, '../../platform');
const platformSubmoduleSrc = resolve(platformSubmoduleRoot, 'src');
// The submodule is considered "present" only when its source tree is actually
// checked out (an empty submodule directory is treated as absent).
const platformSubmodulePresent = existsSync(resolve(platformSubmoduleSrc, 'viewmodel/auth-vm.ts'));

// Viewmodel contract subpaths exposed by `@agent-harbor/platform-contract`.
// When the submodule is present, each is aliased to the matching commercial
// implementation in `platform/src/viewmodel/<name>-vm.ts`.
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
      // Commercial auth page components (M2). The route shells import
      // `@agent-harbor/platform-contract/auth` and inject router + apiClient.
      {
        find: '@agent-harbor/platform-contract/auth',
        replacement: resolve(platformSubmoduleSrc, 'auth/index.ts'),
      },
      // Commercial onboarding wizard (M3). The onboarding route shell imports
      // `@agent-harbor/platform-contract/onboarding` and injects router +
      // apiClient.
      {
        find: '@agent-harbor/platform-contract/onboarding',
        replacement: resolve(platformSubmoduleSrc, 'onboarding/index.ts'),
      },
      // Commercial Team Management page (M5). The team route shell imports
      // `@agent-harbor/platform-contract/team` and injects apiClient + the
      // resolved org context.
      {
        find: '@agent-harbor/platform-contract/team',
        replacement: resolve(platformSubmoduleSrc, 'team/index.ts'),
      },
      // Commercial Subscription & Plan page (M7). The subscription route shell
      // imports `@agent-harbor/platform-contract/subscription` and injects
      // apiClient + the resolved org context + the Stripe loader.
      {
        find: '@agent-harbor/platform-contract/subscription',
        replacement: resolve(platformSubmoduleSrc, 'subscription/index.ts'),
      },
      // Commercial Marketplace feature-slot (PM2). The marketplace route shell
      // imports `@agent-harbor/platform-contract/marketplace` and injects
      // apiClient + the resolved org id (no Stripe loader — checkout is a redirect).
      {
        find: '@agent-harbor/platform-contract/marketplace',
        replacement: resolve(platformSubmoduleSrc, 'marketplace/index.ts'),
      },
      // Commercial Billing & Invoices page (M8). The billing route shell imports
      // `@agent-harbor/platform-contract/billing` and injects apiClient + the
      // resolved org context + the Stripe loader.
      {
        find: '@agent-harbor/platform-contract/billing',
        replacement: resolve(platformSubmoduleSrc, 'billing/index.ts'),
      },
      // Commercial Enhanced Usage Dashboard (M9). The usage route shell imports
      // `@agent-harbor/platform-contract/usage` and injects apiClient + the
      // resolved org context.
      {
        find: '@agent-harbor/platform-contract/usage',
        replacement: resolve(platformSubmoduleSrc, 'usage/index.ts'),
      },
      // Commercial Managed Executors page (M11). The executors route shell
      // imports `@agent-harbor/platform-contract/executors` and injects
      // apiClient + the resolved org context.
      {
        find: '@agent-harbor/platform-contract/executors',
        replacement: resolve(platformSubmoduleSrc, 'executors/index.ts'),
      },
      // Commercial Organization Settings page (M13). The settings route shell
      // imports `@agent-harbor/platform-contract/settings` and injects apiClient
      // + the resolved org id; the deletion saga + danger zone live here.
      {
        find: '@agent-harbor/platform-contract/settings',
        replacement: resolve(platformSubmoduleSrc, 'settings/index.ts'),
      },
      // Commercial Admin pages (M12). The thin `/admin/*` route shells import
      // `@agent-harbor/platform-contract/admin` and inject the admin apiClient
      // slice + the resolved org id. In production these pages also back the
      // SEPARATE admin build artifact (see scripts/webui-admin-build.sh).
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

// Suppress specific SolidJS Start warnings in quiet mode
if (process.env['QUIET_MODE'] === 'true') {
  const originalWarn = console.warn;
  console.warn = function (...args: any[]) {
    // Suppress the "No route matched for preloading js assets" warning
    if (
      args.length === 1 &&
      typeof args[0] === 'string' &&
      args[0].includes('No route matched for preloading js assets')
    ) {
      return; // Suppress this specific warning
    }
    originalWarn.apply(console, args);
  };
}

// API server configuration
// In production: access point daemon (ah agent access-point) runs as subprocess/sidecar
// In development: mock server simulates the API unless SSR_SERVER_URL points at a live daemon
const API_TARGET = resolveServerApiTarget();

// Build mode: 'server' (SSR) or 'client' (CSR static build for Electron)
const BUILD_MODE = process.env['WEBUI_BUILD_MODE'] || 'server';
const isStaticBuild = BUILD_MODE === 'client';

export default defineConfig({
  // ssr: !isStaticBuild, // SSR mode for server builds, CSR for static builds
  // ...(isStaticBuild ? {
  //   // For CSR builds, disable prerendering
  //   server: {
  //     preset: "static",
  //     prerender: {
  //       routes: [], // Don't prerender any routes for CSR
  //     },
  //   },
  // } : {
  //   // For SSR builds, use Node.js adapter
  //   server: {
  //     preset: "node",
  //     // Proxy-based architecture: SSR server acts as single entry point
  //     // All /api/v1/* requests are forwarded to the access point daemon
  //     // This enables SSR server to implement user access policies in the future
  //   },
  // }),
  server: {
    preset: 'cloudflare-pages',

    rollupConfig: {
      external: ['node:async_hooks'],
    },
  },
  vite: {
    // Define environment variables available at build time
    define: {
      'import.meta.env.VITE_STATIC_BUILD': JSON.stringify(isStaticBuild ? 'true' : 'false'),
      'import.meta.env.VITE_AH_PLATFORM': JSON.stringify(process.env['AH_PLATFORM'] || 'false'),
    },
    // Pre-bundle Stripe.js at dev-server start (M7 subscription UI). Without
    // this, the dev server lazily optimises `@stripe/stripe-js` on first import
    // and triggers a full-page reload, which can interrupt an in-flight e2e test
    // on a cold `.vinxi` cache. Pre-including it makes the first navigation
    // deterministic.
    optimizeDeps: {
      include: ['@stripe/stripe-js'],
    },
    resolve: {
      // Shared WebUI source is aliased into this app during dev/build. Dedupe
      // Solid so components imported from `webui/shared` register effects with
      // the same runtime owner as the SolidStart route that renders them.
      dedupe: ['solid-js'],
      alias: [
        // Platform feature-slot seam: when the private submodule is present,
        // the contract's viewmodel subpaths resolve to the commercial
        // implementations; when absent, these aliases are empty and the
        // contract resolves to its own open-source stubs (see the
        // `platformContractAliases` definition above). Place the more specific
        // contract subpath aliases first so they win over the bare
        // `@agent-harbor/platform-contract` package resolution.
        ...platformContractAliases,
        {
          find: '@agent-harbor/rest-client',
          replacement: resolve(configDir, '../../js-libs/rest-client/src/index.ts'),
        },
        {
          find: '@agent-harbor/sse-client',
          replacement: resolve(configDir, '../../js-libs/sse-client/src/index.ts'),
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
    plugins: [
      tailwindcss(),
      solidSvg({ defaultAsComponent: false }),
      // Disable checker for CSR builds (faster builds, linting happens separately)
      ...(isStaticBuild
        ? []
        : [
            checker({
              typescript: true,
              eslint: {
                lintCommand:
                  'eslint src --ext .ts,.tsx --ignore-pattern "**/*.test.*" --ignore-pattern "**/*.spec.*" --ignore-pattern "**/__tests__/**" --ignore-pattern "src/test/**"',
              },
            }) as any,
          ]),
    ],
    server: {
      watch: {
        ignored: ['**/.vinxi/**', '**/node_modules/.vinxi/**'],
      },
      proxy: {
        '/api/v1': {
          target: API_TARGET,
          changeOrigin: true,
          // Preserve the /api/v1 prefix when forwarding
          rewrite: (path: string) => path,
          // WebSocket support for SSE
          ws: true,
          configure: (proxy: any, _options: any) => {
            proxy.on('error', (err: any, _req: any, _res: any) => {
              console.error('[Proxy Error]', err);
            });
            proxy.on('proxyReq', (proxyReq: any, req: any, _res: any) => {
              const isQuietMode =
                process.env['QUIET_MODE'] === 'true' || process.env['NODE_ENV'] === 'test';
              if (!isQuietMode) {
                console.log(`[Proxy] ${req.method} ${req.url} → ${API_TARGET}${req.url}`);
              }
            });
          },
        },
      },
    },
  },
});
