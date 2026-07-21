// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Services & composition — the host-brokered service registry + broker (X4),
 * producer (host) side. Mirrors the Rust `ah_plugin_protocol::services` so
 * producer (host) and consumer (core) agree on the contract.
 *
 * The Plugin Host is where services are actually brokered (see
 * `specs/Public/Plugin-Framework.md` §"Services and Composition"): a plugin
 * `provides` a versioned interface implementation; another `consumes` it with a
 * cardinality. At load the host resolves each consumer to the registered
 * providers and hands back a **registry handle** (`forges.detect(repo) →
 * [provider…]`), the plugin-layer analog of the Rust core's `ProviderRegistry`.
 *
 * Two properties are enforced **at the host boundary**:
 * - **Brokering.** Cross-plugin calls go through {@link ServiceHost.invoke} /
 *   the {@link RegistryHandle}, never peer-to-peer, and are capability-checked +
 *   rate-limited before dispatch. A {@link ProviderRef} carries only identity —
 *   no callable — so there is structurally no peer path. Every call is recorded
 *   in the host audit log, the observable proof of mediation.
 * - **Credential ownership.** A provider handler runs in the PROVIDER's context,
 *   so only it can read the provider's secrets; the consumer receives only the
 *   normalized result and, lacking the grant, cannot read the secret by name.
 *
 * Interfaces are versioned with additive-minor discipline; unknown fields on the
 * `service/invoke` / `service/result` wire are preserved, not rejected.
 */

import {
  CapabilityBroker,
  type CallContext,
  type TenancyScope,
  tenancyScopeFromManifest,
} from './capabilities.js';
import { validateMessage, type Message } from './protocol.js';

// ---------------------------------------------------------------------------
// Versioned interfaces + negotiation.
// ---------------------------------------------------------------------------

export interface InterfaceVersion {
  major: number;
  minor: number;
}

/** Parse `major[.minor]`; a bare major means minor 0. */
export function parseInterfaceVersion(s: string): InterfaceVersion | undefined {
  const parts = s.trim().split('.');
  const major = Number.parseInt(parts[0] ?? '', 10);
  if (Number.isNaN(major)) return undefined;
  const minor = parts.length > 1 ? Number.parseInt(parts[1] ?? '', 10) : 0;
  if (Number.isNaN(minor)) return undefined;
  return { major, minor };
}

export function versionString(v: InterfaceVersion): string {
  return `${v.major}.${v.minor}`;
}

/** A named, versioned service interface, e.g. `forge.provider@1.2`. */
export interface ServiceInterface {
  name: string;
  version: InterfaceVersion;
}

/** Parse `name@major[.minor]`; a bare name defaults to `1.0`. */
export function parseServiceInterface(s: string): ServiceInterface | undefined {
  const at = s.indexOf('@');
  if (at < 0) return { name: s.trim(), version: { major: 1, minor: 0 } };
  const name = s.slice(0, at).trim();
  const version = parseInterfaceVersion(s.slice(at + 1));
  if (!version) return undefined;
  return { name, version };
}

export function interfaceString(i: ServiceInterface): string {
  return `${i.name}@${versionString(i.version)}`;
}

/** A consumer's version requirement. */
export type VersionReq =
  | { kind: 'caret'; major: number } // ^N — any minor of major N
  | { kind: 'atLeast'; major: number; minor: number }; // N.M — major N, minor ≥ M

export function parseVersionReq(s: string): VersionReq | undefined {
  const trimmed = s.trim();
  if (trimmed.startsWith('^')) {
    const v = parseInterfaceVersion(trimmed.slice(1));
    return v ? { kind: 'caret', major: v.major } : undefined;
  }
  const v = parseInterfaceVersion(trimmed);
  return v ? { kind: 'atLeast', major: v.major, minor: v.minor } : undefined;
}

export function reqMatches(req: VersionReq, provided: InterfaceVersion): boolean {
  if (req.kind === 'caret') return provided.major === req.major;
  return provided.major === req.major && provided.minor >= req.minor;
}

/**
 * Negotiate the interface version a bound pair speaks: same major required, agreed
 * minor is the lower of what each side understands (newer-minor fields preserved).
 * Returns undefined when majors are incompatible.
 */
