/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The ViewModel of a tenant's section pages (`/admin/tenants/<id>/quotas`,
 * `/api-keys`, `/usage`; WTA-AREQ4): the tenant's name for the breadcrumb and
 * the section tabs, the open one marked. The section's own editor (quotas,
 * keys, usage) reads the admin API itself.
 */

import { createResource, type Accessor } from 'solid-js';
import { isServer } from 'solid-js/web';

import { format, t, type Msg } from '@agent-harbor/webui-shared/l10n';

import type { AdminApi } from '../../services/admin/context';

export type TenantSection = 'quotas' | 'api-keys' | 'usage';

export interface TenantSectionTab {
  label: string;
  href: string;
  active: boolean;
}

export interface TenantSectionPageVM {
  tenantId: Accessor<string>;
  section: TenantSection;
  /** The section's name: the breadcrumb's last item. */
  sectionLabel: string;
  /** The tenant's name for the breadcrumb ("Loading..." until it arrives, "Tenant" if it fails). */
  tenantName: Accessor<string>;
  tabs: Accessor<TenantSectionTab[]>;
}

const SECTION_LABELS: Record<TenantSection, Msg> = {
  quotas: t`Quotas`,
  'api-keys': t`API Keys`,
  usage: t`Usage`,
};

export function createTenantSectionPageVM(
  api: Pick<AdminApi, 'getTenant'>,
  options: { tenantId: Accessor<string>; section: TenantSection },
): TenantSectionPageVM {
  // Read in the browser only, as the admin API client is.
  const [tenant] = createResource(
    () => (isServer ? undefined : options.tenantId()),
    async id => {
      try {
        return await api.getTenant(id);
      } catch (err) {
        console.error('Failed to fetch tenant:', err);
        return null;
      }
    },
  );
  const base = () => `/admin/tenants/${options.tenantId()}`;
  return {
    tenantId: options.tenantId,
    section: options.section,
    // A getter, so each read formats in the current locale.
    get sectionLabel() {
      return format(SECTION_LABELS[options.section]);
    },
    tenantName: () =>
      isServer || tenant.loading ? format(t`Loading...`) : (tenant()?.name ?? format(t`Tenant`)),
    tabs: () => [
      { label: format(t`Overview`), href: base(), active: false },
      ...(['quotas', 'api-keys', 'usage'] as const).map(section => ({
        label: format(SECTION_LABELS[section]),
        href: `${base()}/${section}`,
        active: section === options.section,
      })),
    ],
  };
}
