/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The server-rendered `/dashboard` route. The page itself is `DashboardPageView`
 * driven by `createDashboardPageVM` (specs/WebUI-Testing-Architecture.md,
 * WTA-AREQ3, WTA-AREQ4 and WTA-AREQ9); this module preloads the page's data on
 * the server and renders the View over the services of its variant, so Storybook
 * renders the very same page over fake services.
 */

import { type RouteDefinition } from '@solidjs/router';

import { createDashboardPageVM } from '../../pages/dashboard/dashboard-page-vm';
import { DashboardPageView } from '../../pages/dashboard/DashboardPageView';
import { useDashboardServices } from '../../pages/dashboard/services-context';
import { preloadDashboardData } from '../../pages/dashboard/ssr-data';

// Route definition - preload data during SSR
export const route = {
  load: async ({ location }) => {
    await preloadDashboardData(location);
  },
} satisfies RouteDefinition;

export default function Dashboard() {
  return <DashboardPageView vm={createDashboardPageVM(useDashboardServices('ssr'))} />;
}
