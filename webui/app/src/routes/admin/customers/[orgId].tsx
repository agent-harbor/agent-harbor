/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Admin Customer Detail page (thin route shell, M12).
 *
 * Renders the real `CustomerDetailPage` from the platform submodule via the
 * `@agent-harbor/platform-contract/admin` seam, injecting the admin `apiClient`
 * slice + the `:orgId` route param. The org overview + cross-tenant fetch live
 * in the commercial component. Access is gated by the `/admin` layout's
 * `HostedAuthGate requireAdmin`; the backend endpoint is operator-audience-gated.
 */

import { useParams } from '@solidjs/router';
import { CustomerDetailPage } from '@agent-harbor/platform-contract/admin';
import { apiClient } from '~/lib/api';

export default function AdminCustomerDetailRoute() {
  const params = useParams();
  return <CustomerDetailPage api={apiClient} orgId={params['orgId'] ?? ''} />;
}
