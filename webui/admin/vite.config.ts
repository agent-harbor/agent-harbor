/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Vite build config for the SEPARATE admin-plane artifact (M12).
 *
 * This is a DISTINCT build from the tenant WebUI (`webui/app/app.config.ts`):
 * its entry is `webui/admin/index.html` → `src/entry-admin.tsx`, it bundles ONLY
 * the admin pages (no tenant routes), and it emits to `webui/admin/dist`. The
 * `AH_ADMIN_PLANE` define is hard-set to `'true'` so the produced bundle is
 * verifiably the admin artifact. Production builds this with
 * scripts/webui-admin-build.sh, deployed on its own operator origin — the
 * concrete realization of the admin-plane separation boundary.
 */

import { defineConfig } from 'vite';
import solid from 'vite-plugin-solid';
import tailwindcss from '@tailwindcss/vite';
import { dirname, resolve } from 'node:path';
import { existsSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

const configDir = dirname(fileURLToPath(import.meta.url));
const repoRoot = resolve(configDir, '../..');
const platformSubmoduleSrc = resolve(repoRoot, 'platform/src');
const platformPresent = existsSync(resolve(platformSubmoduleSrc, 'admin/index.ts'));

// When the platform submodule is present, the admin pages resolve to the real
// commercial implementations; when absent, the contract package's own
// open-source stub is used (the admin artifact still builds, showing the
// "available on Agent Harbor Cloud" notice — the same present/absent matrix
// guarantee the tenant WebUI has).
const adminAlias = platformPresent
  ? [
      {
        find: '@agent-harbor/platform-contract/admin',
        replacement: resolve(platformSubmoduleSrc, 'admin/index.ts'),
      },
      {
        find: '@agent-harbor/platform-contract/viewmodel/admin-customers-vm',
        replacement: resolve(platformSubmoduleSrc, 'viewmodel/admin-customers-vm.ts'),
      },
      {
        find: '@agent-harbor/platform-contract/viewmodel/admin-revenue-vm',
        replacement: resolve(platformSubmoduleSrc, 'viewmodel/admin-revenue-vm.ts'),
      },
      {
        find: '@agent-harbor/platform-contract/viewmodel/billing-vm',
        replacement: resolve(platformSubmoduleSrc, 'viewmodel/billing-vm.ts'),
      },
    ]
  : [];

// The operator triage routes (specs/Breakage-Ingestion-API.md § WebUI page).
// The deployment's front proxy routes `/operator/v1/breakage/*` on the admin
// origin to the triage process, so the admin client calls one origin with the
// operator bearer and the triage listener needs no CORS. The dev and preview
// servers reproduce that path rule when BREAKAGE_TRIAGE_SERVER_URL names the
// triage process (webui/e2e-tests/start-servers.sh sets it); without it they
// serve no such route, exactly as before. The rule forwards the bearer and
// nothing else is added: cookies are never sent by the admin client
// (`credentials: 'omit'`). `/metrics` is not under the prefix, so it is never
// reachable through this origin.
const BREAKAGE_TRIAGE_TARGET = process.env['BREAKAGE_TRIAGE_SERVER_URL']?.trim() || '';
const triageProxy = BREAKAGE_TRIAGE_TARGET
  ? {
      // A RegExp key (Vite treats a key starting with `^` as one): only the
      // prefix followed by `/` is forwarded, never `/operator/v1/breakage-x`.
      '^/operator/v1/breakage/': {
        target: BREAKAGE_TRIAGE_TARGET,
        changeOrigin: false,
        secure: true,
      },
    }
  : undefined;

export default defineConfig({
  root: configDir,
  ...(triageProxy ? { server: { proxy: triageProxy }, preview: { proxy: triageProxy } } : {}),
  define: {
    'import.meta.env.AH_ADMIN_PLANE': JSON.stringify('true'),
  },
  resolve: {
    alias: [
      ...adminAlias,
      {
        find: '@agent-harbor/rest-client',
        replacement: resolve(repoRoot, 'js-libs/rest-client/src/index.ts'),
      },
    ],
  },
  plugins: [tailwindcss(), solid()],
  build: {
    outDir: resolve(configDir, 'dist'),
    emptyOutDir: true,
  },
});
