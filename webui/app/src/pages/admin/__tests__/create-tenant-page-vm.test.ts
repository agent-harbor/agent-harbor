/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The create-tenant page: the slug follows the name until edited, the form
 * is validated before it is sent, a created tenant opens, a taken slug is
 * named.
 */

import { createRoot } from 'solid-js';
import { describe, expect, it, vi } from 'vitest';

import { createStandInAdminApi } from '../../../stand-ins/admin';
import { createCreateTenantPageVM, validateTenant } from '../create-tenant-page-vm';

function vmWith(navigate = vi.fn()) {
  return createRoot(() => createCreateTenantPageVM(createStandInAdminApi(), { navigate }));
}

describe('the create-tenant page', () => {
  it('suggests the slug from the name until the slug is edited', () => {
    const vm = vmWith();
    vm.setName('Wayne Enterprises');
    expect(vm.slug()).toBe('wayne-enterprises');
    vm.setSlug('Wayne');
    vm.setName('Wayne Enterprises Inc');
    expect(vm.slug()).toBe('wayne');
  });

  it('validates before sending', () => {
    expect(validateTenant('', 'x')).toBe('Name is required');
    expect(validateTenant('A', '')).toBe('Slug is required');
    expect(validateTenant('A', '1abc')).toMatch(/must start with a letter/);
    expect(validateTenant('A', 'abc-')).toMatch(/not end with a hyphen/);
    expect(validateTenant('A', 'a')).toBeNull();
  });

  it('opens the created tenant', async () => {
    const navigate = vi.fn();
    const vm = vmWith(navigate);
    vm.setName('Wayne Enterprises');
    await vm.submit();
    expect(vm.error()).toBeNull();
    expect(navigate).toHaveBeenCalledWith(expect.stringMatching(/^\/admin\/tenants\/tenant-/));
  });

  it('names a slug that is taken', async () => {
    vi.spyOn(console, 'error').mockImplementation(() => undefined);
    const navigate = vi.fn();
    const vm = vmWith(navigate);
    vm.setName('Acme Corp');
    await vm.submit();
    expect(vm.error()).toBe('A tenant with slug "acme-corp" already exists');
    expect(navigate).not.toHaveBeenCalled();
  });
});
