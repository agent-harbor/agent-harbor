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
import { useNavigate } from '@solidjs/router';
import { TenantList } from '~/components/admin';
import type { Tenant } from '~/services/admin/types';

export default function TenantsListPage() {
  const navigate = useNavigate();

  /**
   * Handle tenant selection - navigate to tenant detail page.
   */
  function handleTenantSelect(tenant: Tenant) {
    navigate(`/admin/tenants/${tenant.id}`);
  }

  return (
    <>
      <Title>Tenants - Agent Harbor Admin</Title>

      <div class="space-y-6">
        {/* Page Header */}
        <div>
          <h2 class="text-xl font-semibold text-heading">Tenant organizations</h2>
          <p class="mt-1 text-sm text-secondary">
            Manage tenant organizations and their configurations.
          </p>
        </div>

        {/* Tenant List Component */}
        <TenantList onTenantSelect={handleTenantSelect} />
      </div>
    </>
  );
}
