/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A tenant's section pages: the breadcrumb names the tenant once it is read,
 * and the tabs mark the open section.
 */

import { createRoot } from 'solid-js';
import { describe, expect, it, vi } from 'vitest';

import { STAND_IN_TENANTS, createStandInAdminApi } from '../../../stand-ins/admin';
import { createTenantSectionPageVM } from '../tenant-section-page-vm';

const ACME = STAND_IN_TENANTS.tenants[0]!;

describe('a tenant section page', () => {
  it('names the tenant and marks its tab', async () => {
    await createRoot(async dispose => {
      const vm = createTenantSectionPageVM(createStandInAdminApi(), {
        tenantId: () => ACME.id,
        section: 'quotas',
      });
      expect(vm.tenantName()).toBe('Loading...');
      await vi.waitFor(() => expect(vm.tenantName()).toBe(ACME.name));
      expect(vm.sectionLabel).toBe('Quotas');
      expect(vm.tabs().map(t => [t.label, t.href, t.active])).toEqual([
        ['Overview', `/admin/tenants/${ACME.id}`, false],
        ['Quotas', `/admin/tenants/${ACME.id}/quotas`, true],
        ['API Keys', `/admin/tenants/${ACME.id}/api-keys`, false],
        ['Usage', `/admin/tenants/${ACME.id}/usage`, false],
      ]);
      dispose();
    });
  });

  it('falls back to "Tenant" when the tenant cannot be read', async () => {
    await createRoot(async dispose => {
      vi.spyOn(console, 'error').mockImplementation(() => undefined);
      const vm = createTenantSectionPageVM(createStandInAdminApi(), {
        tenantId: () => 'no-such-tenant',
        section: 'usage',
      });
      await vi.waitFor(() => expect(vm.tenantName()).toBe('Tenant'));
      dispose();
    });
  });
});
