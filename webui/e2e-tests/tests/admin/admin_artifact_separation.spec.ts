/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M12 — the FRONTEND half of `admin_plane_is_separate_artifact_and_rejects_tenant_creds`.
 *
 * The backend half (operator-audience rejection of tenant cookies/JWTs +
 * two-person approval) is proven by the Rust integration test
 * `admin_plane_boundary` in
 * platform/crates/ah-platform-api/tests/admin_plane_boundary.rs. This spec proves
 * the build/config half: that the admin plane is a DISTINCT build artifact, not
 * `/admin/*` baked into the tenant WebUI bundle.
 *
 * It asserts structural facts about the separate `webui/admin` artifact:
 *   - it has its OWN vite config + entry (distinct from webui/app/app.config.ts);
 *   - that config carries the `AH_ADMIN_PLANE` define and emits to its own
 *     `webui/admin/dist`;
 *   - the admin app router mounts ONLY admin pages (no tenant routes);
 *   - the tenant WebUI's `/admin/*` route shells are THIN — they render the
 *     commercial pages via the `@agent-harbor/platform-contract/admin` seam and
 *     contain no business logic (so production can build the admin artifact
 *     separately without dragging the tenant bundle along).
 */

import { test, expect } from '@playwright/test';
import fs from 'fs';
import path from 'path';

const REPO_ROOT = path.resolve(__dirname, '../../../..');

function read(rel: string): string {
  return fs.readFileSync(path.join(REPO_ROOT, rel), 'utf8');
}
function exists(rel: string): boolean {
  return fs.existsSync(path.join(REPO_ROOT, rel));
}

test.describe('M12 admin artifact separation (build/config)', () => {
  test('admin artifact has its own distinct entry/config/output', async () => {
    // A separate package + vite config + HTML entry + client entry exist.
    expect(exists('webui/admin/package.json')).toBe(true);
    expect(exists('webui/admin/vite.config.ts')).toBe(true);
    expect(exists('webui/admin/index.html')).toBe(true);
    expect(exists('webui/admin/src/entry-admin.tsx')).toBe(true);
    expect(exists('webui/admin/src/AdminApp.tsx')).toBe(true);

    // It is a distinct workspace package name from the tenant WebUI.
    const adminPkg = JSON.parse(read('webui/admin/package.json'));
    expect(adminPkg.name).toBe('@agent-harbor/webui-admin');
    const appPkg = JSON.parse(read('webui/app/package.json'));
    expect(adminPkg.name).not.toBe(appPkg.name);

    // The vite config sets the AH_ADMIN_PLANE define and a distinct output dir.
    const viteConfig = read('webui/admin/vite.config.ts');
    expect(viteConfig).toContain('AH_ADMIN_PLANE');
    expect(viteConfig).toContain('dist');
  });

  test('admin app mounts ONLY admin pages, never tenant routes', async () => {
    const appSrc = read('webui/admin/src/AdminApp.tsx');
    // Mounts the admin pages …
    expect(appSrc).toContain('CustomersPage');
    expect(appSrc).toContain('RevenuePage');
    expect(appSrc).toContain('FleetPage');
    // … from the contract seam, with the admin (operator) api client …
    expect(appSrc).toContain('@agent-harbor/platform-contract/admin');
    expect(appSrc).toContain('adminApiClient');
    // … and NEVER imports tenant portal routes.
    expect(appSrc).not.toContain('/portal');
    expect(appSrc).not.toContain('UpgradeCTA');
  });

  test('admin api client uses operator bearer + omits the tenant cookie', async () => {
    const client = read('webui/admin/src/adminApiClient.ts');
    // The operator bearer is attached …
    expect(client).toContain('Authorization');
    expect(client).toContain('Bearer');
    // … and the tenant cookie is explicitly NOT sent (credentials omitted), so
    // the tenant session can never ride along to the admin backend.
    expect(client).toContain("credentials: 'omit'");
    expect(client).toContain('ah_operator_token');
  });

  test('tenant /admin route shells are thin seam wrappers (no business logic)', async () => {
    for (const shell of [
      'webui/app/src/routes/admin/customers/index.tsx',
      'webui/app/src/routes/admin/customers/[orgId].tsx',
      'webui/app/src/routes/admin/executors.tsx',
      'webui/app/src/routes/admin/revenue.tsx',
    ]) {
      const src = read(shell);
      // Each renders the commercial page via the contract seam …
      expect(src).toContain('@agent-harbor/platform-contract/admin');
      // … and is genuinely thin: no inlined MOCK data and no console stubs (the
      // previous scaffold's mock arrays / console.log are gone — real data comes
      // from the operator-gated backend through the injected apiClient).
      expect(src).not.toContain('MOCK_');
      expect(src).not.toContain('console.log');
    }
  });
});
