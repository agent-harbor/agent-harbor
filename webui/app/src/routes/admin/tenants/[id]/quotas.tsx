/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Tenant Quotas Page
 *
 * Manage resource quotas for a specific tenant:
 * - View current quota settings
 * - Update quota limits
 * - Set unlimited quotas
 */

import { Title } from '@solidjs/meta';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { useParams } from '@solidjs/router';

import { TenantSectionPageView } from '~/pages/admin/TenantSectionPageView';
import { createTenantSectionPageVM } from '~/pages/admin/tenant-section-page-vm';
import { useAdminApi } from '~/services/admin/context';

export default function TenantQuotasPage() {
  const params = useParams<{ id: string }>();
  const vm = createTenantSectionPageVM(useAdminApi(), {
    tenantId: () => params.id,
    section: 'quotas',
  });
  return (
    <>
      <Title>{format(t`Quotas - Agent Harbor Admin`)}</Title>
      <TenantSectionPageView vm={vm} />
    </>
  );
}
