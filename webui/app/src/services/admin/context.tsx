/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The admin plane's API as the admin components and pages reach it
 * (WTA-AREQ10): the live client (`adminApiClient`) unless a provider — a
 * story, a test — supplies another (`stand-ins/admin.ts`).
 */

import { createContext, useContext, type JSX } from 'solid-js';

import { adminApiClient, type createAdminApiClient } from './api';

/** The admin API calls the WebUI makes. */
export type AdminApi = Pick<
  ReturnType<typeof createAdminApiClient>,
  | 'getDashboardSummary'
  | 'listTenants'
  | 'getTenant'
  | 'createTenant'
  | 'updateTenant'
  | 'deleteTenant'
  | 'getQuotas'
  | 'updateQuotas'
  | 'getUsageStats'
  | 'listApiKeys'
  | 'createApiKey'
  | 'revokeApiKey'
  | 'queryAuditLogs'
>;

const AdminApiContext = createContext<AdminApi>();

export function AdminApiProvider(props: { api: AdminApi; children: JSX.Element }): JSX.Element {
  return <AdminApiContext.Provider value={props.api}>{props.children}</AdminApiContext.Provider>;
}

/** The provided admin API, or the live client. Call inside a component. */
export function useAdminApi(): AdminApi {
  return useContext(AdminApiContext) ?? adminApiClient;
}
