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
import { Router, Route } from '@solidjs/router';
import { useParams } from '@solidjs/router';
import {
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

export function AdminApp() {
  return (
    <MetaProvider>
      <Router base="/admin">
        <Route path="/customers" component={CustomersRoute} />
        <Route path="/customers/:orgId" component={CustomerDetailRoute} />
        <Route path="/executors" component={FleetRoute} />
        <Route path="/revenue" component={RevenueRoute} />
        <Route path="*" component={RevenueRoute} />
      </Router>
    </MetaProvider>
  );
}
