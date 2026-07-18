// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Host-side capability brokering (X2).
 *
 * The Plugin Host is where capabilities are **granted at install** and
 * **re-checked at call time**, and where tenant isolation is enforced on the
 * load/fetch/render path (Plugin-Framework.md §"Host Capabilities" / §"Trust and
 * Security Model"). This mirrors the Rust `ah_plugin_protocol::capabilities`
 * broker so producer (host) and consumer (core) agree on the contract.
 *
 * The single isolation invariant: every install is keyed by `(tenant, plugin)`.
 * A plugin enabled for tenant A has no install row under tenant B, so it can
 * never be resolved, authorized, loaded, or rendered for tenant B — isolation is
 * structural, not a filter that could be forgotten.
 */

/** The data scope a `data.read` / `timeseries` call targets. */
export type ScopeKind = 'session' | 'project' | 'global';

const ALL_SCOPES: ScopeKind[] = ['session', 'project', 'global'];

/** The capability grants a plugin was installed with, parsed from its manifest. */
export interface CapabilityGrants {
  dataRead: boolean;
  scopes: Set<ScopeKind>;
  timeseries: boolean;
  secrets: Set<string>;
  network: Set<string>;
  webhook: boolean;
  poll: boolean;
}

/** Parse grants from a manifest `capabilities` object. Missing keys → not granted. */
export function grantsFromManifest(capabilities: unknown): CapabilityGrants {
  const g: CapabilityGrants = {
    dataRead: false,
    scopes: new Set<ScopeKind>(),
    timeseries: false,
    secrets: new Set<string>(),
    network: new Set<string>(),
    webhook: false,
    poll: false,
  };
  if (!capabilities || typeof capabilities !== 'object') return g;
  const caps = capabilities as Record<string, unknown>;

  const data = caps['data'];
  if (Array.isArray(data) && data.includes('read')) {
    g.dataRead = true;
    const declared = caps['scopes'];
    const parsed = Array.isArray(declared)
      ? (declared.filter(s => ALL_SCOPES.includes(s as ScopeKind)) as ScopeKind[])
      : [];
    g.scopes = new Set(parsed.length > 0 ? parsed : ALL_SCOPES);
  }
  g.timeseries = caps['timeseries'] === true;
  g.webhook = caps['webhook'] === true;
  g.poll = caps['poll'] === true;
  if (Array.isArray(caps['secrets'])) {
    g.secrets = new Set(
      (caps['secrets'] as unknown[]).filter(s => typeof s === 'string') as string[],
    );
  }
  if (Array.isArray(caps['network'])) {
    g.network = new Set(
      (caps['network'] as unknown[]).filter(s => typeof s === 'string') as string[],
    );
  }
  return g;
}

/** The capability a call is exercising. */
export type Capability =
  | { kind: 'data.read'; scope: ScopeKind }
  | { kind: 'timeseries' }
  | { kind: 'secret'; name: string }
  | { kind: 'network'; host: string }
  | { kind: 'webhook' }
  | { kind: 'poll' };

/** A resolved call context binding a request to a tenant + plugin. */
export interface CallContext {
  tenant: string;
  plugin: string;
}

/** The outcome of an authorization check. */
export type AuthResult =
  | { ok: true; grants: CapabilityGrants }
  | {
      ok: false;
      reason: 'not-enabled-for-tenant' | 'not-granted' | 'scope-not-granted';
      detail: string;
    };

function installKey(tenant: string, plugin: string): string {
  return `${tenant}${plugin}`;
}

/**
 * The host capability broker: per-`(tenant, plugin)` grants, the `authorize`
 * choke point, and the per-tenant enablement used by the load/render path.
 */
export class CapabilityBroker {
  private readonly installs = new Map<string, CapabilityGrants>();

  /** Install (enable) a plugin for a tenant with the given grants. */
  install(tenant: string, plugin: string, grants: CapabilityGrants): void {
    this.installs.set(installKey(tenant, plugin), grants);
  }

  /** Install straight from a manifest `capabilities` object. */
  installFromManifest(tenant: string, plugin: string, capabilities: unknown): void {
    this.install(tenant, plugin, grantsFromManifest(capabilities));
  }

  /** Whether a plugin is enabled for a tenant. */
  isEnabled(tenant: string, plugin: string): boolean {
    return this.installs.has(installKey(tenant, plugin));
  }

  /**
   * Disable (uninstall) a plugin for a tenant by dropping its install row. Once
   * removed the plugin can no longer authorize any capability — enable and
   * disable are just the presence/absence of this per-`(tenant, plugin)` row.
   * Returns whether a row was actually removed.
   */
  remove(tenant: string, plugin: string): boolean {
    return this.installs.delete(installKey(tenant, plugin));
  }

  /**
   * The plugins enabled for a tenant, in stable (insertion) order. The load /
   * render path iterates ONLY these, so a plugin enabled for another tenant is
   * never even considered — no worker spawned, no frame produced, no data fetched.
   */
  enabledPlugins(tenant: string): string[] {
    const out: string[] = [];
    for (const key of this.installs.keys()) {
      const [t, p] = key.split('');
      if (t === tenant) out.push(p!);
    }
    return out;
  }

  /** The install's grants, or undefined when not enabled for the tenant. */
  grants(ctx: CallContext): CapabilityGrants | undefined {
    return this.installs.get(installKey(ctx.tenant, ctx.plugin));
  }

  /** Re-check a capability at call time against the install's grants. */
  authorize(ctx: CallContext, capability: Capability): AuthResult {
    const grants = this.grants(ctx);
    if (!grants) {
      return {
        ok: false,
        reason: 'not-enabled-for-tenant',
        detail: `plugin ${ctx.plugin} is not enabled for tenant ${ctx.tenant}`,
      };
    }
    switch (capability.kind) {
      case 'data.read':
        if (!grants.dataRead) return notGranted(ctx, 'data.read');
        if (!grants.scopes.has(capability.scope))
          return {
            ok: false,
            reason: 'scope-not-granted',
            detail: `scope ${capability.scope} not granted`,
          };
        break;
      case 'timeseries':
        if (!grants.timeseries) return notGranted(ctx, 'timeseries');
        break;
      case 'secret':
        if (!grants.secrets.has(capability.name))
          return notGranted(ctx, `secrets:${capability.name}`);
        break;
      case 'network':
        if (!grants.network.has(capability.host))
          return notGranted(ctx, `network:${capability.host}`);
        break;
      case 'webhook':
        if (!grants.webhook) return notGranted(ctx, 'webhook');
        break;
      case 'poll':
        if (!grants.poll) return notGranted(ctx, 'poll');
        break;
    }
    return { ok: true, grants };
  }
}

function notGranted(ctx: CallContext, capability: string): AuthResult {
  return {
    ok: false,
    reason: 'not-granted',
    detail: `plugin ${ctx.plugin} was not granted ${capability}`,
  };
}
