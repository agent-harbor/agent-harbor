/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The admin tenants page: its header and the tenant list, which reads the
 * admin API (`useAdminApi`: live, or a provider's stand-in).
 */

import type { JSX } from 'solid-js';

import { format, t } from '@agent-harbor/webui-shared/l10n';

import { TenantList } from '../../components/admin';
import type { Tenant } from '../../services/admin/types';

export function TenantsPageView(props: { onTenantSelect: (tenant: Tenant) => void }): JSX.Element {
  return (
    <div class="space-y-6">
      <div>
        <h2 class="text-xl font-semibold text-heading">{format(t`Tenant organizations`)}</h2>
        <p class="mt-1 text-sm text-secondary">
          {format(t`Manage tenant organizations and their configurations.`)}
        </p>
      </div>
      <TenantList onTenantSelect={tenant => props.onTenantSelect(tenant)} />
    </div>
  );
}
