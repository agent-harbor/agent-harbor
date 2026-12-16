/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Tenant Usage Page
 *
 * Displays usage analytics and statistics for a specific tenant:
 * - Current usage metrics
 * - Quota utilization
 * - Historical trends (when available)
 */

import { Title } from '@solidjs/meta';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { useParams } from '@solidjs/router';

import { TenantSectionPageView } from '~/pages/admin/TenantSectionPageView';
import { createTenantSectionPageVM } from '~/pages/admin/tenant-section-page-vm';
import { useAdminApi } from '~/services/admin/context';

export default function TenantUsagePage() {
  const params = useParams<{ id: string }>();
  const vm = createTenantSectionPageVM(useAdminApi(), {
    tenantId: () => params.id,
    section: 'usage',
  });
  return (
    <>
      <Title>{format(t`Usage Analytics - Agent Harbor Admin`)}</Title>
      <TenantSectionPageView vm={vm} />
    </>
  );
}
