// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * X4 — Services & Composition, host (producer) side. Mirrors the Rust
 * `ah_plugin_protocol::services` verification tests: the Plugin Host resolves a
 * consumer to a registry handle over all registered providers, brokers
 * cross-plugin calls with capability + rate-limit enforcement (never
 * peer-to-peer), and keeps the provider's credential unreachable from the
 * consumer. Also exercises version negotiation + unknown-field preservation.
 */

import { describe, it, expect } from 'vitest';
import { CapabilityBroker } from '../src/capabilities.js';
import {
  ServiceHost,
  SecretStore,
  parseConsumes,
  parseProvides,
  parseServiceInterface,
  parseVersionReq,
  negotiateInterface,
  interfaceString,
  validateServiceMessages,
  type ProviderContext,
  type ProviderHandler,
  type RepoRef,
} from '../src/services.js';
import { validateMessage } from '../src/protocol.js';

/** A forge provider handler that reads its OWN secret but returns only counts. */
function forgeHandler(): ProviderHandler {
  return (ctx: ProviderContext, method: string, _args: unknown) => {
    const res = ctx.secrets.get(ctx.caps, ctx.provider, 'forge_token');
    if (!res.ok) throw new Error(`secret denied: ${res.reason}`);
    const token = res.value ?? '';
    return {
      provider: ctx.provider.plugin,
      openPrs: 3,
      authenticated: token.length > 0,
      _method: method,
    };
  };
}

describe('ServiceHost — provides/consumes registry', () => {
  it('binds a cardinality-many consumer to ALL registered providers (second appears with no consumer change)', () => {
    const caps = new CapabilityBroker();
    caps.installFromManifest('t1', 'repo-stats', { data: ['read'] });
    caps.installFromManifest('t1', 'github', {
      secrets: ['forge_token'],
      network: ['api.github.com'],
    });
    caps.installFromManifest('t1', 'gitlab', { secrets: ['forge_token'], network: ['gitlab.com'] });

    const host = new ServiceHost(caps, new SecretStore());
    const consumes = parseConsumes({
      consumes: [{ interface: 'forge.provider', version: '^1', cardinality: 'many' }],
    });
    expect(consumes[0]!.cardinality).toBe('many');
    const consumer = { tenant: 't1', plugin: 'repo-stats' };
    host.bindConsumer(consumer, consumes[0]!);

    host.registerProvider(
      { tenant: 't1', plugin: 'github' },
      { interface: parseServiceInterface('forge.provider@1.0')!, implName: 'GithubForge' },
      forgeHandler(),
    );

    let handle = host.resolve(consumer, 'forge.provider')!;
    expect(handle.cardinality).toBe('many');
    expect(handle.providers().map(p => p.plugin)).toEqual(['github']);

    // Add a second provider — no change to the consumer or its binding.
    host.registerProvider(
      { tenant: 't1', plugin: 'gitlab' },
      { interface: parseServiceInterface('forge.provider@1.2')!, implName: 'GitlabForge' },
      forgeHandler(),
      (repo: RepoRef) => repo.provider === 'gitlab',
    );

    handle = host.resolve(consumer, 'forge.provider')!;
    expect(handle.providers().map(p => p.plugin)).toEqual(['github', 'gitlab']);
    // Negotiated versions are per-pair.
    expect(interfaceString(handle.providers().find(p => p.plugin === 'gitlab')!.interface)).toBe(
      'forge.provider@1.2',
    );

    // Runtime detection filters by each provider's supportsRepo predicate.
    const ghRepo: RepoRef = { provider: 'github', owner: 'acme', name: 'core' };
    const detected = handle.detect(ghRepo).map(p => p.plugin);
    expect(detected).toContain('github'); // no predicate ⇒ supports all
    expect(detected).not.toContain('gitlab'); // predicate rejects a github repo
  });

  it('parses provides declarations', () => {
    const provides = parseProvides({
      provides: [{ interface: 'forge.provider', version: '1.2', impl: 'GithubForge' }],
    });
    expect(interfaceString(provides[0]!.interface)).toBe('forge.provider@1.2');
    expect(provides[0]!.implName).toBe('GithubForge');
  });
});

