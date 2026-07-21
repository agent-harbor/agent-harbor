/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Viewer→tenant client wiring for the plugin surfaces (Plugin-Framework, the
 * "client sends + server authorizes" model).
 *
 * The plugin SSE/POST routes resolve a per-tenant channel. In a hosted
 * multi-tenant deployment each viewer must reach ONLY their own tenant's stream,
 * so the client derives the tenant from the authenticated viewer (the `tenantId`
 * from `/api/v1/user/me`, surfaced via PlatformContext — exactly the identifier
 * the server authorizes against via its injected `TenantContext`) and sends it:
 *
 *   - `EventSource` cannot set custom headers, so the tenant rides as a
 *     `?tenant=<tenantId>` query param and the connection is opened with
 *     `withCredentials: true` so the same-origin session cookie reaches the
 *     server for its authorization check.
 *   - `fetch` (the event round-trip POST) CAN set headers, so it sends
 *     `X-AH-Tenant: <tenantId>` and includes credentials.
 *
 * When the viewer's tenant is unknown (single-tenant / OSS / unauthenticated),
 * nothing is appended and credentials stay off → the server keeps its existing
 * header/query/default behavior, byte-identical.
 */

/** The request header a plugin route reads the tenant from (mirrors
 * `ah_rest_server::plugin_frames::TENANT_HEADER`). */
export const TENANT_HEADER = 'X-AH-Tenant';

/**
 * Append `?tenant=<tenant>` to `url`, preserving any existing query string and
 * handling both absolute and relative URLs. Returns `url` unchanged when `tenant`
 * is empty/undefined (so the single-tenant default path is untouched).
 */
export function withTenantParam(url: string, tenant?: string | null): string {
  if (!tenant) return url;
  const isAbsolute = /^[a-z][a-z0-9+.-]*:\/\//i.test(url);
  try {
    // Relative URLs need a base to parse; we strip it back off on the way out.
    const base = isAbsolute ? undefined : 'http://tenant.invalid';
    const parsed = new URL(url, base);
    parsed.searchParams.set('tenant', tenant);
    return isAbsolute ? parsed.toString() : parsed.pathname + parsed.search + parsed.hash;
  } catch {
    // A URL we cannot parse is returned unchanged rather than dropped.
    return url;
  }
}

/**
 * `EventSource` init for a plugin SSE stream: send the session cookie only when a
 * tenant is known (so the server can authorize it); otherwise leave credentials
 * off exactly as before.
 */
export function tenantEventSourceInit(tenant?: string | null): EventSourceInit {
  return { withCredentials: Boolean(tenant) };
}