export function negotiateInterface(
  req: VersionReq,
  provided: InterfaceVersion,
): InterfaceVersion | undefined {
  if (!reqMatches(req, provided)) return undefined;
  const minor = req.kind === 'caret' ? provided.minor : Math.min(provided.minor, req.minor);
  return { major: provided.major, minor };
}

export type Cardinality = 'one' | 'many';

// ---------------------------------------------------------------------------
// Manifest provides/consumes parsing.
// ---------------------------------------------------------------------------

export interface ConsumeRequirement {
  interface: string;
  req: VersionReq;
  cardinality: Cardinality;
}

export interface ProvideDeclaration {
  interface: ServiceInterface;
  implName: string;
}

export function parseConsumes(manifest: unknown): ConsumeRequirement[] {
  const consumes = (manifest as Record<string, unknown>)?.['consumes'];
  if (!Array.isArray(consumes)) return [];
  const out: ConsumeRequirement[] = [];
  for (const raw of consumes) {
    const e = raw as Record<string, unknown>;
    const iface = typeof e['interface'] === 'string' ? (e['interface'] as string) : undefined;
    if (!iface) continue;
    const req = parseVersionReq(typeof e['version'] === 'string' ? (e['version'] as string) : '^1');
    if (!req) continue;
    const card = e['cardinality'] === 'one' ? 'one' : 'many';
    out.push({ interface: iface, req, cardinality: card });
  }
  return out;
}

export function parseProvides(manifest: unknown): ProvideDeclaration[] {
  const provides = (manifest as Record<string, unknown>)?.['provides'];
  if (!Array.isArray(provides)) return [];
  const out: ProvideDeclaration[] = [];
  for (const raw of provides) {
    const e = raw as Record<string, unknown>;
    const name = typeof e['interface'] === 'string' ? (e['interface'] as string) : undefined;
    if (!name) continue;
    const version = typeof e['version'] === 'string' ? (e['version'] as string) : '1.0';
    const iface = parseServiceInterface(`${name}@${version}`);
    if (!iface) continue;
    const implName = typeof e['impl'] === 'string' ? (e['impl'] as string) : name;
    out.push({ interface: iface, implName });
  }
  return out;
}

/** A `provides`/`consumes` entry paired with its declared tenancy scope (X9b). */
export interface ScopedProvide {
  decl: ProvideDeclaration;
  scope: TenancyScope;
}
export interface ScopedConsume {
  req: ConsumeRequirement;
  scope: TenancyScope;
}

/**
 * Parse `provides` entries with their optional per-service `scope` field
 * (`'shared'` | `'tenant'`; default `'tenant'`). Additive over
 * {@link parseProvides}: a manifest that never sets `scope` yields every service
 * at `'tenant'`, exactly as before.
 */
export function parseProvidesScoped(manifest: unknown): ScopedProvide[] {
  const provides = (manifest as Record<string, unknown>)?.['provides'];
  if (!Array.isArray(provides)) return [];
  const out: ScopedProvide[] = [];
  for (const raw of provides) {
    const e = raw as Record<string, unknown>;
    const name = typeof e['interface'] === 'string' ? (e['interface'] as string) : undefined;
    if (!name) continue;
    const version = typeof e['version'] === 'string' ? (e['version'] as string) : '1.0';
    const iface = parseServiceInterface(`${name}@${version}`);
    if (!iface) continue;
    const implName = typeof e['impl'] === 'string' ? (e['impl'] as string) : name;
    out.push({ decl: { interface: iface, implName }, scope: tenancyScopeFromManifest(raw) });
  }
  return out;
}

/** Parse `consumes` entries with their optional per-service `scope`. */
export function parseConsumesScoped(manifest: unknown): ScopedConsume[] {
  const consumes = (manifest as Record<string, unknown>)?.['consumes'];
  if (!Array.isArray(consumes)) return [];
  const out: ScopedConsume[] = [];
  for (const raw of consumes) {
    const e = raw as Record<string, unknown>;
    const iface = typeof e['interface'] === 'string' ? (e['interface'] as string) : undefined;
    if (!iface) continue;
    const req = parseVersionReq(typeof e['version'] === 'string' ? (e['version'] as string) : '^1');
    if (!req) continue;
    const card = e['cardinality'] === 'one' ? 'one' : 'many';
    out.push({
      req: { interface: iface, req, cardinality: card },
      scope: tenancyScopeFromManifest(raw),
    });
  }
  return out;
}

