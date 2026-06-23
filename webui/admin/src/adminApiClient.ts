/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The admin-plane REST client (M12) — operator origin.
 *
 * Built on the shared `createApiClient`, but it attaches the OPERATOR bearer
 * token (from the admin-origin session) on every request rather than relying on
 * the tenant `__Host-ah_session` cookie — which the admin backend rejects. The
 * base URL is the operator API origin; in dev it is same-origin `/api/v1`.
 *
 * This satisfies the `AdminApi` seam shape the commercial admin pages depend on
 * (`listAdminCustomers` / `getAdminCustomerDetail` / `listAdminExecutorFleet` /
 * `getRevenueMetrics`).
 */

import { createApiClient } from '@agent-harbor/rest-client';

/**
 * Resolve the operator API base. The separate admin artifact talks to the
 * operator origin; default to same-origin `/api/v1` (the admin deployment
 * front-door proxies `/admin/*` to the operator-audience backend).
 */
function adminApiBase(): string {
  const fromEnv = import.meta.env.VITE_ADMIN_API_BASE as string | undefined;
  return fromEnv && fromEnv.length > 0 ? fromEnv : '/api/v1';
}

/** Read the operator bearer token from the admin-origin session storage. */
function operatorToken(): string | null {
  if (typeof window === 'undefined') return null;
  try {
    return window.sessionStorage.getItem('ah_operator_token');
  } catch {
    return null;
  }
}

/**
 * A fetch wrapper that injects the OPERATOR bearer header on every admin request
 * and OMITS cookies (`credentials: 'omit'`) so the tenant session cookie can
 * never ride along — the admin plane authenticates exclusively with the operator
 * bearer token, and the backend rejects any tenant cookie.
 */
const operatorFetch: typeof fetch = (input, init) => {
  const headers = new Headers(init?.headers);
  const token = operatorToken();
  if (token) {
    headers.set('Authorization', `Bearer ${token}`);
  }
  return fetch(input, { ...init, headers, credentials: 'omit' });
};

/** The admin rest-client for the separate admin artifact. */
export const adminApiClient = createApiClient({
  baseUrl: adminApiBase(),
  fetch: operatorFetch,
});
