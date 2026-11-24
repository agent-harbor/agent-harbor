// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * X6 — Extras marketplace packaging, host side. Mirrors the Rust
 * `ah_plugin_protocol::marketplace` so producer (host) and consumer (core) agree
 * on the install contract.
 *
 * Installing a plugin is gated on two things
 * (`specs/Plugin-Framework.md` §"V1 Contract Freeze" / §"Packaging"):
 *
 * 1. **Version compatibility.** A plugin declares the protocol version it was
 *    built against and the service interfaces it `provides`/`consumes`. If the
 *    plugin needs a protocol major the host does not speak, a minor newer than
 *    the host's, or a *known* interface at a major/minor the host cannot broker,
 *    the install is **rejected** and the plugin is never enabled.
 * 2. **Capability grants.** The requested capabilities are surfaced for an
 *    explicit grant decision; only an approved install is recorded into the
 *    {@link CapabilityBroker}. Declining aborts the install.
 *
 * Enable/disable are the presence/absence of a `(tenant, plugin)` install row.
 */

import { CapabilityBroker, grantsFromManifest, type CapabilityGrants } from './capabilities.js';
import { validateOptionDecls } from './plugin-options.js';
import { PROTOCOL_MAJOR, PROTOCOL_MINOR } from './protocol.js';
import {
  parseInterfaceVersion,
  parseVersionReq,
  reqMatches,
  type InterfaceVersion,
} from './services.js';

/** What a host build can satisfy at install time. */
export interface HostContract {
  protocolMajor: number;
  protocolMinor: number;
  /** Host-brokered interfaces: name → highest version the host can broker. */
  interfaces: Record<string, InterfaceVersion>;
}

/** The frozen v1 host contract. */
export function hostContractV1(): HostContract {
  return {
    protocolMajor: PROTOCOL_MAJOR,
    protocolMinor: PROTOCOL_MINOR,
    interfaces: {
      'forge.provider': { major: 1, minor: 2 },
      'ci.provider': { major: 1, minor: 0 },
    },
  };
}

/** Why an install was rejected. */
export type InstallError =
  | { kind: 'incompatible-protocol'; plugin: string; required: string; host: string }
  | {
      kind: 'incompatible-interface';
      plugin: string;
      interface: string;
      required: string;
      host: string;
    }
  | { kind: 'malformed-manifest' }
  /** The manifest's `options` declaration is invalid; each error names the option. */
  | { kind: 'invalid-options'; plugin: string; errors: string[] }
  | { kind: 'capability-denied'; plugin: string; capability: string };

export class InstallRejected extends Error {
  constructor(readonly reason: InstallError) {
    super(JSON.stringify(reason));
    this.name = 'InstallRejected';
  }
}

/** An install plan: the grants to record and the capabilities to prompt for. */
export interface InstallPlan {
  pluginId: string;
  requestedCapabilities: string[];
  grants: CapabilityGrants;
}

/** The parsed extra bundle (`ah-extra.json`). */
export interface ExtraBundle {
  id: string;
  version: string;
  plugins: string[];
  agentSkills: string[];
  assets: string[];
}

/** Parse an `ah-extra.json` value. */
export function parseExtraBundle(extra: unknown): ExtraBundle | undefined {
  if (!extra || typeof extra !== 'object') return undefined;
  const e = extra as Record<string, unknown>;
  if (typeof e['id'] !== 'string') return undefined;
  const parts = (e['parts'] as Record<string, unknown> | undefined) ?? {};
  const list = (key: string): string[] => {
    const v = parts[key];
    return Array.isArray(v) ? (v.filter(x => typeof x === 'string') as string[]) : [];
  };
  return {
    id: e['id'],
    version: typeof e['version'] === 'string' ? e['version'] : '0.0.0',
    plugins: list('plugins'),
    agentSkills: list('agentSkills'),
    assets: list('assets'),
  };
}

