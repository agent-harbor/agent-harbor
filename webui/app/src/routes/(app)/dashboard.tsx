/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The dashboard at `/dashboard`, a page of its own that the menu leads to (the
 * operator, 2026-11-18: the sidebar's full-screen gesture widens the sidebar in
 * place and never comes here). It is the very route at `/`, re-exported,
 * so it follows that route's variant: `scripts/build-csr.sh` promotes
 * `index.csr.tsx` to `index.tsx` for the Electron bundle, and `/dashboard` then
 * shows the same team-scoped dashboard as `/`.
 */

import Dashboard, { route as dashboardRoute } from './index';

// Declared here, not re-exported: SolidStart's file router reads each route
// module's own `route` export.
export const route = dashboardRoute;

export default Dashboard;
