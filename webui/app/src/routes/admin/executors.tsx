/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Admin Executor Fleet page (thin route shell, M12).
 *
 * Renders the real `FleetPage` from the platform submodule via the
 * `@agent-harbor/platform-contract/admin` seam
 * (pages/admin/ExecutorFleetPageView), handing it the admin calls
 * (`useAdminPlatformApi`). The cross-tenant fleet view + filters live in the commercial component.
 * Access is gated by the `/admin` layout's `HostedAuthGate requireAdmin`; the
 * backend `/admin/executors` endpoint is operator-audience-gated and reads under
 * the audited maintenance DB role.
 */

import { ExecutorFleetPageView } from '~/pages/admin/ExecutorFleetPageView';
import { useAdminPlatformApi } from '~/pages/admin/platform-services-context';

export default function AdminExecutorFleetRoute() {
  return <ExecutorFleetPageView api={useAdminPlatformApi()} />;
}
