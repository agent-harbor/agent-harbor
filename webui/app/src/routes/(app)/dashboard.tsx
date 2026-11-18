/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The dashboard at `/dashboard`: the home sidebar's full-screen mode
 * (specs/WebUI-PRD.md, WHOME-AREQ3). It is the very route at `/`, re-exported,
 * so it follows that route's variant: `scripts/build-csr.sh` promotes
 * `index.csr.tsx` to `index.tsx` for the Electron bundle, and `/dashboard` then
 * shows the same team-scoped dashboard as `/`.
 */

import Dashboard, { route as dashboardRoute } from './index';

// Declared here, not re-exported: SolidStart's file router reads each route
// module's own `route` export.
export const route = dashboardRoute;

export default Dashboard;
