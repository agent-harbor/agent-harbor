/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Root component of the SEPARATE admin-plane artifact (M12).
 *
 * A self-contained router over the commercial admin pages — it deliberately does
 * NOT import or mount any tenant route. The admin pages are imported through the
 * `@agent-harbor/platform-contract/admin` seam (aliased to the platform
 * submodule), and the admin `apiClient` (operator origin + operator bearer) is
 * injected as props, exactly as the tenant tree's thin shells do.
 *
 * Production builds this entry into `webui/admin/dist` via
 * scripts/webui-admin-build.sh, on its own origin — the distinct artifact the
 * `admin_plane_is_separate_artifact_and_rejects_tenant_creds` test asserts.
 */

import { MetaProvider } from '@solidjs/meta';
import { Router, Route, useParams } from '@solidjs/router';
import {
  BreakageGroupDetailPage,
  BreakageGroupsPage,
  CustomersPage,
  CustomerDetailPage,
  FleetPage,
  RevenuePage,
} from '@agent-harbor/platform-contract/admin';
import { adminApiClient } from './adminApiClient';

function CustomersRoute() {
  return <CustomersPage api={adminApiClient} />;
}

function CustomerDetailRoute() {
  const params = useParams();
  return <CustomerDetailPage api={adminApiClient} orgId={params.orgId} />;
}

function FleetRoute() {
  return <FleetPage api={adminApiClient} />;
}

function RevenueRoute() {
  return <RevenuePage api={adminApiClient} />;
}

// Breakage triage (specs/Breakage-Ingestion-API.md § WebUI page, BI6). The
// pages call `/operator/v1/breakage/*` on this origin through the injected
// client; their links are relative to the router base, so `/breakage` here is
// `/admin/breakage` in the browser.
function BreakageGroupsRoute() {
  return <BreakageGroupsPage api={adminApiClient} basePath="/breakage" />;
}

function BreakageGroupDetailRoute() {
  const params = useParams<{ groupId: string }>();
  return (
    <BreakageGroupDetailPage api={adminApiClient} groupId={params.groupId} basePath="/breakage" />
  );
}

export function AdminApp() {
  return (
    <MetaProvider>
      <Router base="/admin">
        <Route path="/customers" component={CustomersRoute} />
        <Route path="/customers/:orgId" component={CustomerDetailRoute} />
        <Route path="/executors" component={FleetRoute} />
        <Route path="/revenue" component={RevenueRoute} />
        <Route path="/breakage" component={BreakageGroupsRoute} />
        <Route path="/breakage/:groupId" component={BreakageGroupDetailRoute} />
        <Route path="*" component={RevenueRoute} />
      </Router>
    </MetaProvider>
  );
}