// ---------------------------------------------------------------------------
// A minimal secret store (mirrors the Rust X2 SecretStore) so JS provider
// handlers can hold and read their own credential, and the broker can prove a
// consumer cannot.
// ---------------------------------------------------------------------------

export class SecretStore {
  private readonly secrets = new Map<string, string>();
  private key(tenant: string, name: string): string {
    return `${tenant}${name}`;
  }
  set(tenant: string, name: string, value: string): void {
    this.secrets.set(this.key(tenant, name), value);
  }
  /** Read a named secret on behalf of a plugin; denied without the grant. */
  get(
    broker: CapabilityBroker,
    ctx: CallContext,
    name: string,
  ): { ok: true; value?: string } | { ok: false; reason: string } {
    const auth = broker.authorize(ctx, { kind: 'secret', name });
    if (!auth.ok) return { ok: false, reason: auth.reason };
    // Secrets are tenant-scoped; `authorize` denies a shared context, so a context
    // reaching here always carries a tenant.
    if (ctx.tenant === undefined) return { ok: true };
    const value = this.secrets.get(this.key(ctx.tenant, name));
    return value === undefined ? { ok: true } : { ok: true, value };
  }
}

// ---------------------------------------------------------------------------
// Broker types.
// ---------------------------------------------------------------------------

export interface RepoRef {
  provider: string;
  owner: string;
  name: string;
  id?: string;
  [key: string]: unknown;
}

export interface ProviderContext {
  caps: CapabilityBroker;
  secrets: SecretStore;
  provider: CallContext;
}

/** A provider's method dispatcher — runs in the provider's context. */
export type ProviderHandler = (ctx: ProviderContext, method: string, args: unknown) => unknown;

/** A provider's `supportsRepo` detection predicate. */
export type SupportsRepo = (repo: RepoRef) => boolean;

export interface RateLimit {
  maxCalls: number;
  windowSecs: number;
}

export type CallOutcome =
  | 'delivered'
  | 'denied-not-enabled'
  | 'denied-not-consumed'
  | 'no-provider'
  | 'rate-limited'
  | 'provider-failed';

export interface BrokeredCall {
  tenant: string;
  consumer: string;
  provider: string;
  interface: string;
  method: string;
  outcome: CallOutcome;
}

/** Identity-only descriptor of a bound provider — no callable, no secret. */
export interface ProviderRef {
  plugin: string;
  interface: ServiceInterface;
  implName: string;
}

export type InvokeResult =
  | { ok: true; value: unknown }
  | { ok: false; reason: CallOutcome; detail: string };

interface Registration {
  provider: CallContext;
  interface: ServiceInterface;
  implName: string;
  handler: ProviderHandler;
  supportsRepo?: SupportsRepo | undefined;
}

interface Binding {
  consumer: CallContext;
  req: ConsumeRequirement;
}

interface RateWindow {
  start: number;
  count: number;
}

function ctxEq(a: CallContext, b: CallContext): boolean {
  return a.tenant === b.tenant && a.plugin === b.plugin;
}

function limitKey(tenant: string, consumer: string, iface: string): string {
  return `${tenant}${consumer}${iface}`;
}

/**
 * The host service registry + broker. Every cross-plugin call goes through
 * {@link invoke}; there is no other path.
 */
export class ServiceHost {
  private readonly registrations: Registration[] = [];
  private readonly bindings: Binding[] = [];
  private readonly limits = new Map<string, RateLimit>();
  private readonly windows = new Map<string, RateWindow>();
  private readonly log: BrokeredCall[] = [];

  constructor(
    private readonly caps: CapabilityBroker,
    private readonly secrets: SecretStore,
  ) {}

  registerProvider(
    provider: CallContext,
    decl: ProvideDeclaration,
    handler: ProviderHandler,
    supportsRepo?: SupportsRepo,
  ): void {
    this.registrations.push({
      provider,
      interface: decl.interface,
      implName: decl.implName,
      handler,
      supportsRepo,
    });
  }

