/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { defineConfig } from '@solidjs/start/config';
import tailwindcss from '@tailwindcss/vite';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import solidSvg from 'vite-plugin-solid-svg';
import { checker } from 'vite-plugin-checker';
import { resolveServerApiTarget } from './src/lib/api-target';
import { createPlatformContractAliases } from './platform-contract-aliases';
import { ahL10nPlugin } from '../shared/src/l10n/tooling/plugin';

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
// Resolve each commercial implementation independently. A published platform
// revision can lag a newly added product shell; missing feature files must keep
// using the always-present contract fallback instead of creating a dangling
// Vite alias.
const platformContractAliases = createPlatformContractAliases(platformSubmoduleSrc);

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

// -----------------------------------------------------------------------------
// Admin dashboard + tenant portal backend (platform/crates/ah-admin-api)
//
// `/admin/*` and `/portal/*` are BOTH page-route prefixes in this app and API
// prefixes on the admin backend — `/admin/tenants/:id/api-keys` is a SolidStart
// route AND an admin REST endpoint, and the same is true of `/portal/api-keys`.
// The dev server therefore cannot route by path alone; it routes by request
// kind: a document navigation is served by SolidStart, anything else (fetch /
// XHR from the admin + portal API clients) is proxied to the backend.
//
// The proxy is only installed when ADMIN_API_SERVER_URL is set, so a plain
// `yarn dev` without an admin backend behaves exactly as before instead of
// forwarding to a dead port.
// -----------------------------------------------------------------------------
const ADMIN_API_TARGET = process.env['ADMIN_API_SERVER_URL']?.trim() || '';
// Credentials the dev proxy attaches on the caller's behalf. The admin and
// portal API clients in the browser hold no credential of their own (session
// handling is a separate concern), so in this configuration the dev server acts
// as the credential-holding backend-for-frontend, exactly as a deployed
// dashboard's server would. Admin and portal credentials are deliberately
// distinct: the backend rejects each on the other's surface.
const ADMIN_API_BEARER_TOKEN = process.env['ADMIN_API_BEARER_TOKEN']?.trim() || '';
const PORTAL_API_SERVER_TOKEN = process.env['PORTAL_API_SERVER_TOKEN']?.trim() || '';

/**
 * Decide whether a dev-server request for /admin/* or /portal/* is a browser
 * navigation (serve the SolidStart page) or an API call (proxy it).
 *
 * Returning a string from a Vite proxy `bypass` hands the request back to the
 * dev server unproxied; returning undefined lets it be proxied.
 */
function bypassDocumentRequests(req: any): string | undefined {
  const dest = req.headers?.['sec-fetch-dest'];
  if (typeof dest === 'string') {
    return dest === 'document' || dest === 'iframe' ? req.url : undefined;
  }
  // Clients that do not send Sec-Fetch-Metadata (curl, older browsers): fall
  // back to content negotiation. `fetch()` defaults to `Accept: */*`, while a
  // navigation asks for text/html first.
  const accept = String(req.headers?.['accept'] ?? '');
  return accept.includes('text/html') ? req.url : undefined;
}

function adminApiProxy(bearerToken: string) {
  return {
    target: ADMIN_API_TARGET,
    changeOrigin: true,
    rewrite: (path: string) => path,
    bypass: bypassDocumentRequests,
    configure: (proxy: any, _options: any) => {
      proxy.on('error', (err: any, _req: any, _res: any) => {
        console.error('[Admin Proxy Error]', err);
      });
      proxy.on('proxyReq', (proxyReq: any, req: any, _res: any) => {
        if (bearerToken && !req.headers?.['authorization']) {
          proxyReq.setHeader('authorization', `Bearer ${bearerToken}`);
        }
      });
    },
  };
}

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
          // EXPERIMENTAL Plugin Framework (X7a): the framework-agnostic
          // mini-LiveView client runtime. We alias only this browser-safe
          // subpath (it imports nothing from `node:*`) — never the package
          // barrel, whose live host / worker modules pull in `worker_threads`.
          find: '@agent-harbor/plugin-host/client-runtime',
          replacement: resolve(configDir, '../../js-libs/plugin-host/src/client-runtime.ts'),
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
      // The l10n plugin (specs/Localization.md § WebUI, § Message API): rewrites
      // t`…` and tn(…) into keys and serves the compiled catalogs and msg typed IDs.
      ahL10nPlugin({ root: resolve(configDir, '../..') }),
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
        ignored: ['**/.vinxi/**', '**/node_modules/.vinxi/**', '**/.webui-build.lock/**'],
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
        // The public telemetry badge (`GET /badges/users/:handle/telemetry.svg`)
        // is served by the REST server outside `/api/v1`. Settings → Public
        // Badge previews it with a path relative to the WebUI's own origin, as
        // a deployed server (which serves the WebUI and the badge from one
        // origin) answers it, so the dev server forwards it the same way.
        '/badges': {
          target: API_TARGET,
          changeOrigin: true,
          rewrite: (path: string) => path,
          configure: (proxy: any, _options: any) => {
            proxy.on('error', (err: any, _req: any, _res: any) => {
              console.error('[Proxy Error]', err);
            });
          },
        },
        ...(ADMIN_API_TARGET
          ? {
              '/admin': adminApiProxy(ADMIN_API_BEARER_TOKEN),
              '/portal': adminApiProxy(PORTAL_API_SERVER_TOKEN),
            }
          : {}),
      },
    },
  },
});
