/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The tenant portal's API as the portal components reach it (WTA-AREQ10):
 * the live client (`portalApiClient`) unless a provider — a story, a test —
 * supplies another (`stand-ins/portal.ts`).
 */

import { createContext, useContext, type JSX } from 'solid-js';

import { portalApiClient, type createPortalApiClient } from './api';

/** The portal API calls the WebUI makes. */
export type PortalApi = Pick<
  ReturnType<typeof createPortalApiClient>,
  | 'getDashboardSummary'
  | 'getQuotas'
  | 'getUsageStats'
  | 'listApiKeys'
  | 'createApiKey'
  | 'revokeApiKey'
  | 'submitSupportTicket'
>;

const PortalApiContext = createContext<PortalApi>();

export function PortalApiProvider(props: { api: PortalApi; children: JSX.Element }): JSX.Element {
  return <PortalApiContext.Provider value={props.api}>{props.children}</PortalApiContext.Provider>;
}

/** The provided portal API, or the live client. Call inside a component. */
export function usePortalApi(): PortalApi {
  return useContext(PortalApiContext) ?? portalApiClient;
}
