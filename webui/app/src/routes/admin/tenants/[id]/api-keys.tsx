/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Tenant API Keys Page
 *
 * Manage API keys for a specific tenant:
 * - List existing keys
 * - Create new keys
 * - Revoke keys
 */

import { Title } from '@solidjs/meta';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { useParams } from '@solidjs/router';

import { TenantSectionPageView } from '~/pages/admin/TenantSectionPageView';
import { createTenantSectionPageVM } from '~/pages/admin/tenant-section-page-vm';
import { useAdminApi } from '~/services/admin/context';

export default function TenantApiKeysPage() {
  const params = useParams<{ id: string }>();
  const vm = createTenantSectionPageVM(useAdminApi(), {
    tenantId: () => params.id,
    section: 'api-keys',
  });
  return (
    <>
      <Title>{format(t`API Keys - Agent Harbor Admin`)}</Title>
      <TenantSectionPageView vm={vm} />
    </>
  );
}