/** The requested capabilities of a manifest, as stable grant-prompt labels. */
export function requestedCapabilities(caps: unknown): string[] {
  const out: string[] = [];
  if (!caps || typeof caps !== 'object') return out;
  const c = caps as Record<string, unknown>;
  if (Array.isArray(c['data']) && (c['data'] as unknown[]).includes('read')) out.push('data.read');
  if (c['timeseries'] === true) out.push('timeseries');
  if (Array.isArray(c['secrets'])) {
    for (const s of c['secrets'] as unknown[]) if (typeof s === 'string') out.push(`secrets:${s}`);
  }
  if (Array.isArray(c['network'])) {
    for (const h of c['network'] as unknown[]) if (typeof h === 'string') out.push(`network:${h}`);
  }
  if (c['webhook'] === true) out.push('webhook');
  if (c['poll'] === true) out.push('poll');
  // Protocol 1.3: read-only visibility of the tenant's sessions, prompted for on
  // its own (never folded into `data.read`).
  if (Array.isArray(c['sessions']) && (c['sessions'] as unknown[]).includes('read')) {
    out.push('sessions.read');
  }
  return out;
}

function requiredProtocol(manifest: Record<string, unknown>, host: HostContract): InterfaceVersion {
  const p = manifest['protocol'];
  if (typeof p === 'string') {
    return parseInterfaceVersion(p) ?? { major: host.protocolMajor, minor: 0 };
  }
  return { major: host.protocolMajor, minor: 0 };
}

/**
 * Build an install plan for a plugin manifest against a host contract, running
 * every version-compatibility check. Throws {@link InstallRejected} on any
 * incompatibility (the plugin is never enabled); on success surfaces the
 * requested capabilities for a grant decision.
 */
export function planInstall(host: HostContract, manifest: unknown): InstallPlan {
  if (!manifest || typeof manifest !== 'object') {
    throw new InstallRejected({ kind: 'malformed-manifest' });
  }
  const m = manifest as Record<string, unknown>;
  const pluginId = m['id'];
  if (typeof pluginId !== 'string') throw new InstallRejected({ kind: 'malformed-manifest' });

  // Protocol: same major, host minor ≥ required minor.
  const req = requiredProtocol(m, host);
  if (req.major !== host.protocolMajor || host.protocolMinor < req.minor) {
    throw new InstallRejected({
      kind: 'incompatible-protocol',
      plugin: pluginId,
      required: `${req.major}.${req.minor}`,
      host: `${host.protocolMajor}.${host.protocolMinor}`,
    });
  }

  // Every consumed/provided interface known to the host must be satisfiable.
  for (const key of ['consumes', 'provides'] as const) {
    const arr = m[key];
    if (!Array.isArray(arr)) continue;
    for (const entry of arr as Array<Record<string, unknown>>) {
      const iface = entry['interface'];
      if (typeof iface !== 'string') continue;
      const hostVer = host.interfaces[iface];
      if (!hostVer) continue; // plugin-defined / unknown interface: not host-gated
      const versionStr = typeof entry['version'] === 'string' ? (entry['version'] as string) : '^1';
      const vr = parseVersionReq(versionStr);
      if (!vr || !reqMatches(vr, hostVer)) {
        throw new InstallRejected({
          kind: 'incompatible-interface',
          plugin: pluginId,
          interface: iface,
          required: versionStr,
          host: `${hostVer.major}.${hostVer.minor}`,
        });
      }
    }
  }

  // The declared options must be valid (protocol 1.2): an unknown type,
  // `secret-ref`, a duplicate key or a default invalid for its type rejects the
  // install, as `plan_install` does in Rust.
  const optionErrors = validateOptionDecls(pluginId, m);
  if (optionErrors.length > 0) {
    throw new InstallRejected({ kind: 'invalid-options', plugin: pluginId, errors: optionErrors });
  }

  const caps = m['capabilities'];
  return {
    pluginId,
    requestedCapabilities: requestedCapabilities(caps),
    grants: grantsFromManifest(caps),
  };
}

/**
 * Commit a compatible install for a tenant, prompting for each requested
 * capability via `approve`. Declining **any** capability aborts the install and
 * records nothing. On full approval the grants are snapshotted into the broker.
 */
export function commitInstall(
  broker: CapabilityBroker,
  tenant: string,
  plan: InstallPlan,
  approve: (capability: string) => boolean,
): void {
  for (const capability of plan.requestedCapabilities) {
    if (!approve(capability)) {
      throw new InstallRejected({ kind: 'capability-denied', plugin: plan.pluginId, capability });
    }
  }
  broker.install(tenant, plan.pluginId, plan.grants);
}

/** Disable (uninstall) a plugin for a tenant. Returns whether a row was removed. */
export function disableInstall(broker: CapabilityBroker, tenant: string, plugin: string): boolean {
  return broker.remove(tenant, plugin);
}
