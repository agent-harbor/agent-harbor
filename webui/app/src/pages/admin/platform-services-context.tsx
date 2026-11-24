/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Supplies the platform admin pages' services (WTA-AREQ4): the live set
 * unless a provider (a test, a story) supplies others.
 */

import { createContext, useContext, type JSX } from 'solid-js';

import { createLiveAdminPlatformApi } from './platform-live-services';
import type { AdminPlatformApi } from './platform-services';

const AdminPlatformApiContext = createContext<AdminPlatformApi>();

export function AdminPlatformApiProvider(props: {
  api: AdminPlatformApi;
  children: JSX.Element;
}): JSX.Element {
  return (
    <AdminPlatformApiContext.Provider value={props.api}>
      {props.children}
    </AdminPlatformApiContext.Provider>
  );
}

export function useAdminPlatformApi(): AdminPlatformApi {
  return useContext(AdminPlatformApiContext) ?? createLiveAdminPlatformApi();
}
