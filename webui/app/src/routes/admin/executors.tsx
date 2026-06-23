/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Admin Executor Fleet page (thin route shell, M12).
 *
 * Renders the real `FleetPage` from the platform submodule via the
 * `@agent-harbor/platform-contract/admin` seam, injecting the admin `apiClient`
 * slice. The cross-tenant fleet view + filters live in the commercial component.
 * Access is gated by the `/admin` layout's `HostedAuthGate requireAdmin`; the
 * backend `/admin/executors` endpoint is operator-audience-gated and reads under
 * the audited maintenance DB role.
 */

import { FleetPage } from '@agent-harbor/platform-contract/admin';
import { apiClient } from '~/lib/api';

export default function AdminExecutorFleetRoute() {
  return <FleetPage api={apiClient} />;
}
