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

/**
 * The **tenancy tier** a contribution or service declares it runs in (X9b — the
 * hybrid multi-tenant execution/state model). `'tenant'` (the default, safest)
 * runs per-tenant with a tenant context and tenant-namespaced state; `'shared'`
 * runs once, tenant-agnostic, in a shared execution with NO tenant context, and
 * its output is reusable across every tenant. Mirrors the Rust `TenancyScope`.
 */
export type TenancyScope = 'shared' | 'tenant';

/**
 * Read an optional `scope` field from a manifest contribution/service entry.
 * Missing or unrecognized ⇒ `'tenant'` (the safe default), so a plugin that never
 * declares `scope` behaves exactly as it did pre-X9b.
 */
export function tenancyScopeFromManifest(entry: unknown): TenancyScope {
  if (entry && typeof entry === 'object') {
    const s = (entry as Record<string, unknown>)['scope'];
    if (s === 'shared') return 'shared';
  }
  return 'tenant';
}

/** The capability grants a plugin was installed with, parsed from its manifest. */
export interface CapabilityGrants {
  dataRead: boolean;
  scopes: Set<ScopeKind>;
  timeseries: boolean;
  secrets: Set<string>;
  network: Set<string>;
  webhook: boolean;
  poll: boolean;
  /**
   * `capabilities.sessions` contains `"read"`: read-only visibility of the
   * tenant's sessions (protocol 1.3, `sessions.read`). Granted only by that
   * explicit declaration; `data.read` never implies it.
   */
  sessionsRead: boolean;
  /**
   * `capabilities.repositories` contains `"read"`: read-only, Git-visible
   * facts of the tenant's repositories from the repository state fetcher's
   * model (protocol 1.7, `repositories.read`). Granted only by that explicit
   * declaration; nothing else implies it.
   */
  repositoriesRead: boolean;
  /**
   * `capabilities.storage` contains `"dir"`: a private directory per
   * `(tenant, plugin)` under the host's state root (PF-AREQ7,
   * specs/Plugin-Framework.md § Plugin storage). Granted only by that explicit
   * declaration; nothing else implies it.
   */
  storageDir: boolean;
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
    sessionsRead: false,
    repositoriesRead: false,
    storageDir: false,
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
  // sessions: ["read"] — its own capability, never implied by `data`.
  const sessions = caps['sessions'];
  g.sessionsRead = Array.isArray(sessions) && sessions.includes('read');
  // repositories: ["read"] — its own capability, never implied.
  const repositories = caps['repositories'];
  g.repositoriesRead = Array.isArray(repositories) && repositories.includes('read');
  // storage: ["dir"] — a private directory (PF-AREQ7), never implied.
  const storage = caps['storage'];
  g.storageDir = Array.isArray(storage) && storage.includes('dir');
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
  | { kind: 'poll' }
  | { kind: 'sessions.read' }
  | { kind: 'repositories.read' }
  | { kind: 'storage.dir' };

/**
 * A resolved call context binding a request to a **tier** and a plugin (X9b).
 *
 * - **Tenant tier** — `tenant` is a string. The X2 context: it resolves that
 *   tenant's grants and tenant-namespaced state.
 * - **Shared tier** — `tenant` is `undefined` (see {@link sharedContext}). A
 *   shared context has no tenant, so the broker denies it every tenant-scoped
 *   capability; only tenant-agnostic egress (`network`) and shared-namespaced
 *   state are reachable.
 */
export interface CallContext {
  tenant?: string;
  plugin: string;
}

/** A **shared-tier** context with NO tenant. */
export function sharedContext(plugin: string): CallContext {
  return { plugin };
}

/** Whether a context is shared-tier (has no tenant). */
export function isShared(ctx: CallContext): boolean {
  return ctx.tenant === undefined;
}

/** The outcome of an authorization check. */
export type AuthResult =
  | { ok: true; grants: CapabilityGrants }
  | {
      ok: false;
      reason:
        | 'not-enabled-for-tenant'
        | 'not-granted'
        | 'scope-not-granted'
        | 'shared-denied-tenant-resource'
        | 'shared-not-enabled';
      detail: string;
    };

/**
 * Whether a capability's backing resource is **tenant-keyed** — i.e. it resolves
 * `(tenant, plugin, …)` state and therefore needs a tenant to key by. Every
 * capability is tenant-scoped except `network` (allow-listed egress carries no
 * tenant credential). A shared context is denied every tenant-scoped capability.
 */
function isTenantScoped(capability: Capability): boolean {
  return capability.kind !== 'network';
}

function capabilityLabel(capability: Capability): string {
  switch (capability.kind) {
    case 'data.read':
      return `data.read:${capability.scope}`;
    case 'timeseries':
      return 'timeseries';
    case 'secret':
      return `secrets:${capability.name}`;
    case 'network':
      return `network:${capability.host}`;
    case 'webhook':
      return 'webhook';
    case 'poll':
      return 'poll';
    case 'sessions.read':
      return 'sessions.read';
    case 'repositories.read':
      return 'repositories.read';
    case 'storage.dir':
      return 'storage.dir';
  }
}

function installKey(tenant: string, plugin: string): string {
  return `${tenant}${plugin}`;
}

/**
 * The host capability broker: per-`(tenant, plugin)` grants, the `authorize`
 * choke point, and the per-tenant enablement used by the load/render path.
 *
 * X9b adds a **shared tier**: shared installs are keyed by plugin only (no
 * tenant), and {@link authorize} denies a shared context every tenant-scoped
 * capability structurally — a shared execution has no tenant to key by.
 */
export class CapabilityBroker {
  private readonly installs = new Map<string, CapabilityGrants>();
  /** Shared-tier installs, keyed by plugin only (no tenant). */
  private readonly sharedInstalls = new Map<string, CapabilityGrants>();

