// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * X9b-1 — the hybrid multi-tenant execution/state model, host (producer) side.
 * Mirrors the Rust `ah_plugin_protocol::scope_model` tests so both sides enforce
 * the shared/tenant tiers identically:
 *
 * 1. a shared-scope service/contribution runs ONCE, with no tenant, and its single
 *    result is reused across tenants;
 * 2. a shared context is DENIED tenant secrets / `data.read` / tenant timeseries at
 *    the `CapabilityBroker` (structural — no tenant to key by), while a tenant
 *    context reads its own;
 * 3. tenant-tier state is isolated across tenants; shared-tier state is common.
 */

import { describe, it, expect } from 'vitest';
import { CapabilityBroker, sharedContext, type Capability } from '../src/capabilities.js';
import { HostStateStore, planExecutions, scopedUnits } from '../src/scope.js';
import { parseProvidesScoped } from '../src/services.js';

// ===========================================================================
// 1. Shared-scope work runs once, with no tenant, and serves every tenant.
// ===========================================================================

describe('shared tier runs once without a tenant context', () => {
  it('runs a shared-scope service a single time and reuses the result across tenants', () => {
    // The manifest declares a SHARED-scope service (a forge public-metadata cache).
    const manifest = {
      id: 'forge',
      provides: [
        {
          interface: 'forge.metadata',
          version: '1.0',
          impl: 'PublicMetaCache',
          scope: 'shared',
        },
      ],
    };
    const scoped = parseProvidesScoped(manifest);
    expect(scoped).toHaveLength(1);
    expect(scoped[0]!.scope).toBe('shared');

    // The host plans executions across TWO tenants: the shared-scope service must
    // produce exactly ONE shared execution (no tenant), not one per tenant.
    const executions = planExecutions('forge', manifest, ['tenant-a', 'tenant-b']);
    const sharedExecs = executions.filter(e => e.ctx.tenant === undefined);
    expect(sharedExecs).toHaveLength(1);
    expect(sharedExecs[0]!.ctx.tenant).toBeUndefined();
    expect(sharedExecs[0]!.units.map(u => u.id)).toEqual(['forge.metadata']);

    // Run the single shared execution: a counter proves it runs exactly once.
    let computations = 0;
    const state = new HostStateStore();
    for (const exec of sharedExecs) {
      computations += 1;
      state.write(exec.ctx, 'public_meta', { defaultBranch: 'main', stars: 128 });
    }

    // Two different tenants consume the SAME shared computation.
    const tenantA = { tenant: 'tenant-a', plugin: 'forge' };
    const tenantB = { tenant: 'tenant-b', plugin: 'forge' };
    const seenByA = state.read(tenantA, 'public_meta');
    const seenByB = state.read(tenantB, 'public_meta');

    expect(computations).toBe(1); // one computation served every tenant
    expect(seenByA).toEqual({ defaultBranch: 'main', stars: 128 });
    expect(seenByB).toEqual(seenByA); // tenant B reuses the very same output
    expect(state.readShared('forge', 'public_meta')).toEqual({
      defaultBranch: 'main',
      stars: 128,
    });
  });

  it('plans one shared execution + one tenant execution per tenant for mixed scopes', () => {
    const manifest = {
      id: 'forge',
      contributes: {
        panels: [
          { id: 'catalog', scope: 'shared' },
          { id: 'my-prs' }, // default: tenant
        ],
      },
    };
    const units = scopedUnits(manifest);
    expect(units.find(u => u.id === 'catalog')!.scope).toBe('shared');
    expect(units.find(u => u.id === 'my-prs')!.scope).toBe('tenant');

    const executions = planExecutions('forge', manifest, ['a', 'b']);
    // 1 shared execution (catalog) + 2 tenant executions (my-prs for a and b).
    expect(executions.filter(e => e.ctx.tenant === undefined)).toHaveLength(1);
    expect(executions.filter(e => e.ctx.tenant === 'a')).toHaveLength(1);
    expect(executions.filter(e => e.ctx.tenant === 'b')).toHaveLength(1);
  });
});

// ===========================================================================
// 2. Shared tier cannot read tenant secrets / data / tenant timeseries.
// ===========================================================================

describe('shared tier cannot read tenant-scoped resources', () => {
  it('denies a shared context every tenant-scoped capability; allows a tenant its own', () => {
    const broker = new CapabilityBroker();
    // Tenant install grants everything.
    broker.installFromManifest('tenant-a', 'forge', {
      data: ['read'],
      timeseries: true,
      secrets: ['forge_token'],
    });
    // The SHARED install even grants the same tenant-scoped caps — to prove the
    // denial is structural (no tenant to key by), not grant-driven.
    broker.installSharedFromManifest('forge', {
      data: ['read'],
      timeseries: true,
      secrets: ['forge_token'],
    });

    const shared = sharedContext('forge');
    const tenant = { tenant: 'tenant-a', plugin: 'forge' };

    const tenantScoped: Capability[] = [
      { kind: 'secret', name: 'forge_token' },
      { kind: 'data.read', scope: 'global' },
      { kind: 'timeseries' },
    ];
    for (const cap of tenantScoped) {
      const denied = broker.authorize(shared, cap);
      expect(denied.ok).toBe(false);
      if (!denied.ok) expect(denied.reason).toBe('shared-denied-tenant-resource');
      // The tenant context is authorized for the very same capability.
      expect(broker.authorize(tenant, cap).ok).toBe(true);
    }

    // A tenant-agnostic capability (network egress) IS reachable from the shared
    // tier when granted — the shared tier still does useful public work.
    const broker2 = new CapabilityBroker();
    broker2.installSharedFromManifest('forge', { network: ['api.github.com'] });
    expect(broker2.authorize(shared, { kind: 'network', host: 'api.github.com' }).ok).toBe(true);
  });
});

// ===========================================================================
// 3. Tenant-tier state is isolated across tenants; shared-tier state is common.
// ===========================================================================

describe('tenant-tier state isolation with a common shared tier', () => {
  it('keeps tenant state private per tenant while shared state is common', () => {
    const state = new HostStateStore();
    const ctxA = { tenant: 'tenant-a', plugin: 'forge' };
    const ctxB = { tenant: 'tenant-b', plugin: 'forge' };
    const shared = sharedContext('forge');

    // Each tenant writes its own private note; the shared tier writes once.
    state.write(ctxA, 'note', 'a-only');
    state.write(ctxB, 'note', 'b-only');
    state.write(shared, 'catalog', ['gh', 'gl']);

    // Tenant state is isolated per tenant.
    expect(state.readOwn(ctxA, 'note')).toBe('a-only');
    expect(state.readOwn(ctxB, 'note')).toBe('b-only');
    expect(state.read(ctxB, 'note')).not.toBe('a-only');
    expect(state.readTenant('tenant-a', 'forge', 'note')).toBe('a-only');

    // Shared state is common to every tenant (tenant-over-shared read fallback).
    expect(state.read(ctxA, 'catalog')).toEqual(['gh', 'gl']);
    expect(state.read(ctxB, 'catalog')).toEqual(['gh', 'gl']);

    // A tenant cannot write the shared partition through its tenant context: its
    // write lands in its own tenant namespace, leaving the shared one untouched.
    state.write(ctxA, 'catalog', ['tampered']);
    expect(state.readShared('forge', 'catalog')).toEqual(['gh', 'gl']);
    expect(state.read(ctxB, 'catalog')).toEqual(['gh', 'gl']);

    // A shared context sees only shared state — never any tenant's.
    expect(state.read(shared, 'note')).toBeUndefined();
  });
});
