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
 * `getRevenueMetrics`), and the `BreakageTriageApi` slice of the breakage
 * triage pages (specs/Breakage-Ingestion-API.md § WebUI page, milestone BI6):
 * the operator triage routes `/operator/v1/breakage/*`, which the deployment
 * routes on this same admin origin to the triage process (a path rule on the
 * front proxy), so the UI never calls a second origin and the triage listener
 * needs no CORS.
 */

import { createApiClient } from '@agent-harbor/rest-client';
import type {
  BreakageGroupDetail,
  BreakageGroupList,
  BreakageGroupPatch,
  BreakageGroupQuery,
  BreakageGroupSummary,
  BreakageNote,
} from '@agent-harbor/rest-client';
import type {
  AdminPlaneApi,
  BreakageApiFailure,
  BreakageOperatorCapabilities,
  BreakageTriageApi,
  BreakageWriteOptions,
} from '@agent-harbor/platform-contract/admin';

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

// =============================================================================
// Breakage triage (`/operator/v1/breakage/*` on the admin origin)
// =============================================================================

/** The triage routes' prefix, same-origin (spec § WebUI page). */
const BREAKAGE_BASE = '/operator/v1/breakage';

/**
 * A refused or failed triage request: the HTTP status and the Problem+JSON
 * reason. The message names only those two, never the token or a body.
 */
export class BreakageRequestError extends Error implements BreakageApiFailure {
  readonly status: number;
  readonly reason: string;
  readonly pointer?: string;

  constructor(status: number, reason: string, pointer?: string) {
    super(`breakage triage request failed: ${status} ${reason}`);
    this.name = 'BreakageRequestError';
    this.status = status;
    this.reason = reason;
    if (pointer !== undefined) this.pointer = pointer;
  }
}

/** The reason of a Problem+JSON body (`about:blank#<reason>`), if it has one. */
function problemOf(body: unknown): { reason: string; pointer?: string } | null {
  if (typeof body !== 'object' || body === null) return null;
  const { type, pointer } = body as { type?: unknown; pointer?: unknown };
  if (typeof type !== 'string') return null;
  const hash = type.lastIndexOf('#');
  const reason = hash >= 0 ? type.slice(hash + 1) : type;
  // The service's reasons are snake_case identifiers; anything else is not
  // one of its problems and is not shown.
  if (!/^[a-z][a-z0-9_]{0,63}$/.test(reason)) return null;
  return typeof pointer === 'string' ? { reason, pointer } : { reason };
}

/** One triage request: JSON in, JSON out, a {@link BreakageRequestError} on a problem. */
async function breakageRequest<T>(
  method: 'GET' | 'PATCH' | 'POST',
  path: string,
  options: { body?: unknown; idempotencyKey?: string } = {},
): Promise<T> {
  const headers = new Headers({ Accept: 'application/json' });
  if (options.body !== undefined) headers.set('Content-Type', 'application/json');
  if (options.idempotencyKey !== undefined) headers.set('Idempotency-Key', options.idempotencyKey);
  let response: Response;
  try {
    response = await operatorFetch(`${BREAKAGE_BASE}${path}`, {
      method,
      headers,
      // Operator data must not linger in the browser's HTTP cache either.
      cache: 'no-store',
      redirect: 'error',
      ...(options.body === undefined ? {} : { body: JSON.stringify(options.body) }),
    });
  } catch {
    throw new BreakageRequestError(0, 'network_error');
  }
  let parsed: unknown = null;
  try {
    parsed = await response.json();
  } catch {
    parsed = null;
  }
  if (!response.ok) {
    const problem = problemOf(parsed);
    throw new BreakageRequestError(
      response.status,
      problem?.reason ?? 'unexpected_response',
      problem?.pointer,
    );
  }
  if (parsed === null) throw new BreakageRequestError(response.status, 'unexpected_response');
  return parsed as T;
}

/** The query string of a list request (`status` repeated, blanks left out). */
function groupQueryString(query: BreakageGroupQuery): string {
  const params = new URLSearchParams();
  for (const status of query.status ?? []) params.append('status', status);
  const single: [string, string | number | undefined][] = [
    ['subsystem', query.subsystem],
    ['provider', query.provider],
    ['collection_path', query.collection_path],
    ['surface', query.surface],
    ['error_class', query.error_class],
    ['app_version', query.app_version],
    ['seen_since', query.seen_since],
    ['sort', query.sort],
    ['cursor', query.cursor],
    ['limit', query.limit],
  ];
  for (const [name, value] of single) {
    if (value !== undefined && value !== '') params.set(name, String(value));
  }
  const text = params.toString();
  return text ? `?${text}` : '';
}

/**
 * The operator token's claims, for the UI only. The payload is decoded, not
 * verified: it decides which controls are enabled, while the triage service
 * verifies the token on every request. The token itself is never logged.
 */
function operatorClaims(): { mfa?: unknown } | null {
  const token = operatorToken();
  const payload = token?.split('.')[1];
  if (!payload) return null;
  try {
    const base64 = payload.replace(/-/g, '+').replace(/_/g, '/');
    const binary = atob(base64 + '='.repeat((4 - (base64.length % 4)) % 4));
    const bytes = Uint8Array.from(binary, char => char.charCodeAt(0));
    const claims: unknown = JSON.parse(new TextDecoder().decode(bytes));
    return typeof claims === 'object' && claims !== null ? (claims as { mfa?: unknown }) : null;
  } catch {
    return null;
  }
}

/**
 * The breakage triage slice. Permissions follow the service's
 * `Permission::granted_by` until the Operator Console's roles are in the
 * token: any operator token reads; `breakage.triage` needs `mfa = true`.
 */
const breakageTriageApi: BreakageTriageApi = {
  listBreakageGroups(query: BreakageGroupQuery): Promise<BreakageGroupList> {
    return breakageRequest('GET', `/groups${groupQueryString(query)}`);
  },
  getBreakageGroup(groupId: string): Promise<BreakageGroupDetail> {
    return breakageRequest('GET', `/groups/${encodeURIComponent(groupId)}`);
  },
  updateBreakageGroup(
    groupId: string,
    patch: BreakageGroupPatch,
    options: BreakageWriteOptions,
  ): Promise<BreakageGroupSummary> {
    return breakageRequest('PATCH', `/groups/${encodeURIComponent(groupId)}`, {
      body: patch,
      idempotencyKey: options.idempotencyKey,
    });
  },
  addBreakageNote(
    groupId: string,
    body: string,
    options: BreakageWriteOptions,
  ): Promise<BreakageNote> {
    return breakageRequest('POST', `/groups/${encodeURIComponent(groupId)}/notes`, {
      body: { body },
      idempotencyKey: options.idempotencyKey,
    });
  },
  breakageOperatorCapabilities(): BreakageOperatorCapabilities {
    const claims = operatorClaims();
    const mfa = claims?.mfa === true;
    return { read: claims !== null, triage: mfa, mfa };
  },
};

/**
 * The admin rest-client for the separate admin artifact: the shared client
 * over the operator API base, plus the breakage triage slice.
 */
export const adminApiClient: AdminPlaneApi & ReturnType<typeof createApiClient> = Object.assign(
  createApiClient({
    baseUrl: adminApiBase(),
    fetch: operatorFetch,
  }),
  breakageTriageApi,
);