  bindConsumer(consumer: CallContext, req: ConsumeRequirement): void {
    this.bindings.push({ consumer, req });
  }

  setRateLimit(tenant: string, consumer: string, iface: string, limit: RateLimit): void {
    this.limits.set(limitKey(tenant, consumer, iface), limit);
  }

  /** The audit log of every brokered call attempt (a copy). */
  callLog(): BrokeredCall[] {
    return this.log.slice();
  }

  /** Resolve a consumer to a registry handle for an interface it consumes. */
  resolve(consumer: CallContext, iface: string): RegistryHandle | undefined {
    // Service composition is tenant-tier (X4/X9b); a shared-tier consumer gets no
    // registry handle (deployed shared-service brokering is X9b-2).
    if (consumer.tenant === undefined) return undefined;
    if (!this.caps.isEnabled(consumer.tenant, consumer.plugin)) return undefined;
    const binding = this.bindings.find(
      b => ctxEq(b.consumer, consumer) && b.req.interface === iface,
    );
    if (!binding) return undefined;
    return new RegistryHandle(this, consumer, iface, binding.req.cardinality);
  }

  /** The registered providers of `iface` a consumer is bound to (negotiated). */
  matchingProviders(consumer: CallContext, iface: string): ProviderRef[] {
    if (consumer.tenant === undefined) return [];
    const binding = this.bindings.find(
      b => ctxEq(b.consumer, consumer) && b.req.interface === iface,
    );
    if (!binding) return [];
    const out: ProviderRef[] = [];
    for (const r of this.registrations) {
      if (r.provider.tenant !== consumer.tenant || r.interface.name !== iface) continue;
      const neg = negotiateInterface(binding.req.req, r.interface.version);
      if (!neg) continue;
      out.push({
        plugin: r.provider.plugin,
        interface: { name: iface, version: neg },
        implName: r.implName,
      });
    }
    return out;
  }

  /** Providers supporting `repo` — `forges.detect(repo)`. */
  detect(consumer: CallContext, iface: string, repo: RepoRef): ProviderRef[] {
    const bound = this.matchingProviders(consumer, iface);
    return this.registrations
      .filter(r => r.provider.tenant === consumer.tenant && r.interface.name === iface)
      .filter(r => (r.supportsRepo ? r.supportsRepo(repo) : true))
      .map(r => bound.find(p => p.plugin === r.provider.plugin))
      .filter((p): p is ProviderRef => p != null);
  }

