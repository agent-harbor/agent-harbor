/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Audit Logs Page
 *
 * View and filter security and access audit logs across all tenants.
 * Provides:
 * - Filterable log viewer
 * - CSV export capability
 * - Detailed event inspection
 */

import { Title } from '@solidjs/meta';
import { AuditLogViewer } from '~/components/admin';

export default function AuditLogsPage() {
  return (
    <>
      <Title>Audit Logs - Agent Harbor Admin</Title>

      <div class="space-y-6">
        {/* Page Header */}
        <div>
          <h1 class="text-2xl font-bold text-heading">Audit Logs</h1>
          <p class="mt-1 text-sm text-secondary">
            Review security events, access decisions, and administrative actions across all tenants.
          </p>
        </div>

        {/* Audit Log Viewer */}
        <AuditLogViewer />
      </div>
    </>
  );
}
