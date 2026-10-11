/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Fixture handles for the admin/portal backend (`platform/crates/ah-admin-api`).
 *
 * start-servers.sh boots that backend against a throwaway database, seeds it
 * through the real admin REST API (see seed-admin-api.mjs), and exports the
 * resulting ids. Tenant ids are server-allocated UUIDs — the backend rejects
 * anything else (`TenantId::new` parses the path segment as a UUID) — so specs
 * cannot invent an id like "test-tenant-id" and must read the seeded one here.
 */

/**
 * Read a seeded fixture id, failing loudly when the harness did not export it.
 *
 * A missing value means the spec is running without the admin backend (plain
 * `yarn test` instead of `./start-servers.sh`); saying so beats a cascade of
 * confusing 500s from a tenant that does not exist.
 */
function requireFixtureEnv(name: string): string {
  const value = process.env[name];
  if (!value) {
    throw new Error(
      `${name} is not set. The admin/portal specs need the ah-admin-api backend; ` +
        `run them via webui/e2e-tests/start-servers.sh, which starts it and seeds the fixtures.`,
    );
  }
  return value;
}

/** Tenant used by the admin API-key management spec. */
export function apiKeysFixtureTenantId(): string {
  return requireFixtureEnv('AH_E2E_ADMIN_API_KEYS_TENANT_ID');
}

/** Tenant used by the admin quota spec. */
export function quotasFixtureTenantId(): string {
  return requireFixtureEnv('AH_E2E_ADMIN_QUOTAS_TENANT_ID');
}

/** Tenant the portal credential authenticates as. */
export function portalFixtureTenantId(): string {
  return requireFixtureEnv('AH_E2E_PORTAL_TENANT_ID');
}

/**
 * Slug seeded specifically so the "duplicate slug" spec has a real conflict.
 * Kept in sync with seed-admin-api.mjs.
 */
export const EXISTING_TENANT_SLUG = 'existing-slug';