  /**
   * Broker a cross-plugin call: capability + rate-limit checks at the boundary,
   * then dispatch to the provider handler in the provider's context, returning
   * only the normalized value.
   */
  invoke(
    consumer: CallContext,
    providerId: string,
    method: string,
    args: unknown,
    now: number,
  ): InvokeResult {
    // 0. Service composition is tenant-tier (X4/X9b): a shared-tier consumer (no
    //    tenant) cannot broker tenant-scoped service calls in X9b-1.
    const tenant = consumer.tenant;
    if (tenant === undefined) {
      return {
        ok: false,
        reason: 'denied-not-enabled',
        detail: `shared-tier consumer ${consumer.plugin} cannot broker tenant-scoped service calls`,
      };
    }
    // 1. Structural tenant isolation (X2): consumer must be enabled.
    if (!this.caps.isEnabled(tenant, consumer.plugin)) {
      this.log.push({
        tenant,
        consumer: consumer.plugin,
        provider: providerId,
        interface: '',
        method,
        outcome: 'denied-not-enabled',
      });
      return {
        ok: false,
        reason: 'denied-not-enabled',
        detail: `consumer ${consumer.plugin} not enabled for tenant ${tenant}`,
      };
    }
    // 2. Locate a provider under this tenant.
    const reg = this.registrations.find(
      r => r.provider.plugin === providerId && r.provider.tenant === tenant,
    );
    if (!reg) {
      this.log.push({
        tenant: tenant,
        consumer: consumer.plugin,
        provider: providerId,
        interface: '',
        method,
        outcome: 'no-provider',
      });
      return { ok: false, reason: 'no-provider', detail: `no provider ${providerId}` };
    }
    const ifaceName = reg.interface.name;
    // 3. Capability boundary: the consumer must consume this interface + negotiate.
    const binding = this.bindings.find(
      b =>
        b.consumer.plugin === consumer.plugin &&
        b.consumer.tenant === tenant &&
        b.req.interface === ifaceName,
    );
    const neg = binding ? negotiateInterface(binding.req.req, reg.interface.version) : undefined;
    if (!neg) {
      this.log.push({
        tenant: tenant,
        consumer: consumer.plugin,
        provider: providerId,
        interface: ifaceName,
        method,
        outcome: 'denied-not-consumed',
      });
      return {
        ok: false,
        reason: 'denied-not-consumed',
        detail: `consumer ${consumer.plugin} does not consume ${ifaceName}`,
      };
    }
    const negStr = `${ifaceName}@${versionString(neg)}`;
    // 4. Rate limit (fixed window, deterministic `now`).
    const key = limitKey(tenant, consumer.plugin, ifaceName);
    const limit = this.limits.get(key);
    if (limit) {
      let w = this.windows.get(key);
      if (!w) {
        w = { start: now, count: 0 };
        this.windows.set(key, w);
      }
      if (now - w.start >= limit.windowSecs) {
        w.start = now;
        w.count = 0;
      }
      if (w.count >= limit.maxCalls) {
        this.log.push({
          tenant: tenant,
          consumer: consumer.plugin,
          provider: providerId,
          interface: negStr,
          method,
          outcome: 'rate-limited',
        });
        return { ok: false, reason: 'rate-limited', detail: `rate limit exceeded on ${ifaceName}` };
      }
      w.count += 1;
    }
    // 5. Dispatch in the PROVIDER's context — the consumer never sees this.
    try {
      const value = reg.handler(
        { caps: this.caps, secrets: this.secrets, provider: reg.provider },
        method,
        args,
      );
      this.log.push({
        tenant: tenant,
        consumer: consumer.plugin,
        provider: providerId,
        interface: negStr,
        method,
        outcome: 'delivered',
      });
      return { ok: true, value };
    } catch (e) {
      this.log.push({
        tenant: tenant,
        consumer: consumer.plugin,
        provider: providerId,
        interface: negStr,
        method,
        outcome: 'provider-failed',
      });
      return {
        ok: false,
        reason: 'provider-failed',
        detail: e instanceof Error ? e.message : String(e),
      };
    }
  }
}

/** The registry handle a consumer receives — enumerate/detect/invoke only. */
export class RegistryHandle {
  constructor(
    private readonly host: ServiceHost,
    private readonly consumer: CallContext,
    private readonly ifaceName: string,
    readonly cardinality: Cardinality,
  ) {}

  interface(): string {
    return this.ifaceName;
  }

  /** All registered providers of the interface (grows as providers register). */
  providers(): ProviderRef[] {
    return this.host.matchingProviders(this.consumer, this.ifaceName);
  }

  /** `forges.detect(repo) → [provider…]`. */
  detect(repo: RepoRef): ProviderRef[] {
    return this.host.detect(this.consumer, this.ifaceName, repo);
  }

  /** Invoke a provider method through the host broker. */
  invoke(provider: string, method: string, args: unknown, now: number): InvokeResult {
    return this.host.invoke(this.consumer, provider, method, args, now);
  }
}

// ---------------------------------------------------------------------------
// Wire message shapes (unknown fields preserved by structural typing + schema).
// ---------------------------------------------------------------------------

/** `service/invoke` — broker → provider. */
export interface ServiceInvokeParams {
  requestId: string;
  interface: string;
  method: string;
  args: unknown;
  [key: string]: unknown;
}

/** `service/result` — provider → broker. */
export interface ServiceResultParams {
  requestId: string;
  value?: unknown;
  error?: string;
  [key: string]: unknown;
}

/**
 * Validate a batch of `service/invoke` / `service/result` messages against the
 * shared Plugin Protocol schema (the same file the Rust core validates against),
 * so a service-interface contract change fails loudly on both sides.
 */
export function validateServiceMessages(
  messages: Message[],
): { valid: boolean; errors: string[] }[] {
  return messages.map(validateMessage);
}
