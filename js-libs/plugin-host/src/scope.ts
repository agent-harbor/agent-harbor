// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Shared- vs tenant-tier **state partitioning** and the host **execution-tier
 * model** (X9b — the hybrid multi-tenant execution/state model). Mirrors the Rust
 * `ah_plugin_protocol::shared` so producer (host) and consumer (core) agree.
 *
 * A plugin declares, per contribution and per service, a `scope: 'shared' |
 * 'tenant'` (default `'tenant'`). The host runs two tiers:
 *
 * - the **shared tier** runs a plugin's shared-scope work in ONE shared execution
 *   with NO tenant context; its output is written under the shared state namespace
 *   and reused by every tenant; and
 * - the **tenant tier** runs a plugin's tenant-scope work per tenant, with a
 *   per-tenant context and tenant-namespaced state (the X2 keying).
 *
 * {@link HostStateStore} is the tier-partitioned state home; {@link planExecutions}
 * is the host-model wiring that turns a plugin's declared scopes + a tenant set
 * into the concrete set of executions (one shared, one per tenant per tenant-scope
 * item). Everything here stays behind the `experimental.plugins` gate — it is only
 * exercised when the framework is enabled.
 */

import {
  type CallContext,
  type TenancyScope,
  sharedContext,
  tenancyScopeFromManifest,
} from './capabilities.js';
import { parseConsumesScoped, parseProvidesScoped } from './services.js';

const SEP = '\u{1f}';

/** The state namespace an entry is stored under. */
export type StateNamespace = { kind: 'shared' } | { kind: 'tenant'; tenant: string };

/** The namespace a context reads/writes: shared for a shared context, else tenant. */
export function namespaceOf(ctx: CallContext): StateNamespace {
  return ctx.tenant === undefined ? { kind: 'shared' } : { kind: 'tenant', tenant: ctx.tenant };
}

function namespaceKey(ns: StateNamespace): string {
  return ns.kind === 'shared' ? 'shared' : `tenant:${ns.tenant}`;
}

/**
 * A host-owned, tier-partitioned key/value store for plugin state. Shared-tier
 * work writes under the one shared partition; tenant-tier work writes under its
 * own tenant partition. A tenant read sees its own state layered over the common
 * shared state (read-only); it can never write or read another tenant's partition.
 */
export class HostStateStore {
  private readonly entries = new Map<string, unknown>();

  private key(ns: StateNamespace, plugin: string, k: string): string {
    return `${namespaceKey(ns)}${SEP}${plugin}${SEP}${k}`;
  }

  /**
   * Write under the caller's namespace (shared for a shared context, the bound
   * tenant for a tenant context). The target partition is the context's, never a
   * parameter, so a write can never land in another tenant's state.
   */
  write(ctx: CallContext, key: string, value: unknown): void {
    this.entries.set(this.key(namespaceOf(ctx), ctx.plugin, key), value);
  }

  /** Read from the caller's OWN namespace only (no shared fallback). */
  readOwn(ctx: CallContext, key: string): unknown {
    return this.entries.get(this.key(namespaceOf(ctx), ctx.plugin, key));
  }

  /**
   * Read with tenant-over-shared layering: the caller's own namespace first, then
   * — for a tenant context — the common shared namespace as a read-only fallback.
   * A shared context reads only shared state. This is what lets a tenant tier reuse
   * the shared tier's one-time computation without being able to write it.
   */
  read(ctx: CallContext, key: string): unknown {
    const own = this.readOwn(ctx, key);
    if (own !== undefined) return own;
    if (ctx.tenant !== undefined) return this.readShared(ctx.plugin, key);
    return undefined;
  }

  /** Read directly from the shared namespace, regardless of caller. */
  readShared(plugin: string, key: string): unknown {
    return this.entries.get(this.key({ kind: 'shared' }, plugin, key));
  }

  /** Read from a specific tenant's namespace (diagnostics/tests). */
  readTenant(tenant: string, plugin: string, key: string): unknown {
    return this.entries.get(this.key({ kind: 'tenant', tenant }, plugin, key));
  }
}

// ---------------------------------------------------------------------------
// Host execution-tier model.
// ---------------------------------------------------------------------------

/** One unit of a plugin's declared surface, tagged with its tier. */
export interface ScopedUnit {
  kind: 'contribution' | 'provide' | 'consume';
  /** A stable label: the contribution id, or the service interface. */
  id: string;
  scope: TenancyScope;
}

/** Enumerate a manifest's contributions + services with their declared scope. */
export function scopedUnits(manifest: unknown): ScopedUnit[] {
  const out: ScopedUnit[] = [];
  const m = (manifest ?? {}) as Record<string, unknown>;
  const contributes = m['contributes'];
  if (contributes && typeof contributes === 'object') {
    for (const [, entries] of Object.entries(contributes as Record<string, unknown>)) {
      if (!Array.isArray(entries)) continue;
      for (const entry of entries) {
        const e = entry as Record<string, unknown>;
        out.push({
          kind: 'contribution',
          id: typeof e['id'] === 'string' ? (e['id'] as string) : '<anon>',
          scope: tenancyScopeFromManifest(entry),
        });
      }
    }
  }
  for (const p of parseProvidesScoped(manifest)) {
    out.push({ kind: 'provide', id: `${p.decl.interface.name}`, scope: p.scope });
  }
  for (const c of parseConsumesScoped(manifest)) {
    out.push({ kind: 'consume', id: c.req.interface, scope: c.scope });
  }
  return out;
}

/** One planned execution the host will run for a plugin. */
export interface PlannedExecution {
  /** The context the execution runs in — a shared context, or a per-tenant one. */
  ctx: CallContext;
  /** The units (contributions/services) that run in this execution. */
  units: ScopedUnit[];
}

/**
 * Plan a plugin's executions across a set of tenants (the host-wiring model):
 *
 * - all **shared-scope** units run in ONE shared execution (no tenant), so their
 *   tenant-agnostic work happens exactly once regardless of how many tenants are
 *   enabled; and
 * - **tenant-scope** units run once **per tenant**, each in that tenant's context.
 *
 * The simplest correct model: a shared worker invoked with no tenant for the
 * shared units, and a per-tenant context for the tenant units. Deployed worker
 * wiring (real threads, per-tenant enablement) is X9b-2; this is the model level.
 */
export function planExecutions(
  plugin: string,
  manifest: unknown,
  tenants: string[],
): PlannedExecution[] {
  const units = scopedUnits(manifest);
  const shared = units.filter(u => u.scope === 'shared');
  const perTenant = units.filter(u => u.scope === 'tenant');

  const executions: PlannedExecution[] = [];
  if (shared.length > 0) {
    // Exactly one shared execution, with no tenant — regardless of tenant count.
    executions.push({ ctx: sharedContext(plugin), units: shared });
  }
  for (const tenant of tenants) {
    if (perTenant.length > 0) {
      executions.push({ ctx: { tenant, plugin }, units: perTenant });
    }
  }
  return executions;
}
