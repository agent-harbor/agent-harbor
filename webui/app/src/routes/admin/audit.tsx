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
import { format, t } from '@agent-harbor/webui-shared/l10n';

import { AuditLogsPageView } from '../../pages/admin/AuditLogsPageView';

export default function AuditLogsPage() {
  return (
    <>
      <Title>{format(t`Audit Logs - Agent Harbor Admin`)}</Title>
      <AuditLogsPageView />
    </>
  );
}
