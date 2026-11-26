/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Admin Revenue Dashboard page (thin route shell, M12).
 *
 * Renders the real `RevenuePage` from the platform submodule via the
 * `@agent-harbor/platform-contract/admin` seam (pages/admin/RevenuePageView),
 * handing it the admin calls (`useAdminPlatformApi`). The MRR / customer-count / revenue-split aggregation lives in the
 * commercial component + its viewmodel. Access is gated by the `/admin` layout's
 * `HostedAuthGate requireAdmin`; the backend `/admin/revenue` endpoint is
 * operator-audience-gated and aggregates cross-tenant under the maintenance role.
 */

import { RevenuePageView } from '~/pages/admin/RevenuePageView';
import { useAdminPlatformApi } from '~/pages/admin/platform-services-context';

export default function AdminRevenueRoute() {
  return <RevenuePageView api={useAdminPlatformApi()} />;
}
