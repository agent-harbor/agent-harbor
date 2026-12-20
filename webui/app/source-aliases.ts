/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

// The source resolution every bundle of this app's code uses: the app's own
// Vite configuration (app.config.ts, every Vinxi router) and the service
// worker's notes bundle (sw-notes.config.ts). A bundle that resolves these
// packages through their `exports` instead reads `dist/` directories that no
// build produces (issues/2026-12-14-the-service-workers-notes-bundle-cannot-resolve-the-l10n-runtime-so-every-hermetic-webui-build-fails.org).

import { resolve } from 'node:path';
import type { Alias } from 'vite';
import { createPlatformContractAliases } from './platform-contract-aliases';

/** The aliases for the app whose config file lives in `configDir` (webui/app). */
export function sourceAliases(configDir: string): Alias[] {
  const sharedSourceRoot = resolve(configDir, '../shared/src');
  // Resolve each commercial implementation independently (see the platform
  // feature-slot seam in app.config.ts).
  const platformContractAliases = createPlatformContractAliases(
    resolve(configDir, '../../platform/src'),
  );
  return [
    // Platform feature-slot seam: when the private submodule is present,
    // the contract's viewmodel subpaths resolve to the commercial
    // implementations; when absent, these aliases are empty and the
    // contract resolves to its own open-source stubs (see the platform
    // feature-slot seam in app.config.ts). Place the more specific contract
    // subpath aliases first so they win over the bare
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
    {
      find: /^@agent-harbor\/canvas-replay$/,
      replacement: resolve(configDir, '../canvas-replay/src/index.ts'),
    },
    {
      find: /^@agent-harbor\/canvas-replay\/(.*)$/,
      replacement: `${resolve(configDir, '../canvas-replay/src')}/$1`,
    },
  ];
}
