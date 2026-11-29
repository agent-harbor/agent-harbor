// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * X6 (JS) — marketplace install enforces protocol/interface version
 * compatibility (rejecting a plugin the host can't satisfy) and records the
 * plugin's requested capability grants, prompting for each.
 */

import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';
import { CapabilityBroker } from '../src/capabilities.js';
import {
  InstallRejected,
  commitInstall,
  disableInstall,
  hostContractV1,
  parseExtraBundle,
  planInstall,
} from '../src/marketplace.js';

function githubManifest(): Record<string, unknown> {
  return {
    id: 'github',
    version: '1.2.0',
    protocol: '1',
    provides: [{ interface: 'forge.provider', version: '1.2', impl: 'GithubForge' }],
    capabilities: { network: ['api.github.com'], secrets: ['forge_token'], webhook: true },
  };
}

describe('X6 marketplace install', () => {
  it('installs a compatible plugin and enforces its recorded grants', () => {
    const host = hostContractV1();
    const plan = planInstall(host, githubManifest());
    expect(plan.requestedCapabilities).toContain('secrets:forge_token');
    expect(plan.requestedCapabilities).toContain('network:api.github.com');
    expect(plan.requestedCapabilities).toContain('webhook');

    const broker = new CapabilityBroker();
    const prompted: string[] = [];
    commitInstall(broker, 'tenant-1', plan, c => {
      prompted.push(c);
      return true;
    });
    expect(prompted).toEqual(plan.requestedCapabilities); // every capability prompted
    expect(broker.isEnabled('tenant-1', 'github')).toBe(true);

    const ctx = { tenant: 'tenant-1', plugin: 'github' };
    expect(broker.authorize(ctx, { kind: 'secret', name: 'forge_token' }).ok).toBe(true);
    expect(broker.authorize(ctx, { kind: 'secret', name: 'stripe_key' }).ok).toBe(false);
    // A capability the manifest never requested is not granted.
    expect(broker.authorize(ctx, { kind: 'data.read', scope: 'session' }).ok).toBe(false);
  });

  it('rejects incompatible protocol and interface versions', () => {
    const host = hostContractV1();

    const futureProto = { ...githubManifest(), id: 'gh-future', protocol: '2' };
    expect(() => planInstall(host, futureProto)).toThrow(InstallRejected);
    try {
      planInstall(host, futureProto);
    } catch (e) {
      expect((e as InstallRejected).reason.kind).toBe('incompatible-protocol');
    }

    const futureIface = {
      ...githubManifest(),
      id: 'gh-v2iface',
      provides: [{ interface: 'forge.provider', version: '^2' }],
    };
    try {
      planInstall(host, futureIface);
      throw new Error('should have rejected');
    } catch (e) {
      expect((e as InstallRejected).reason.kind).toBe('incompatible-interface');
    }

    const futureMinor = { ...githubManifest(), id: 'gh-1_7', protocol: '1.7' };
    try {
      planInstall(host, futureMinor);
      throw new Error('should have rejected');
    } catch (e) {
      expect((e as InstallRejected).reason.kind).toBe('incompatible-protocol');
    }
  });

  it('aborts the install when a grant is declined; nothing recorded', () => {
    const host = hostContractV1();
    const plan = planInstall(host, githubManifest());
    const broker = new CapabilityBroker();
    expect(() => commitInstall(broker, 'tenant-1', plan, c => c !== 'secrets:forge_token')).toThrow(
      InstallRejected,
    );
    expect(broker.isEnabled('tenant-1', 'github')).toBe(false);
  });

  it('disable drops the install row so nothing authorizes', () => {
    const host = hostContractV1();
    const plan = planInstall(host, githubManifest());
    const broker = new CapabilityBroker();
    commitInstall(broker, 'tenant-1', plan, () => true);
    expect(disableInstall(broker, 'tenant-1', 'github')).toBe(true);
    expect(broker.isEnabled('tenant-1', 'github')).toBe(false);
    expect(broker.authorize({ tenant: 'tenant-1', plugin: 'github' }, { kind: 'webhook' }).ok).toBe(
      false,
    );
  });

  it('parses the real bundled hello-panel ah-extra.json', () => {
    const path = fileURLToPath(new URL('../plugins/hello-panel/ah-extra.json', import.meta.url));
    const bundle = parseExtraBundle(JSON.parse(readFileSync(path, 'utf8')));
    expect(bundle?.id).toBe('hello-panel');
    expect(bundle?.plugins).toEqual(['.']);
  });
});
