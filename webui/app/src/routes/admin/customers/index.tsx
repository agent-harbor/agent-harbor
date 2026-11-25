/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Admin Customer Management page (thin route shell, M12).
 *
 * Renders the real `CustomersPage` from the platform submodule via the
 * `@agent-harbor/platform-contract/admin` seam (pages/admin/CustomersPageView),
 * handing it the admin calls (`useAdminPlatformApi`). All
 * filtering/sorting/formatting + the cross-tenant fetch live in the
 * commercial component + its viewmodel. This shell lives in the shared tree so
 * the route exists in dev/preview; the PRODUCTION admin plane is a SEPARATE
 * build artifact on its own origin (see scripts/webui-admin-build.sh).
 *
 * The surrounding `/admin` layout (`routes/admin.tsx`) gates access with
 * `HostedAuthGate requireAdmin`, and the backend `/admin/customers` endpoint is
 * operator-audience-gated (tenant cookies / tenant JWTs are rejected).
 */

import { CustomersPageView } from '~/pages/admin/CustomersPageView';
import { useAdminPlatformApi } from '~/pages/admin/platform-services-context';

export default function AdminCustomersRoute() {
  return <CustomersPageView api={useAdminPlatformApi()} />;
}
