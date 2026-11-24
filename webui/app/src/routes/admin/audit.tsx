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

      {/* The viewer carries the page's one heading, beside its Export action. */}
      <AuditLogViewer />
    </>
  );
}
