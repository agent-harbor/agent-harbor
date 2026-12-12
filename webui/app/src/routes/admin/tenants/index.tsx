/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Tenant List Page
 *
 * Displays a paginated, searchable list of all tenants.
 * Provides navigation to tenant detail pages and tenant creation.
 */

import { Title } from '@solidjs/meta';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { useNavigate } from '@solidjs/router';

import { TenantsPageView } from '../../../pages/admin/TenantsPageView';

export default function TenantsListPage() {
  const navigate = useNavigate();
  return (
    <>
      <Title>{format(t`Tenants - Agent Harbor Admin`)}</Title>
      <TenantsPageView onTenantSelect={tenant => navigate(`/admin/tenants/${tenant.id}`)} />
    </>
  );
}
