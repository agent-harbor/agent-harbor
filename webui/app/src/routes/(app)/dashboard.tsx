/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The dashboard at `/dashboard`: the home sidebar's full-screen mode (specs/WebUI-PRD.md,
 * WHOME-AREQ3), the same page as `/` until the home page takes `/`. Client reads, with the experimental plugin inbox. The page itself is `DashboardPageView` driven by
 * `createDashboardPageVM` (specs/WebUI-Testing-Architecture.md, WTA-AREQ3,
 * WTA-AREQ4 and WTA-AREQ9); this module only obtains the services of its variant
 * (the live ones, unless a provider supplies others) and renders the View, so
 * Storybook renders the very same page over fake services.
 */

import { type RouteDefinition } from '@solidjs/router';

import { createDashboardPageVM } from '../../pages/dashboard/dashboard-page-vm';
import { DashboardPageView } from '../../pages/dashboard/DashboardPageView';
import { dashboardLogger as logger } from '../../pages/dashboard/logger';
import { useDashboardServices } from '../../pages/dashboard/services-context';

// CSR version: No route preloading needed - data is fetched client-side
export const route = {
  load: async () => {
    logger.log('[Route CSR] No preload needed - client-side data fetching');
  },
} satisfies RouteDefinition;

export default function Dashboard() {
  return <DashboardPageView vm={createDashboardPageVM(useDashboardServices('default'))} />;
}
