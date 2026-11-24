/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Admin Customer Detail page (thin route shell, M12).
 *
 * Renders the real `CustomerDetailPage` from the platform submodule via the
 * `@agent-harbor/platform-contract/admin` seam
 * (pages/admin/CustomerDetailPageView), handing it the admin calls
 * (`useAdminPlatformApi`) and the `:orgId` route param. The org overview + cross-tenant fetch live
 * in the commercial component. Access is gated by the `/admin` layout's
 * `HostedAuthGate requireAdmin`; the backend endpoint is operator-audience-gated.
 */

import { useParams } from '@solidjs/router';

import { CustomerDetailPageView } from '~/pages/admin/CustomerDetailPageView';
import { useAdminPlatformApi } from '~/pages/admin/platform-services-context';

export default function AdminCustomerDetailRoute() {
  const params = useParams();
  const api = useAdminPlatformApi();
  return <CustomerDetailPageView api={api} orgId={params['orgId'] ?? ''} />;
}
