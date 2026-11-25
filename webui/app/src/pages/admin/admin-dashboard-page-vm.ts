/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The admin dashboard's ViewModel: the deployment's summary and its five
 * most recent tenants, read once through the admin API.
 */

import { createResource, type Resource } from 'solid-js';
import { isServer } from 'solid-js/web';

import type { AdminApi } from '../../services/admin/context';
import type { DashboardSummary, Tenant } from '../../services/admin/types';

export interface AdminDashboardData {
  summary: DashboardSummary;
  recentTenants: Tenant[];
}

export interface AdminDashboardPageVM {
  data: Resource<AdminDashboardData | undefined>;
}

export function createAdminDashboardPageVM(api: AdminApi): AdminDashboardPageVM {
  // Guarded against SSR: the admin API client requires `window`.
  const [data] = createResource(async (): Promise<AdminDashboardData | undefined> => {
    if (isServer) return undefined;
    try {
      const [summary, tenants] = await Promise.all([
        api.getDashboardSummary(),
        api.listTenants({ limit: 5 }),
      ]);
      return { summary, recentTenants: tenants.tenants };
    } catch (err) {
      console.error('Failed to fetch dashboard data:', err);
      throw err;
    }
  });
  return { data };
}