  /** Install (enable) a plugin for a tenant with the given grants. */
  install(tenant: string, plugin: string, grants: CapabilityGrants): void {
    this.installs.set(installKey(tenant, plugin), grants);
  }

  /** Install straight from a manifest `capabilities` object. */
  installFromManifest(tenant: string, plugin: string, capabilities: unknown): void {
    this.install(tenant, plugin, grantsFromManifest(capabilities));
  }

  /**
   * Install a plugin's **shared-tier** grants (keyed by plugin only). Even a
   * shared install carrying tenant-scoped grants can never exercise them:
   * {@link authorize} denies every tenant-scoped capability to a shared context
   * regardless of its grants — the shared tier's tenant-blindness is structural.
   */
  installShared(plugin: string, grants: CapabilityGrants): void {
    this.sharedInstalls.set(plugin, grants);
  }

  /** Install shared-tier grants straight from a manifest `capabilities` object. */
  installSharedFromManifest(plugin: string, capabilities: unknown): void {
    this.installShared(plugin, grantsFromManifest(capabilities));
  }

  /** Whether a plugin is enabled in the shared tier. */
  isSharedEnabled(plugin: string): boolean {
    return this.sharedInstalls.has(plugin);
  }

  /** Uninstall a plugin's shared-tier install. Returns whether a row was removed. */
  removeShared(plugin: string): boolean {
    return this.sharedInstalls.delete(plugin);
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

  /**
   * The install's grants for a context: the `(tenant, plugin)` install for a
   * tenant context, or the shared install (keyed by plugin) for a shared context.
   * Undefined when not enabled in that tier.
   */
  grants(ctx: CallContext): CapabilityGrants | undefined {
    if (ctx.tenant === undefined) return this.sharedInstalls.get(ctx.plugin);
    return this.installs.get(installKey(ctx.tenant, ctx.plugin));
  }

  /**
   * Re-check a capability at call time against the install's grants.
   *
   * **Shared-tier structural denial (X9b):** a shared context (no tenant) is
   * refused every tenant-scoped capability *before* any grant is consulted —
   * there is no tenant to key the resource by. Only tenant-agnostic egress
   * (`network`) is reachable from a shared context. A tenant context keeps the
   * exact X2 behavior.
   */
  authorize(ctx: CallContext, capability: Capability): AuthResult {
    if (ctx.tenant === undefined && isTenantScoped(capability)) {
      return {
        ok: false,
        reason: 'shared-denied-tenant-resource',
        detail: `shared-tier plugin ${ctx.plugin} cannot access tenant-scoped resource ${capabilityLabel(
          capability,
        )} (a shared execution has no tenant to key by)`,
      };
    }
    const grants = this.grants(ctx);
    if (!grants) {
      if (ctx.tenant === undefined) {
        return {
          ok: false,
          reason: 'shared-not-enabled',
          detail: `plugin ${ctx.plugin} is not enabled in the shared tier`,
        };
      }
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
      case 'sessions.read':
        if (!grants.sessionsRead) return notGranted(ctx, 'sessions.read');
        break;
      case 'repositories.read':
        if (!grants.repositoriesRead) return notGranted(ctx, 'repositories.read');
        break;
      case 'storage.dir':
        if (!grants.storageDir) return notGranted(ctx, 'storage.dir');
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
