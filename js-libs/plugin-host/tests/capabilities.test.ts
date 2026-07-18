// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Host-side capability brokering + tenant isolation (X2). The host is where
 * grants are installed and re-checked and where a plugin enabled for tenant A is
 * never loaded/fetched for tenant B. Mirrors the Rust
 * `ah_plugin_protocol::capabilities` tests.
 */

import { describe, it, expect } from 'vitest';
import { CapabilityBroker, grantsFromManifest } from '../src/capabilities.js';

describe('CapabilityBroker', () => {
  it('parses manifest grants (data scopes, timeseries, secrets, webhook, poll)', () => {
    const g = grantsFromManifest({
      data: ['read'],
      scopes: ['session', 'project'],
      timeseries: true,
      secrets: ['github_token'],
      network: ['api.github.com'],
      webhook: true,
      poll: true,
    });
    expect(g.dataRead).toBe(true);
    expect([...g.scopes].sort()).toEqual(['project', 'session']);
    expect(g.timeseries).toBe(true);
    expect(g.secrets.has('github_token')).toBe(true);
    expect(g.network.has('api.github.com')).toBe(true);
    expect(g.webhook).toBe(true);
    expect(g.poll).toBe(true);
  });

  it('data.read without explicit scopes grants all three tabs', () => {
    const g = grantsFromManifest({ data: ['read'] });
    expect([...g.scopes].sort()).toEqual(['global', 'project', 'session']);
  });

  it('re-checks capability + scope at call time', () => {
    const broker = new CapabilityBroker();
    broker.installFromManifest('t1', 'repo-stats', {
      data: ['read'],
      scopes: ['project'],
      timeseries: true,
    });
    const ctx = { tenant: 't1', plugin: 'repo-stats' };
    expect(broker.authorize(ctx, { kind: 'data.read', scope: 'project' }).ok).toBe(true);
    const denied = broker.authorize(ctx, { kind: 'data.read', scope: 'global' });
    expect(denied.ok).toBe(false);
    if (!denied.ok) expect(denied.reason).toBe('scope-not-granted');
  });

  it('denies a secret without the grant', () => {
    const broker = new CapabilityBroker();
    broker.installFromManifest('t1', 'consumer', { data: ['read'] });
    const res = broker.authorize(
      { tenant: 't1', plugin: 'consumer' },
      { kind: 'secret', name: 'github_token' },
    );
    expect(res.ok).toBe(false);
    if (!res.ok) expect(res.reason).toBe('not-granted');
  });

  it('isolates tenants: a plugin enabled for A is never enabled/authorized for B', () => {
    const broker = new CapabilityBroker();
    broker.installFromManifest('tenant-a', 'repo-stats', { data: ['read'], timeseries: true });
    broker.installFromManifest('tenant-b', 'other-plugin', { data: ['read'] });

    // Enablement is per tenant.
    expect(broker.enabledPlugins('tenant-a')).toEqual(['repo-stats']);
    expect(broker.enabledPlugins('tenant-b')).toEqual(['other-plugin']);
    expect(broker.isEnabled('tenant-b', 'repo-stats')).toBe(false);

    // A tenant-B context naming repo-stats (enabled only for A) is refused —
    // structurally, because there is no install row for (tenant-b, repo-stats).
    const cross = broker.authorize(
      { tenant: 'tenant-b', plugin: 'repo-stats' },
      { kind: 'data.read', scope: 'global' },
    );
    expect(cross.ok).toBe(false);
    if (!cross.ok) expect(cross.reason).toBe('not-enabled-for-tenant');

    // The render/load path iterates only tenant B's plugins → repo-stats absent.
    expect(broker.enabledPlugins('tenant-b')).not.toContain('repo-stats');
  });
});
