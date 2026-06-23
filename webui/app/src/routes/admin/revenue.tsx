/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Admin Revenue Dashboard page (thin route shell, M12).
 *
 * Renders the real `RevenuePage` from the platform submodule via the
 * `@agent-harbor/platform-contract/admin` seam, injecting the admin `apiClient`
 * slice. The MRR / customer-count / revenue-split aggregation lives in the
 * commercial component + its viewmodel. Access is gated by the `/admin` layout's
 * `HostedAuthGate requireAdmin`; the backend `/admin/revenue` endpoint is
 * operator-audience-gated and aggregates cross-tenant under the maintenance role.
 */

import { RevenuePage } from '@agent-harbor/platform-contract/admin';
import { apiClient } from '~/lib/api';

export default function AdminRevenueRoute() {
  return <RevenuePage api={apiClient} />;
}
