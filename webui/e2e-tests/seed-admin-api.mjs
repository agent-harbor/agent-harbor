/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Seed the throwaway admin/portal database used by the E2E suite.
 *
 * The admin + portal backend (`platform/crates/ah-admin-api`, binary `ah-admin-api`) is
 * started by start-servers.sh against an empty SQLite file, so every fixture
 * the specs operate on has to be created here. Seeding goes through the REAL
 * admin REST API rather than raw SQL: that way the fixture data is produced by
 * the same handlers the tests exercise (UUID allocation, Argon2id key hashing,
 * quota serialisation into `orgs.settings`), and a schema change cannot leave
 * the harness writing rows the API would never write.
 *
 * Usage (from start-servers.sh):
 *
 *   eval "$(node seed-admin-api.mjs)"
 *
 * The script prints `NAME=value` lines on stdout for the caller to eval, and
 * all human-readable progress on stderr so it cannot corrupt that output.
 *
 * Environment:
 *   ADMIN_API_BASE_URL      - base URL of the running ah-admin-api (required)
 *   ADMIN_API_BEARER_TOKEN  - admin bearer token the server was started with
 */

const baseUrl = (process.env['ADMIN_API_BASE_URL'] || '').replace(/\/+$/, '');
const adminToken = process.env['ADMIN_API_BEARER_TOKEN'] || '';

if (!baseUrl) {
  console.error('seed-admin-api: ADMIN_API_BASE_URL is not set');
  process.exit(1);
}
if (!adminToken) {
  console.error('seed-admin-api: ADMIN_API_BEARER_TOKEN is not set');
  process.exit(1);
}

/**
 * Perform an admin API request and return the parsed JSON body.
 */
async function adminRequest(method, path, body) {
  const response = await fetch(`${baseUrl}${path}`, {
    method,
    headers: {
      'content-type': 'application/json',
      authorization: `Bearer ${adminToken}`,
    },
    ...(body === undefined ? {} : { body: JSON.stringify(body) }),
  });

  const text = await response.text();
  let parsed = null;
  if (text) {
    try {
      parsed = JSON.parse(text);
    } catch {
      throw new Error(`${method} ${path} returned non-JSON body: ${text.slice(0, 200)}`);
    }
  }

  return { status: response.status, body: parsed };
}

/**
 * Create a tenant, tolerating a pre-existing one with the same slug.
 *
 * The 409 branch is not just defensive: `existing-slug` below is seeded so the
 * "duplicate slug" spec has a real conflict to hit, and a harness re-run
 * against a surviving database must not fail before the tests start.
 */
async function ensureTenant(name, slug) {
  const created = await adminRequest('POST', '/admin/tenants', { name, slug });
  if (created.status === 201) {
    console.error(`seed-admin-api: created tenant ${slug} (${created.body.id})`);
    return created.body.id;
  }

  if (created.status === 409) {
    const list = await adminRequest('GET', '/admin/tenants?limit=100');
    const found = (list.body?.tenants ?? []).find(tenant => tenant.slug === slug);
    if (found) {
      console.error(`seed-admin-api: reusing tenant ${slug} (${found.id})`);
      return found.id;
    }
  }

  throw new Error(
    `failed to create tenant ${slug}: HTTP ${created.status} ${JSON.stringify(created.body)}`,
  );
}

async function createApiKey(tenantId, description) {
  const created = await adminRequest('POST', `/admin/tenants/${tenantId}/api-keys`, {
    description,
  });
  if (created.status !== 201 && created.status !== 200) {
    throw new Error(
      `failed to mint API key for ${tenantId}: HTTP ${created.status} ${JSON.stringify(created.body)}`,
    );
  }
  return created.body.key;
}

async function setQuotas(tenantId, quotas) {
  const updated = await adminRequest('PUT', `/admin/tenants/${tenantId}/quotas`, quotas);
  if (updated.status !== 200) {
    throw new Error(
      `failed to set quotas for ${tenantId}: HTTP ${updated.status} ${JSON.stringify(updated.body)}`,
    );
  }
}

async function main() {
  // One tenant per spec file that mutates tenant state. Playwright runs spec
  // files in parallel workers even when a project sets `fullyParallel: false`
  // (that only serialises tests *within* a file), so sharing a single fixture
  // tenant between the API-key spec and the quota spec would make them race.
  //
  // Fixture names are deliberately content-free ("Alpha", "Beta", ...). A
  // tenant's name is rendered into the admin breadcrumb, so a descriptive name
  // like "E2E API Keys Fixture" turns that breadcrumb link into a second match
  // for the specs' `a:has-text("API Keys")` tab locator and sends the click to
  // the wrong page.
  const apiKeysTenantId = await ensureTenant('E2E Alpha Org', 'e2e-alpha-org');
  const quotasTenantId = await ensureTenant('E2E Beta Org', 'e2e-beta-org');
  const portalTenantId = await ensureTenant('E2E Gamma Org', 'e2e-gamma-org');

  // The "duplicate slug" spec types this slug into the create-tenant form and
  // expects the API's 409 conflict to surface in the UI, so the conflict has to
  // actually exist.
  await ensureTenant('E2E Delta Org', 'existing-slug');

  // Quota limits for the portal tenant so the portal usage view renders real
  // progress bars (an org with no limits renders every bar as "Unlimited").
  await setQuotas(portalTenantId, {
    max_requests_per_day: 10000,
    max_storage_bytes: 10 * 1024 * 1024 * 1024,
    max_concurrent_sessions: 5,
    max_executors: 3,
  });

  // The portal credential. `ah-admin-api --portal-accept-api-keys` accepts a
  // tenant API key as a portal session, which is the only bootstrap that works
  // here: portal session tokens are `token=org_id` pairs fixed at startup, but
  // the org id does not exist until this script creates it.
  const portalApiKey = await createApiKey(portalTenantId, 'e2e portal session');

  const exports = {
    AH_E2E_ADMIN_API_KEYS_TENANT_ID: apiKeysTenantId,
    AH_E2E_ADMIN_QUOTAS_TENANT_ID: quotasTenantId,
    AH_E2E_PORTAL_TENANT_ID: portalTenantId,
    PORTAL_API_SERVER_TOKEN: portalApiKey,
  };

  for (const [name, value] of Object.entries(exports)) {
    console.log(`${name}='${value}'`);
  }
}

main().catch(error => {
  console.error(`seed-admin-api: ${error.message}`);
  process.exit(1);
});