describe('ServiceHost — brokered + scoped calls', () => {
  it('routes through the host, is capability-checked + rate-limited, never peer-to-peer', () => {
    const caps = new CapabilityBroker();
    caps.installFromManifest('t1', 'repo-stats', { data: ['read'] });
    caps.installFromManifest('t1', 'not-a-consumer', { data: ['read'] });
    caps.installFromManifest('t1', 'github', { secrets: ['forge_token'] });
    const secrets = new SecretStore();
    secrets.set('t1', 'forge_token', 'ghp_live_value');

    const host = new ServiceHost(caps, secrets);
    host.bindConsumer(
      { tenant: 't1', plugin: 'repo-stats' },
      parseConsumes({
        consumes: [{ interface: 'forge.provider', version: '^1', cardinality: 'many' }],
      })[0]!,
    );
    host.registerProvider(
      { tenant: 't1', plugin: 'github' },
      { interface: parseServiceInterface('forge.provider@1.0')!, implName: 'GithubForge' },
      forgeHandler(),
    );
    host.setRateLimit('t1', 'repo-stats', 'forge.provider', { maxCalls: 2, windowSecs: 60 });

    const handle = host.resolve({ tenant: 't1', plugin: 'repo-stats' }, 'forge.provider')!;
    const args = { repo: 'acme/core' };

    const r1 = handle.invoke('github', 'listOpenPRs', args, 100);
    expect(r1.ok && (r1.value as { openPrs: number }).openPrs).toBe(3);
    const r2 = handle.invoke('github', 'listOpenPRs', args, 110);
    expect(r2.ok).toBe(true);

    // Third call in-window breaches the limit and is rejected.
    const breach = handle.invoke('github', 'listOpenPRs', args, 120);
    expect(breach.ok).toBe(false);
    if (!breach.ok) expect(breach.reason).toBe('rate-limited');

    // Window rolls over → calls flow again.
    expect(handle.invoke('github', 'listOpenPRs', args, 200).ok).toBe(true);

    // Proof of brokering: every delivered call is a logged host-mediated hop.
    const log = host.callLog();
    const delivered = log.filter(c => c.outcome === 'delivered');
    expect(delivered.length).toBe(3);
    for (const c of delivered) {
      expect(c.consumer).toBe('repo-stats');
      expect(c.provider).toBe('github');
      expect(c.consumer).not.toBe(c.provider);
      expect(c.interface).toBe('forge.provider@1.0');
    }
    expect(log.some(c => c.outcome === 'rate-limited')).toBe(true);

    // A non-consumer is refused at the boundary even though the provider exists.
    const denied = host.invoke(
      { tenant: 't1', plugin: 'not-a-consumer' },
      'github',
      'listOpenPRs',
      args,
      300,
    );
    expect(denied.ok).toBe(false);
    if (!denied.ok) expect(denied.reason).toBe('denied-not-consumed');

    // Cross-tenant consumer: no handle, and a direct call is denied (X2 isolation).
    expect(host.resolve({ tenant: 't2', plugin: 'repo-stats' }, 'forge.provider')).toBeUndefined();
    const cross = host.invoke(
      { tenant: 't2', plugin: 'repo-stats' },
      'github',
      'listOpenPRs',
      args,
      300,
    );
    expect(cross.ok).toBe(false);
    if (!cross.ok) expect(cross.reason).toBe('denied-not-enabled');
  });
});

describe('ServiceHost — credential ownership', () => {
  it('consumer gets normalized data via the broker but cannot reach the provider secret', () => {
    const caps = new CapabilityBroker();
    caps.installFromManifest('t1', 'repo-stats', { data: ['read'] }); // NO secrets grant
    caps.installFromManifest('t1', 'github', { secrets: ['forge_token'] });
    const secrets = new SecretStore();
    secrets.set('t1', 'forge_token', 'ghp_super_secret_value');

    const host = new ServiceHost(caps, secrets);
    host.bindConsumer(
      { tenant: 't1', plugin: 'repo-stats' },
      parseConsumes({
        consumes: [{ interface: 'forge.provider', version: '^1', cardinality: 'many' }],
      })[0]!,
    );
    host.registerProvider(
      { tenant: 't1', plugin: 'github' },
      { interface: parseServiceInterface('forge.provider@1.0')!, implName: 'GithubForge' },
      forgeHandler(),
    );

    const consumer = { tenant: 't1', plugin: 'repo-stats' };
    const handle = host.resolve(consumer, 'forge.provider')!;
    const res = handle.invoke('github', 'listOpenPRs', {}, 1);
    expect(res.ok).toBe(true);
    if (res.ok) {
      const value = res.value as { openPrs: number; authenticated: boolean };
      expect(value.openPrs).toBe(3);
      expect(value.authenticated).toBe(true); // provider DID hold the secret
      // The secret value never appears in the data handed back.
      expect(JSON.stringify(res.value)).not.toContain('ghp_super_secret_value');
    }

    // The consumer, lacking the grant, cannot read the provider's secret by name.
    const denied = secrets.get(caps, consumer, 'forge_token');
    expect(denied.ok).toBe(false);
    if (!denied.ok) expect(denied.reason).toBe('not-granted');

    // The provider itself owns and can read it.
    const owned = secrets.get(caps, { tenant: 't1', plugin: 'github' }, 'forge_token');
    expect(owned.ok && owned.value).toBe('ghp_super_secret_value');
  });
});

describe('service interface versioning', () => {
  it('negotiates same-major down to the lower minor and rejects cross-major', () => {
    expect(negotiateInterface({ kind: 'caret', major: 1 }, { major: 1, minor: 4 })).toEqual({
      major: 1,
      minor: 4,
    });
    expect(
      negotiateInterface({ kind: 'atLeast', major: 1, minor: 2 }, { major: 1, minor: 5 }),
    ).toEqual({
      major: 1,
      minor: 2,
    });
    expect(
      negotiateInterface({ kind: 'atLeast', major: 1, minor: 4 }, { major: 1, minor: 2 }),
    ).toBeUndefined();
    expect(negotiateInterface({ kind: 'caret', major: 1 }, { major: 2, minor: 0 })).toBeUndefined();
    expect(parseVersionReq('^1')).toEqual({ kind: 'caret', major: 1 });
  });

  it('service/invoke and service/result preserve unknown fields and validate against the shared schema', () => {
    const invoke = {
      method: 'service/invoke',
      params: {
        requestId: 'r1',
        interface: 'forge.provider@1.3',
        method: 'listOpenPRs',
        args: { repo: 'core' },
        traceparent: '00-abc', // unknown, newer-minor field
        budgetMs: 250,
      },
    };
    expect(validateMessage(invoke).valid).toBe(true);
    // Unknown fields survive (structural typing keeps them on the object).
    expect(invoke.params.traceparent).toBe('00-abc');

    const result = {
      method: 'service/result',
      params: { requestId: 'r1', value: { openPrs: 3 }, servedFromCache: true },
    };
    expect(validateMessage(result).valid).toBe(true);
    expect(validateServiceMessages([invoke, result]).every(v => v.valid)).toBe(true);
  });
});
