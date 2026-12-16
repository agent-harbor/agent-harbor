// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The Plugin Host **serve** mode (Plugin-Framework X8a / X9b-2): the long-lived
 * child process a DEPLOYED `ah-rest-server` spawns and supervises so the production
 * server can auto-feed live plugin frames without any test pushing.
 *
 * The server owns the pipe: this process speaks the versioned Plugin Protocol as
 * newline-delimited JSON (NDJSON) over **stdio** — the simplest supervised-child
 * transport. It:
 *
 *   - loads the configured plugin set from `AH_PLUGIN_HOST_PLUGINS_DIR` and runs
 *     each plugin in its own real `worker_thread` (reusing {@link LiveServiceHost}:
 *     providers + a consumer composed ONLY through the host broker), and
 *   - STREAMS each live artifact to the parent on **stdout**, one JSON
 *     `{ method, params, … }` envelope per line, TENANT-TAGGED (X9b-2):
 *       * `panel/web/frame`  — a `PanelWebFrameParams` HTML frame,
 *       * `inbox/upsert` / `inbox/retract` — actionable inbox items,
 *       * `activity/item`    — a (commercial-tier) activity item,
 *       * `slot/upsert`      — a status row widget's typed content (protocol
 *         1.1), only for a slot the plugin's manifest declares, and
 *       * `hello`            — once per tenant before any plugin starts: the
 *         protocol version and the manifests of the plugins that tenant has
 *         enabled, so the core knows each plugin's declared slots, and
 *   - applies inbound `contribution/event` envelopes read from **stdin**,
 *     forwarding each to the still-live consumer worker (the LiveView round-trip),
 *     inbound `plugin/options` (protocol 1.2), handing a plugin's changed
 *     option values to its running workers for that tenant without a restart,
 *     and inbound `contribution/resize` (a TUI contribution's real box,
 *     PF-AREQ3): the last box per tenant and contribution is kept and delivered
 *     to the plugin's worker as a `resize` contribution event, and a worker that
 *     activates after its box arrived (the server replays the kept boxes right
 *     after `hello`) is told it once it has activated, and inbound
 *     `contribution/open` / `contribution/close` of a status row widget
 *     (protocol 1.4, specs/Plugin-Framework.md § Per-viewer slot content): each
 *     viewer that shows the widget, with its session and view, is kept per
 *     tenant and told to the plugin's tenant-tier worker as an `open` or `close`
 *     contribution event (replayed after `activate` like a box), and a
 *     `slot/upsert` addressed to a viewer is relayed only while it is open, and
 *   - asks the core for a tenant's sessions on behalf of a plugin granted the
 *     `sessions.read` capability (protocol 1.3): a `sessions/query` line on
 *     stdout, tagged with the worker's tenant, answered by one inbound
 *     `sessions/result` line (applied as it arrives, so a plugin may read
 *     during its activation); no answer within the timeout
 *     (`AH_PLUGIN_HOST_SESSIONS_TIMEOUT_MS`, default 15 s; a core of an older
 *     minor drops the query) answers the plugin `unavailable`,
 *   - asks the core about a repository of a tenant on behalf of a plugin
 *     granted the `repositories.read` capability (protocol 1.7), the same way:
 *     a `repositories/query` line tagged with the worker's tenant, answered by
 *     one inbound `repositories/result` line; no answer within the same
 *     timeout (a core of 1.6 or older drops the query) answers the plugin
 *     `unavailable`; and its comparisons (protocol 1.8) the same way, a
 *     `repositories/compare` line answered by one `repositories/compare-result`
 *     (a core of 1.7 or older drops it),
 *   - hands each inbound `repositories/changed` notice (protocol 1.8) to the
 *     worker of the tenant (the line's routing tag) and plugin it names, only
 *     when that tenant has the plugin enabled and the broker grants it
 *     `repositories.read`, with only the notice's defined fields; a notice
 *     for no running worker is dropped, and
 *   - calls a **core provider** on behalf of a consumer (protocol 1.6): the
 *     supervisor names the core providers in `AH_PLUGIN_HOST_CORE_PROVIDERS`
 *     (`core:github`, the server's own `forge.provider@1.1` for GitHub, which
 *     holds the server's token; this host never sees it); a consumer's call to
 *     one, once the broker has checked it, is a `service/invoke` line on
 *     stdout tagged with the consumer's tenant and naming the `plugin` and the
 *     `provider`, answered by one inbound `service/result` line (applied as it
 *     arrives); no answer within `AH_PLUGIN_HOST_SERVICE_TIMEOUT_MS` (default
 *     120 s) answers the plugin `unavailable`. A test may instead select a
 *     recorded `core:github` (`AH_PLUGIN_HTTP_FIXTURES`, `core-services.ts`).
 *
 * **Plugin options (protocol 1.2).** The enablement file carries, beside
 * `tenants`, an optional `options: { <tenant>: { <plugin>: { <key>: <value> } } }`
 * (the tenant's `extensions.<name>.options`). Each tenant-tier worker is activated
 * with them resolved against the plugin's declared `options` (`ctx.options`); a
 * shared-tier worker gets the declared defaults only. An invalid value becomes the
 * default and is reported on stderr as `plugin_option_invalid`, a required option
 * with no value as `plugin_option_missing`.
 *
 * **Multi-tenant execution (X9b-2).** Enablement is per `(tenant, plugin)`, read
 * from the `AH_PLUGIN_HOST_ENABLEMENT_FILE` the supervisor writes (absent ⇒ the
 * single-tenant default: every discovered plugin enabled for the default tenant).
 * The host realizes {@link planExecutions} over real worker threads:
 *
 *   - a plugin's **shared-scope** contributions run in ONE shared execution (no
 *     tenant context); each emitted frame is tagged `scope:"shared"` with the list
 *     of tenants the plugin is enabled for, and the supervisor fans it to each; and
 *   - a plugin's **tenant-scope** contributions run once **per enabled tenant**;
 *     each emitted frame is tagged with that tenant, and the supervisor routes it
 *     ONLY to that tenant's channel — tenant B never receives tenant A's frames.
 *
 * Plugin code runs ONLY here (in the host / its workers), never in the parent or
 * the browser. The whole thing is inert unless the server's `experimental.plugins`
 * gate is on (the server never spawns this otherwise).
 */

import { existsSync, readFileSync, readdirSync, statSync } from 'node:fs';
import { createInterface } from 'node:readline';
import { join } from 'node:path';
import { CapabilityBroker } from './capabilities.js';
import { deploymentAdmitsPlugin } from './extension-points.js';
import type { PluginManifest } from './host.js';
import { CoreRoundTrip, type RoundTripSpec } from './core-round-trip.js';
import {
  LiveServiceHost,
  type CollectedFrame,
  type FrameOrigin,
  type IntentAnswer,
  type IntentRequest,
  type RepositoriesAnswer,
  type RepositoriesRequest,
  type RepositoryCompareAnswer,
  type RepositoryCompareRequest,
  type RepositoryInterestAnswer,
  type RepositoryInterestRequest,
  type SessionsAnswer,
  type SessionsRequest,
} from './live-services.js';
import type {
  ContributionEvent,
  PluginRepositoryRemote,
  PluginSession,
  RepositoryChangeNotice,
  RepositoryChangedBranch,
  RepositoryCompareHead,
  RepositoryCompareRemote,
  RepositoryRelationAnswer,
  RepositoryState,
} from './plugin-api.js';
import {
  type CoreServiceAnswer,
  type CoreServiceRequest,
  coreProvidersFromEnv,
  recordedCoreServicesFromEnv,
} from './core-services.js';
import { formatOptionDiagnostic } from './plugin-options.js';
import {
  BoxMemory,
  type KeptBox,
  parseBox,
  pluginOfContribution,
  resizeEvent,
} from './box-memory.js';
import { scopedUnits } from './scope.js';
import {
  ViewerOpens,
  closeEvent,
  isViewerId,
  openEvent,
  parseViewerClose,
  parseViewerOpen,
  type ViewerOpen,
} from './viewer-opens.js';
import { PROTOCOL_MAJOR, PROTOCOL_MINOR } from './protocol.js';
import { resolveStateRoot } from './plugin-storage.js';
import { TimeseriesStore, retentionFromEnv } from './timeseries-store.js';
import { parseConsumes, parseProvides } from './services.js';

/** The default tenant a single-tenant (pre-X9b) deployment runs under. */
const DEFAULT_TENANT = 't1';

/** How long a `sessions/query` waits for the core's `sessions/result` by default. */
const DEFAULT_SESSIONS_TIMEOUT_MS = 15_000;

/** The `sessions/query` timeout: `AH_PLUGIN_HOST_SESSIONS_TIMEOUT_MS`, else 15 s. */
function sessionsTimeoutMs(): number {
  const raw = Number(process.env['AH_PLUGIN_HOST_SESSIONS_TIMEOUT_MS']);
  return Number.isFinite(raw) && raw > 0 ? raw : DEFAULT_SESSIONS_TIMEOUT_MS;
}

/** How long a `service/invoke` to the core waits for its `service/result` by default. */
const DEFAULT_SERVICE_TIMEOUT_MS = 120_000;

/** The core service call timeout: `AH_PLUGIN_HOST_SERVICE_TIMEOUT_MS`, else 120 s. */
function serviceTimeoutMs(): number {
  const raw = Number(process.env['AH_PLUGIN_HOST_SERVICE_TIMEOUT_MS']);
  return Number.isFinite(raw) && raw > 0 ? raw : DEFAULT_SERVICE_TIMEOUT_MS;
}

/**
 * The host side of a call to a core provider (protocol 1.6): one
 * `service/invoke` line per call, tagged with the consumer's tenant, and an
 * answer accepted only for a pending call of the same tenant and plugin.
 */
class CoreServiceRoundTrip {
  private seq = 0;
  private readonly pending = new Map<
    string,
    {
      tenant: string;
      plugin: string;
      resolve: (a: CoreServiceAnswer) => void;
      timer: NodeJS.Timeout;
    }
  >();

  constructor(private readonly timeoutMs: number) {}

  /** Ask the core (one stdout line) and wait for its answer or the timeout. */
  ask(request: CoreServiceRequest): Promise<CoreServiceAnswer> {
    this.seq += 1;
    const requestId = `${request.pluginId}:${request.tenant}:${this.seq}`;
    return new Promise<CoreServiceAnswer>(resolve => {
      const timer = setTimeout(() => {
        this.pending.delete(requestId);
        resolve({
          ok: false,
          code: 'unavailable',
          error: `the server did not answer the ${request.provider} call within ${this.timeoutMs} ms`,
        });
      }, this.timeoutMs);
      timer.unref();
      this.pending.set(requestId, {
        tenant: request.tenant,
        plugin: request.pluginId,
        resolve,
        timer,
      });
      emit(
        'service/invoke',
        {
          requestId,
          interface: request.interface,
          method: request.method,
          args: request.args ?? null,
          plugin: request.pluginId,
          provider: request.provider,
        },
        { scope: 'tenant', tenant: request.tenant },
      );
    });
  }

  /** Apply an inbound `service/result` line. */
  answer(msg: InboundMessage): void {
    const p = msg.params;
    const requestId = p && typeof p['requestId'] === 'string' ? p['requestId'] : undefined;
    const waiting = requestId !== undefined ? this.pending.get(requestId) : undefined;
    if (!p || !requestId || !waiting) {
      logErr(`service/result for no pending call (${String(requestId)}); dropped`);
      return;
    }
    const routed = typeof msg.tenant === 'string' ? msg.tenant : undefined;
    if ((routed !== undefined && routed !== waiting.tenant) || p['plugin'] !== waiting.plugin) {
      logErr(`service/result ${requestId}: tenant or plugin mismatch; dropped`);
      return;
    }
    this.pending.delete(requestId);
    clearTimeout(waiting.timer);
    if (typeof p['error'] === 'string' || typeof p['code'] === 'string') {
      waiting.resolve({
        ok: false,
        code: typeof p['code'] === 'string' ? p['code'] : 'failed',
        error: typeof p['error'] === 'string' ? p['error'] : 'the core provider failed',
      });
      return;
    }
    waiting.resolve({ ok: true, value: p['value'] ?? null });
  }
}

/**
 * One session of a `sessions/result`, keeping only the fields the capability
 * defines with their types (anything else the core sent is dropped), or
 * `undefined` when it is not a session.
 */
function pluginSessionOf(value: unknown): PluginSession | undefined {
  const v = asObject(value);
  if (!v) return undefined;
  const { id, status, awaitingInput, updatedAt, description, host } = v;
  if (typeof id !== 'string' || typeof status !== 'string' || typeof updatedAt !== 'string') {
    return undefined;
  }
  return {
    id,
    status,
    awaitingInput: awaitingInput === true,
    updatedAt,
    ...(typeof description === 'string' ? { description } : {}),
    ...(typeof host === 'string' ? { host } : {}),
  };
}

/**
 * The `sessions/query` → `sessions/result` round-trip (protocol 1.3): each
 * query gets a request id the core echoes, and an answer is accepted only for
 * a pending query of the same tenant and plugin.
 */
const SESSIONS_ROUND_TRIP: RoundTripSpec<SessionsRequest, SessionsAnswer> = {
  requestMethod: 'sessions/query',
  resultMethod: 'sessions/result',
  params: request => (request.query.status !== undefined ? { status: request.query.status } : {}),
  answerOf: p => {
    const error = asObject(p['error']);
    if (error) {
      return {
        ok: false,
        code: typeof error['code'] === 'string' ? error['code'] : 'failed',
        error: typeof error['message'] === 'string' ? error['message'] : 'sessions read refused',
      };
    }
    const sessions = Array.isArray(p['sessions']) ? p['sessions'] : [];
    return {
      ok: true,
      sessions: sessions.map(pluginSessionOf).filter((s): s is PluginSession => s !== undefined),
    };
  },
  timeoutAnswer: ms => ({
    ok: false,
    code: 'unavailable',
    error: `the server did not answer the sessions query within ${ms} ms`,
  }),
};

/** `value` when it is a string, else nothing (for an optional string field). */
function optionalString<K extends string>(key: K, value: unknown): { [P in K]?: string } {
  return (typeof value === 'string' ? { [key]: value } : {}) as { [P in K]?: string };
}

/**
 * One relation of a `repositories/result` remote, keeping only the fields the
 * capability defines with their types, or `undefined` when it is not one.
 */
function relationAnswerOf(value: unknown): RepositoryRelationAnswer | undefined {
  const v = asObject(value);
  if (!v || typeof v['kind'] !== 'string' || typeof v['known'] !== 'boolean') return undefined;
  const count = (n: unknown): number | undefined =>
    typeof n === 'number' && Number.isInteger(n) && n >= 0 ? n : undefined;
  const ahead = count(v['ahead']);
  const behind = count(v['behind']);
  return {
    kind: v['kind'],
    ...optionalString('a', v['a']),
    ...optionalString('b', v['b']),
    ...optionalString('tip', v['tip']),
    ...optionalString('commit', v['commit']),
    known: v['known'],
    ...(ahead !== undefined ? { ahead } : {}),
    ...(behind !== undefined ? { behind } : {}),
    ...(typeof v['contains'] === 'boolean' ? { contains: v['contains'] } : {}),
  };
}

/**
 * One remote of a `repositories/result`, keeping only the fields the
 * capability defines with their types (anything else the core sent is
 * dropped), or `undefined` when it is not a remote.
 */
function repositoryRemoteOf(value: unknown): PluginRepositoryRemote | undefined {
  const v = asObject(value);
  if (!v || typeof v['state'] !== 'string') return undefined;
  const branches: Record<string, string> = {};
  for (const [name, tip] of Object.entries(asObject(v['branches']) ?? {})) {
    if (typeof tip === 'string') branches[name] = tip;
  }
  const relations = Array.isArray(v['relations'])
    ? (v['relations'] as unknown[])
        .map(relationAnswerOf)
        .filter((r): r is RepositoryRelationAnswer => r !== undefined)
    : undefined;
  return {
    state: v['state'],
    ...optionalString('error', v['error']),
    ...optionalString('defaultBranch', v['defaultBranch']),
    ...optionalString('defaultTip', v['defaultTip']),
    ...optionalString('confirmedAt', v['confirmedAt']),
    branches,
    ...(v['branchesTruncated'] === true ? { branchesTruncated: true } : {}),
    ...(relations !== undefined ? { relations } : {}),
  };
}

/**
 * The `repositories/query` → `repositories/result` round-trip (protocol 1.7):
 * like the sessions one, each query gets a request id the core echoes, and an
 * answer is accepted only for a pending query of the same tenant and plugin.
 */
const REPOSITORIES_ROUND_TRIP: RoundTripSpec<RepositoriesRequest, RepositoriesAnswer> = {
  requestMethod: 'repositories/query',
  resultMethod: 'repositories/result',
  params: request => ({
    url: request.url,
    ...(request.relations.length > 0 ? { relations: request.relations } : {}),
    // Protocol 1.8: a core of 1.7 ignores it as an unknown field.
    ...(request.branchPrefix !== undefined ? { branchPrefix: request.branchPrefix } : {}),
  }),
  answerOf: p => {
    const error = asObject(p['error']);
    if (error || !Array.isArray(p['remotes']) || typeof p['canonical'] !== 'string') {
      return {
        ok: false,
        code: typeof error?.['code'] === 'string' ? error['code'] : 'failed',
        error:
          typeof error?.['message'] === 'string' ? error['message'] : 'repositories read refused',
      };
    }
    const state: RepositoryState = {
      canonical: p['canonical'],
      fetched: p['fetched'] === true,
      remotes: (p['remotes'] as unknown[])
        .map(repositoryRemoteOf)
        .filter((r): r is PluginRepositoryRemote => r !== undefined),
    };
    return { ok: true, state };
  },
  timeoutAnswer: ms => ({
    ok: false,
    code: 'unavailable',
    error: `the server did not answer the repositories query within ${ms} ms`,
  }),
};

/** A count the core sent: a non-negative integer, else nothing. */
function countOf(n: unknown): number | undefined {
  return typeof n === 'number' && Number.isInteger(n) && n >= 0 ? n : undefined;
}

/** One head of a `repositories/compare-result` remote, reduced to the capability's fields. */
function compareHeadOf(value: unknown): RepositoryCompareHead | undefined {
  const v = asObject(value);
  if (!v || typeof v['head'] !== 'string' || typeof v['known'] !== 'boolean') return undefined;
  const ahead = countOf(v['ahead']);
  const behind = countOf(v['behind']);
  return {
    head: v['head'],
    known: v['known'],
    ...(ahead !== undefined ? { ahead } : {}),
    ...(behind !== undefined ? { behind } : {}),
    ...optionalString('committedAt', v['committedAt']),
  };
}

/** One remote of a `repositories/compare-result`, reduced to the capability's fields. */
function compareRemoteOf(value: unknown): RepositoryCompareRemote | undefined {
  const v = asObject(value);
  if (!v || !Array.isArray(v['heads'])) return undefined;
  return {
    ...optionalString('baseTip', v['baseTip']),
    heads: (v['heads'] as unknown[])
      .map(compareHeadOf)
      .filter((h): h is RepositoryCompareHead => h !== undefined),
    ...(v['truncated'] === true ? { truncated: true } : {}),
  };
}

/**
 * The `repositories/compare` → `repositories/compare-result` round-trip
 * (protocol 1.8): a plugin's `ctx.repositories.compare`, like a query.
 */
const REPOSITORY_COMPARE_ROUND_TRIP: RoundTripSpec<
  RepositoryCompareRequest,
  RepositoryCompareAnswer
> = {
  requestMethod: 'repositories/compare',
  resultMethod: 'repositories/compare-result',
  params: request => ({
    url: request.url,
    base: request.base,
    ...(request.heads !== undefined ? { heads: request.heads } : {}),
    ...(request.branchPrefix !== undefined ? { branchPrefix: request.branchPrefix } : {}),
  }),
  answerOf: p => {
    const error = asObject(p['error']);
    if (error || !Array.isArray(p['remotes']) || typeof p['canonical'] !== 'string') {
      return {
        ok: false,
        code: typeof error?.['code'] === 'string' ? error['code'] : 'failed',
        error:
          typeof error?.['message'] === 'string'
            ? error['message']
            : 'repositories comparison refused',
      };
    }
    return {
      ok: true,
      comparison: {
        canonical: p['canonical'],
        fetched: p['fetched'] === true,
        remotes: (p['remotes'] as unknown[])
          .map(compareRemoteOf)
          .filter((r): r is RepositoryCompareRemote => r !== undefined),
      },
    };
  },
  timeoutAnswer: ms => ({
    ok: false,
    code: 'unavailable',
    error: `the server did not answer the repositories comparison within ${ms} ms`,
  }),
};

/**
 * A `repositories/changed` notice's params reduced to what the worker is
 * told (protocol 1.8), or `undefined` when they are not a notice. The
 * addressee (`plugin`) is not passed on: the worker knows who it is.
 */
function changeNoticeOf(value: unknown): RepositoryChangeNotice | undefined {
  const v = asObject(value);
  const generation = countOf(v?.['generation']);
  if (!v || typeof v['canonical'] !== 'string' || generation === undefined) return undefined;
  const branches = Array.isArray(v['branches'])
    ? (v['branches'] as unknown[])
        .map((b): RepositoryChangedBranch | undefined => {
          const o = asObject(b);
          if (!o || typeof o['name'] !== 'string') return undefined;
          return {
            name: o['name'],
            ...optionalString('old', o['old']),
            ...optionalString('new', o['new']),
          };
        })
        .filter((b): b is RepositoryChangedBranch => b !== undefined)
    : undefined;
  return {
    canonical: v['canonical'],
    generation,
    ...(branches !== undefined && branches.length > 0 ? { branches } : {}),
    ...(v['defaultChanged'] === true ? { defaultChanged: true } : {}),
    ...optionalString('state', v['state']),
  };
}

/**
 * The `repositories/register` → `repositories/register-result` round-trip
 * (protocol 1.7): a plugin's `ctx.repositories.registerInterest`, which the
 * core accepts only for a repository the plugin's options name.
 */
const REPOSITORY_INTEREST_ROUND_TRIP: RoundTripSpec<
  RepositoryInterestRequest,
  RepositoryInterestAnswer
> = {
  requestMethod: 'repositories/register',
  resultMethod: 'repositories/register-result',
  params: request => ({ url: request.url }),
  answerOf: p => {
    const error = asObject(p['error']);
    if (error || typeof p['canonical'] !== 'string') {
      return {
        ok: false,
        code: typeof error?.['code'] === 'string' ? error['code'] : 'failed',
        error:
          typeof error?.['message'] === 'string'
            ? error['message']
            : 'interest registration refused',
      };
    }
    return { ok: true, canonical: p['canonical'] };
  },
  timeoutAnswer: ms => ({
    ok: false,
    code: 'unavailable',
    error: `the server did not answer the interest registration within ${ms} ms`,
  }),
};

/**
 * The `intent/run` → `intent/result` round-trip (protocol 1.5,
 * specs/Intents.md § Capabilities, "Using"): a plugin's `ctx.intents.run`,
 * which the core decides with the plugin's Extension as the origin. A core
 * of an older minor drops `intent/run`, and the request then answers
 * `unavailable` at the timeout.
 */
const INTENT_ROUND_TRIP: RoundTripSpec<IntentRequest, IntentAnswer> = {
  requestMethod: 'intent/run',
  resultMethod: 'intent/result',
  params: request => ({
    url: request.url,
    ...(request.viewer !== undefined ? { viewer: request.viewer } : {}),
  }),
  answerOf: p => {
    if (p['ok'] === true) return { ok: true };
    const error = asObject(p['error']);
    return {
      ok: false,
      code: error && typeof error['code'] === 'string' ? error['code'] : 'refused',
      error:
        error && typeof error['message'] === 'string' ? error['message'] : 'the intent was refused',
    };
  },
  timeoutAnswer: ms => ({
    ok: false,
    code: 'unavailable',
    error: `the server did not answer the intent within ${ms} ms`,
  }),
};

/** One NDJSON line the parent writes to this host's stdin. */
interface InboundMessage {
  method?: string;
  params?: Record<string, unknown>;
  tenant?: string;
}

/** Routing metadata attached to each emitted envelope (X9b-2). */
type Routing = { scope: 'tenant'; tenant: string } | { scope: 'shared'; tenants: string[] };

/** Emit one Plugin Protocol envelope to the parent as an NDJSON line on stdout. */
function emit(method: string, params: unknown, routing?: Routing): void {
  process.stdout.write(`${JSON.stringify({ method, params, ...(routing ?? {}) })}\n`);
}

/** Log to stderr — never stdout, which is the protocol channel. */
function logErr(msg: string): void {
  process.stderr.write(`[plugin-host serve] ${msg}\n`);
}

interface Discovered {
  id: string;
  dir: string;
  manifest: Record<string, unknown>;
  provides: boolean;
  consumes: boolean;
  hasShared: boolean;
  hasTenant: boolean;
}

/** Discover plugin packages (a subdir with an `ah-plugin.json`) in `dir`. */
function discover(dir: string): Discovered[] {
  const out: Discovered[] = [];
  for (const entry of readdirSync(dir)) {
    const pdir = join(dir, entry);
    if (!statSync(pdir).isDirectory()) continue;
    const manifestPath = join(pdir, 'ah-plugin.json');
    if (!existsSync(manifestPath)) continue;
    const manifest = JSON.parse(readFileSync(manifestPath, 'utf8')) as Record<string, unknown>;
    const units = scopedUnits(manifest);
    const hasShared = units.some(u => u.scope === 'shared');
    // A plugin with no shared units runs entirely in the tenant tier (the safe,
    // pre-X9b default); one that mixes scopes runs its tenant units per tenant.
    const hasTenant = units.length === 0 || units.some(u => u.scope === 'tenant');
    out.push({
      id: String(manifest['id']),
      dir: pdir,
      manifest,
      provides: parseProvides(manifest).length > 0,
      consumes: parseConsumes(manifest).length > 0,
      hasShared,
      hasTenant,
    });
  }
  out.sort((a, b) => a.id.localeCompare(b.id));
  return out;
}

/** Per-`(tenant, plugin)` enablement: which plugins each tenant has enabled. */
type Enablement = Map<string, Set<string>>;

/**
 * Per-`(tenant, plugin)` configured option values (protocol 1.2): the
 * enablement projection's `options[tenant][plugin]`, the tenant's
 * `extensions.<name>.options` object, unresolved.
 */
type ConfiguredOptions = Map<string, Map<string, Record<string, unknown>>>;

/** A plain JSON object, or `undefined`. */
function asObject(value: unknown): Record<string, unknown> | undefined {
  return value && typeof value === 'object' && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : undefined;
}

/**
 * Load the per-tenant enablement the supervisor wrote (X9b-2), with the
 * configured option values beside it (`options`, protocol 1.2). Absent/empty ⇒
 * the single-tenant default: every discovered plugin enabled for
 * {@link DEFAULT_TENANT} with no configured options, so a pre-X9b deployment
 * behaves exactly as it did before.
 */
function loadEnablement(discoveredIds: string[]): {
  enablement: Enablement;
  options: ConfiguredOptions;
} {
  const file = process.env['AH_PLUGIN_HOST_ENABLEMENT_FILE'];
  if (file && existsSync(file)) {
    try {
      const parsed = JSON.parse(readFileSync(file, 'utf8')) as {
        tenants?: Record<string, string[]>;
        options?: unknown;
      };
      const map: Enablement = new Map();
      for (const [tenant, plugins] of Object.entries(parsed.tenants ?? {})) {
        map.set(tenant, new Set(Array.isArray(plugins) ? plugins : []));
      }
      const options: ConfiguredOptions = new Map();
      for (const [tenant, byPlugin] of Object.entries(asObject(parsed.options) ?? {})) {
        const perPlugin = new Map<string, Record<string, unknown>>();
        for (const [plugin, values] of Object.entries(asObject(byPlugin) ?? {})) {
          const obj = asObject(values);
          if (obj) perPlugin.set(plugin, obj);
        }
        options.set(tenant, perPlugin);
      }
      return { enablement: map, options };
    } catch (err) {
      logErr(`failed to read enablement file ${file}: ${String(err)}; using default`);
    }
  }
  return { enablement: new Map([[DEFAULT_TENANT, new Set(discoveredIds)]]), options: new Map() };
}

async function main(): Promise<void> {
  const pluginsDir = process.env['AH_PLUGIN_HOST_PLUGINS_DIR'];
  if (!pluginsDir || !existsSync(pluginsDir)) {
    logErr(`AH_PLUGIN_HOST_PLUGINS_DIR is not set or does not exist: ${pluginsDir ?? '(unset)'}`);
    process.exit(1);
  }
  const commercial = process.env['AH_PLUGIN_COMMERCIAL'] === '1';
  const deployment: 'oss' | 'commercial' = commercial ? 'commercial' : 'oss';

  const discovered = discover(pluginsDir);
  if (discovered.length === 0) {
    logErr(`no plugin packages found under ${pluginsDir}`);
  }

  // Tier gate (X3): drop commercial-tier plugins on an OSS deployment BEFORE any
  // worker is spawned — a commercial plugin (one targeting the `activity-feed`
  // point) is never loaded, fetched, or rendered on OSS. On the commercial
  // platform every discovered plugin is admitted. This mirrors the frozen
  // `ah_plugin_protocol::extensions` tier catalog.
  const admitted = discovered.filter(d => {
    const ok = deploymentAdmitsPlugin(deployment, d.manifest as unknown as PluginManifest);
    if (!ok) logErr(`tier-gated: dropping commercial plugin ${d.id} on OSS deployment`);
    return ok;
  });

  const { enablement, options: configuredOptions } = loadEnablement(admitted.map(d => d.id));
  const allTenants = [...enablement.keys()];
  /** The tenants a plugin is enabled for, in stable tenant order. */
  const enabledTenants = (pluginId: string): string[] =>
    allTenants.filter(t => enablement.get(t)?.has(pluginId));

  // The shared-tier fan-out targets for each plugin that runs a shared execution:
  // the tenants a shared frame must be broadcast to. Captured at activation so the
  // origin-tagged emit can attach the tenant list (the host owns enablement).
  const sharedTargets = new Map<string, string[]>();

  /** Attach the routing metadata for a frame produced by `origin`. */
  const routingFor = (pluginId: string, origin: FrameOrigin): Routing =>
    origin.scope === 'shared'
      ? { scope: 'shared', tenants: sharedTargets.get(pluginId) ?? [] }
      : { scope: 'tenant', tenant: origin.tenant ?? DEFAULT_TENANT };

  // Install every enabled plugin per tenant (+ shared tier for plugins with shared
  // units), wiring a placeholder value for each declared secret into its OWN worker.
  // Provider workers authenticate their (recorded-fixture) calls with a token
  // injected ONLY into their own worker; the consumer worker receives none.
  /** The ids of a plugin's manifest `slots[]`, any location. */
  const declaredSlotIds = (pluginId: string): Set<string> => {
    const manifest = admitted.find(d => d.id === pluginId)?.manifest;
    const contributes = manifest?.['contributes'] as { slots?: unknown } | undefined;
    const slots = Array.isArray(contributes?.slots) ? contributes.slots : [];
    return new Set(
      slots
        .map(slot => (slot as { id?: unknown }).id)
        .filter((id): id is string => typeof id === 'string'),
    );
  };

  /**
   * The ids of a plugin's status row widgets: its manifest `slots[]` of
   * location `session-viewer.status-bar`, the only slots a viewer opens
   * (protocol 1.4).
   */
  const statusBarSlotIds = (pluginId: string): Set<string> => {
    const manifest = admitted.find(d => d.id === pluginId)?.manifest;
    const contributes = manifest?.['contributes'] as { slots?: unknown } | undefined;
    const slots = Array.isArray(contributes?.slots) ? contributes.slots : [];
    return new Set(
      slots
        .map(slot => slot as { id?: unknown; location?: unknown })
        .filter(slot => slot.location === 'session-viewer.status-bar')
        .map(slot => slot.id)
        .filter((id): id is string => typeof id === 'string'),
    );
  };

  // The viewers that show each status row widget (protocol 1.4,
  // specs/Plugin-Framework.md § Per-viewer slot content).
  const opens = new ViewerOpens();

  const caps = new CapabilityBroker();
  const roundTripIo = { emit, logErr };
  const sessions = new CoreRoundTrip(SESSIONS_ROUND_TRIP, roundTripIo, sessionsTimeoutMs());
  const intents = new CoreRoundTrip(INTENT_ROUND_TRIP, roundTripIo, sessionsTimeoutMs());
  const repositories = new CoreRoundTrip(REPOSITORIES_ROUND_TRIP, roundTripIo, sessionsTimeoutMs());
  const compares = new CoreRoundTrip(
    REPOSITORY_COMPARE_ROUND_TRIP,
    roundTripIo,
    sessionsTimeoutMs(),
  );
  const interests = new CoreRoundTrip(
    REPOSITORY_INTEREST_ROUND_TRIP,
    roundTripIo,
    sessionsTimeoutMs(),
  );
  // Protocol 1.6: the core providers the supervisor named, called through the
  // core; a recording the environment selects (tests only) answers in-process.
  const coreCalls = new CoreServiceRoundTrip(serviceTimeoutMs());
  const recordedCore = recordedCoreServicesFromEnv();
  // PF-AREQ6 / PF-AREQ7: the state root a granted plugin's storage directory
  // and time series live under (`AH_PLUGIN_HOST_STATE_DIR`, else the XDG state
  // directory); with none, both capabilities answer `unavailable`.
  const stateRoot = resolveStateRoot(process.env);
  const host = new LiveServiceHost({
    caps,
    stateRoot,
    ...(stateRoot !== null
      ? { timeseriesStore: new TimeseriesStore(stateRoot, retentionFromEnv(process.env)) }
      : {}),
    // Protocol 1.3: a granted plugin's `ctx.sessions.list`, asked of the core.
    sessionsSource: request => sessions.ask(request),
    // Protocol 1.7: a granted plugin's `ctx.repositories.query`, asked of the core.
    repositoriesSource: request => repositories.ask(request),
    repositoryInterestSource: request => interests.ask(request),
    // Protocol 1.8: a granted plugin's `ctx.repositories.compare`.
    repositoryCompareSource: request => compares.ask(request),
    coreProviders: recordedCore?.providers ?? coreProvidersFromEnv(),
    coreServiceSource: recordedCore?.source ?? (request => coreCalls.ask(request)),
    // Protocol 1.5: a plugin's `ctx.intents.run`, decided by the core.
    intentsSource: request => intents.ask(request),
    onConsumerFrame: (pluginId, frame: CollectedFrame, origin) => {
      emit(
        'panel/web/frame',
        {
          contributionId: frame.contributionId,
          viewer: 'fixed-viewer',
          html: frame.html ?? '',
          morph: 'outer',
          // The browser never sees the manifest: the panel's placement hint
          // travels on each of its frames (PF-AREQ1).
          ...(frame.span ? { span: frame.span } : {}),
        },
        routingFor(pluginId, origin),
      );
    },
    onConsumerTuiFrame: (pluginId, frame: CollectedFrame, origin) => {
      // The X8b TUI auto-feed: stream the ANSI panel frame up to the server so the
      // ah-tui dashboard composites it through the frozen VT compositor.
      emit(
        'panel/tui/frame',
        {
          contributionId: frame.contributionId,
          viewer: 'fixed-viewer',
          ansi: frame.ansi ?? '',
        },
        routingFor(pluginId, origin),
      );
    },
    onConsumerSlotFrame: (pluginId, slot, origin) => {
      // The X8b host-managed status-bar slot: stream the tiny typed slot frame up
      // to the server; the consuming surface places + clamps it.
      emit(
        'slot/frame',
        {
          contributionId: slot.contributionId,
          location: slot.location,
          ...(slot.web !== undefined ? { web: slot.web } : {}),
          ...(slot.tui !== undefined ? { tui: slot.tui } : {}),
          box: slot.box,
        },
        routingFor(pluginId, origin),
      );
    },
    onConsumerSlotUpsert: (pluginId, up, origin) => {
      // A status row widget (protocol 1.1). Only a slot the plugin's own
      // manifest declares, under its own id, is relayed: a plugin cannot fill
      // another plugin's widget or one it never declared.
      const slotId = up.contributionId.startsWith(`${pluginId}:`)
        ? up.contributionId.slice(pluginId.length + 1)
        : undefined;
      if (slotId === undefined || !declaredSlotIds(pluginId).has(slotId)) {
        logErr(`dropping slot/upsert for undeclared slot ${up.contributionId} of ${pluginId}`);
        return;
      }
      // Protocol 1.4: content addressed to one viewer is relayed only while
      // that viewer of this worker's tenant has the widget open, so a plugin
      // can address no viewer it was not told of (and no shared-tier worker,
      // which is told of none, addresses anyone).
      if (up.viewer !== undefined) {
        const tenant = origin.scope === 'tenant' ? origin.tenant : undefined;
        if (
          !isViewerId(up.viewer) ||
          tenant === undefined ||
          !opens.isOpen(tenant, up.contributionId, up.viewer)
        ) {
          logErr(
            `dropping slot/upsert of ${up.contributionId} for a viewer that has not opened it`,
          );
          return;
        }
      }
      emit(
        'slot/upsert',
        {
          contributionId: up.contributionId,
          ...(up.viewer !== undefined ? { viewer: up.viewer } : {}),
          visible: up.visible,
          forms: up.forms,
          ...(up.action !== undefined ? { action: up.action } : {}),
        },
        routingFor(pluginId, origin),
      );
    },
    onConsumerInbox: (pluginId, up, origin) => {
      emit(
        'inbox/upsert',
        { contributionId: up.contributionId, item: up.item },
        routingFor(pluginId, origin),
      );
    },
    onConsumerInboxRetract: (pluginId, r, origin) => {
      emit(
        'inbox/retract',
        { contributionId: r.contributionId, itemId: r.itemId },
        routingFor(pluginId, origin),
      );
    },
    // A configured option value that does not fit its declaration, or a
    // required one with no value: reported on stderr (which the supervisor
    // logs) naming the plugin, the key and the scope, never the value.
    onOptionDiagnostic: d => logErr(formatOptionDiagnostic(d)),
    onConsumerActivity: (pluginId, a, origin) => {
      // The commercial-tier activity feed. On OSS the host never loads a
      // commercial plugin so this never fires; the parent additionally gates the
      // activity route on the commercial tier.
      if (commercial) {
        emit(
          'activity/item',
          { contributionId: a.contributionId, item: a.item },
          routingFor(pluginId, origin),
        );
      }
    },
  });

  for (const d of admitted) {
    const capabilities = (d.manifest['capabilities'] as unknown) ?? {};
    const tenants = enabledTenants(d.id);
    for (const tenant of tenants) {
      caps.installFromManifest(tenant, d.id, capabilities);
      // The tenant's configured option values reach the plugin's workers for
      // that tenant at activation (`ctx.options`); the shared tier gets none.
      host.setConfiguredOptions(tenant, d.id, configuredOptions.get(tenant)?.get(d.id));
      const secrets = (capabilities as { secrets?: unknown }).secrets;
      if (Array.isArray(secrets)) {
        for (const name of secrets) {
          if (typeof name === 'string') {
            host.setSecret(tenant, name, `${name}_provider_only_secret`);
          }
        }
      }
    }
    // A plugin with shared-scope units gets a shared-tier install too (keyed by
    // plugin only). The shared tier is tenant-blind: `authorize` denies it every
    // tenant-scoped capability regardless of what its grants say.
    if (d.hasShared && tenants.length > 0) {
      caps.installSharedFromManifest(d.id, capabilities);
    }
  }

  // TUI boxes (PF-AREQ3, specs/Plugin-Framework.md § Box size): the last box per
  // `(tenant, contribution)`, delivered to a consumer worker as a `resize`
  // contribution event once that worker has activated. The server replays the
  // boxes it kept right after this host's `hello`, so stdin is read from before
  // the handshake: a box that arrives while the workers start is kept and
  // delivered to each worker after its `activate`.
  const boxes = new BoxMemory();
  const consumerPlugins = new Set(admitted.filter(d => !d.provides).map(d => d.id));
  /** The consumer workers that have activated, as `${tenant ?? ''}\0${pluginId}`. */
  const activated = new Set<string>();
  const workerKey = (pluginId: string, tenant: string | undefined): string =>
    `${tenant ?? ''}\u0000${pluginId}`;
  const hasActivated = (pluginId: string, tenant: string | undefined): boolean =>
    tenant !== undefined
      ? activated.has(workerKey(pluginId, tenant))
      : [...activated].some(k => k.endsWith(`\u0000${pluginId}`));
  const deliverBox = (kept: KeptBox, tenant: string | undefined): void => {
    const pluginId = pluginOfContribution(kept.contributionId);
    try {
      host.sendConsumerEvent(pluginId, resizeEvent(kept), tenant);
    } catch (err) {
      logErr(`box delivery to ${pluginId} failed: ${String(err)}`);
    }
  };
  /** Tell a tenant's worker of a plugin one viewer's open or close of its widget. */
  const deliverViewerEvent = (event: ContributionEvent, tenant: string): void => {
    const pluginId = pluginOfContribution(event.contributionId);
    try {
      host.sendConsumerEvent(pluginId, event, tenant);
    } catch (err) {
      logErr(`viewer ${event.type} delivery to ${pluginId} failed: ${String(err)}`);
    }
  };
  /** A consumer worker activated: tell it the boxes and the viewers kept for it. */
  const onConsumerActivated = (pluginId: string, tenant: string | undefined): void => {
    activated.add(workerKey(pluginId, tenant));
    for (const kept of boxes.forWorker(pluginId, tenant)) deliverBox(kept, tenant);
    // Only a tenant-tier worker is told its viewers: a session id is tenant
    // data, and the shared tier is tenant-blind.
    if (tenant !== undefined) {
      for (const open of opens.forWorker(pluginId, tenant)) {
        deliverViewerEvent(openEvent(open), tenant);
      }
    }
  };

  /**
   * The tenant of a viewer's open or close, when the widget it names is a
   * status row widget of a consumer the tenant has enabled and runs in the
   * tenant tier; otherwise `undefined` and the line is dropped.
   */
  const viewerTenant = (msg: InboundMessage, contributionId: string): string | undefined => {
    const tenant = typeof msg.tenant === 'string' && msg.tenant ? msg.tenant : DEFAULT_TENANT;
    const pluginId = pluginOfContribution(contributionId);
    const slotId = contributionId.slice(pluginId.length + 1);
    const plugin = admitted.find(d => d.id === pluginId);
    if (
      !plugin ||
      !plugin.hasTenant ||
      !consumerPlugins.has(pluginId) ||
      !enablement.get(tenant)?.has(pluginId) ||
      !statusBarSlotIds(pluginId).has(slotId)
    ) {
      return undefined;
    }
    return tenant;
  };

  /** Keep a viewer's open of a widget and tell the plugin, once its worker has activated. */
  const applyViewerOpen = (msg: InboundMessage): void => {
    const contributionId = msg.params?.['contributionId'];
    const tenant =
      typeof contributionId === 'string' ? viewerTenant(msg, contributionId) : undefined;
    const open: ViewerOpen | undefined =
      tenant !== undefined ? parseViewerOpen(tenant, msg.params) : undefined;
    if (!open) {
      logErr(`contribution/open of ${String(contributionId)}: not a viewer's open; dropped`);
      return;
    }
    const pluginId = pluginOfContribution(open.contributionId);
    if (opens.open(open) && hasActivated(pluginId, open.tenant)) {
      deliverViewerEvent(openEvent(open), open.tenant);
    }
  };

  /** Forget a viewer's open of a widget and tell the plugin, when it was open. */
  const applyViewerClose = (msg: InboundMessage): void => {
    const close = parseViewerClose(msg.params);
    const tenant = close ? viewerTenant(msg, close.contributionId) : undefined;
    if (!close || tenant === undefined) return;
    const pluginId = pluginOfContribution(close.contributionId);
    if (opens.close(tenant, close.contributionId, close.viewer) && hasActivated(pluginId, tenant)) {
      deliverViewerEvent(closeEvent(close.contributionId, close.viewer), tenant);
    }
  };

  /** Keep a reported box and deliver it to its worker if that has activated. */
  const applyResize = (msg: InboundMessage): void => {
    const p = msg.params;
    const contributionId =
      p && typeof p['contributionId'] === 'string' ? p['contributionId'] : undefined;
    if (!p || !contributionId) return;
    const pluginId = pluginOfContribution(contributionId);
    if (!consumerPlugins.has(pluginId)) return;
    const box = parseBox(p['box']);
    if (!box) {
      logErr(`contribution/resize for ${contributionId}: not a box; dropped`);
      return;
    }
    const tenant = typeof msg.tenant === 'string' ? msg.tenant : undefined;
    const surface = typeof p['surface'] === 'string' && p['surface'] === 'web' ? 'web' : 'tui';
    const kept: KeptBox = { tenant, contributionId, surface, box };
    boxes.record(kept);
    if (hasActivated(pluginId, tenant)) deliverBox(kept, tenant);
  };

  // Inbound lines from the parent. A `contribution/resize` is applied as it
  // arrives (kept, and delivered once its worker has activated); every other
  // line waits until the host is ready, as it always has.
  let ready = false;
  const held: InboundMessage[] = [];
  const rl = createInterface({ input: process.stdin });
  rl.on('line', (line: string) => {
    const trimmed = line.trim();
    if (!trimmed) return;
    let msg: InboundMessage;
    try {
      msg = JSON.parse(trimmed) as InboundMessage;
    } catch {
      return;
    }
    if (msg.method === 'contribution/resize') {
      applyResize(msg);
    } else if (msg.method === 'contribution/open') {
      // Protocol 1.4: kept as it arrives and told the worker once it has
      // activated, like a box.
      applyViewerOpen(msg);
    } else if (msg.method === 'contribution/close') {
      applyViewerClose(msg);
    } else if (msg.method === 'sessions/result') {
      // Applied as it arrives: a plugin may read sessions during activation.
      sessions.answer(msg);
    } else if (msg.method === 'repositories/result') {
      // Applied as it arrives, like a sessions result.
      repositories.answer(msg);
    } else if (msg.method === 'repositories/register-result') {
      interests.answer(msg);
    } else if (msg.method === 'repositories/compare-result') {
      // Applied as it arrives, like a query's result.
      compares.answer(msg);
    } else if (msg.method === 'service/result') {
      // Applied as it arrives: a consumer may call a core provider during activation.
      coreCalls.answer(msg);
    } else if (msg.method === 'intent/result') {
      // Applied as it arrives, like a sessions result.
      intents.answer(msg);
    } else if (ready) {
      applyMessage(msg);
    } else {
      held.push(msg);
    }
  });

  // The `hello` handshake (protocol 1.1), one per tenant with the manifests of
  // the plugins that tenant has enabled, before any plugin runs: the core
  // learns each plugin's declared slots (`contributes.slots[]`) before the
  // first `slot/upsert` arrives.
  for (const tenant of allTenants) {
    emit(
      'hello',
      {
        protocol: `${PROTOCOL_MAJOR}.${PROTOCOL_MINOR}`,
        plugins: admitted.filter(d => enablement.get(tenant)?.has(d.id)).map(d => d.manifest),
      },
      { scope: 'tenant', tenant },
    );
  }

  // Providers first so a consumer resolving providers mid-activation sees them.
  // Providers run per enabled tenant (tenant-tier), matching the single-tenant
  // default (one execution for the default tenant).
  const providers = admitted.filter(d => d.provides);
  const consumers = admitted.filter(d => !d.provides);
  for (const p of providers) {
    for (const tenant of enabledTenants(p.id)) {
      try {
        await host.startProvider(p.dir, tenant, 'tenant');
      } catch (err) {
        logErr(`provider ${p.id} failed to start for tenant ${tenant}: ${String(err)}`);
      }
    }
  }

  // Consumers: realize planExecutions over real worker threads — ONE shared
  // execution (no tenant) for shared-scope units, one per enabled tenant for the
  // tenant-scope units.
  const consumerIds: string[] = [];
  for (const c of consumers) {
    const tenants = enabledTenants(c.id);
    if (tenants.length === 0) continue;
    if (c.hasShared) {
      // Exactly one shared execution, regardless of how many tenants are enabled.
      sharedTargets.set(c.id, tenants);
      try {
        await host.startConsumer(c.dir, undefined, 'shared');
        consumerIds.push(c.id);
        onConsumerActivated(c.id, undefined);
      } catch (err) {
        logErr(`shared consumer ${c.id} failed to start: ${String(err)}`);
      }
    }
    if (c.hasTenant) {
      for (const tenant of tenants) {
        try {
          await host.startConsumer(c.dir, tenant, 'tenant');
          if (!consumerIds.includes(c.id)) consumerIds.push(c.id);
          onConsumerActivated(c.id, tenant);
        } catch (err) {
          logErr(`consumer ${c.id} failed to start for tenant ${tenant}: ${String(err)}`);
        }
      }
    }
  }

  // Announce readiness AFTER activation, so the parent knows the initial frame /
  // inbox / activity state has been streamed.
  emit('ready', {
    plugins: admitted.map(d => d.id),
    consumers: consumerIds,
    tenants: allTenants,
  });

  // Inbound `contribution/event`s from the parent (the LiveView round-trip): route
  // each to the consumer named by the contribution id's `{pluginId}:...` prefix,
  // for the tenant the parent tagged it with (X9b-2).
  const applyMessage = (msg: InboundMessage): void => {
    // Protocol 1.2: a configuration reload changed a plugin's option values for
    // one tenant. Re-resolve them for that tenant's running workers and tell each
    // plugin through `onOptionsChanged`, without restarting anything. Only a
    // plugin the tenant has enabled is touched, and a line whose routing tag and
    // params name different tenants is dropped rather than guessed at.
    if (msg.method === 'plugin/options' && msg.params) {
      const op = msg.params;
      const plugin = typeof op['plugin'] === 'string' ? op['plugin'] : undefined;
      const paramsTenant = typeof op['tenant'] === 'string' ? op['tenant'] : undefined;
      const routedTenant = typeof msg.tenant === 'string' ? msg.tenant : undefined;
      if (paramsTenant && routedTenant && paramsTenant !== routedTenant) {
        logErr(`plugin/options for ${String(plugin)}: tenant mismatch; dropped`);
        return;
      }
      const tenant = paramsTenant ?? routedTenant;
      if (!plugin || !tenant || !enablement.get(tenant)?.has(plugin)) return;
      try {
        host.updateOptions(tenant, plugin, asObject(op['options']) ?? {});
      } catch (err) {
        logErr(`options update for ${plugin} (tenant ${tenant}) failed: ${String(err)}`);
      }
      return;
    }
    // Protocol 1.8: a change notice for a repository a plugin holds interest
    // in. Only the worker of the routed tenant and the named plugin is told,
    // and only when that tenant enabled the plugin and the broker grants it
    // `repositories.read`; a line without a routing tag names no tenant and
    // is dropped.
    if (msg.method === 'repositories/changed' && msg.params) {
      const plugin = typeof msg.params['plugin'] === 'string' ? msg.params['plugin'] : undefined;
      const tenant = typeof msg.tenant === 'string' ? msg.tenant : undefined;
      const notice = changeNoticeOf(msg.params);
      if (!plugin || !tenant || !notice || !enablement.get(tenant)?.has(plugin)) {
        logErr(`repositories/changed for ${String(plugin)} (tenant ${String(tenant)}): dropped`);
        return;
      }
      host.deliverRepositoriesChanged(tenant, plugin, notice);
      return;
    }
    // F3: a verified inbound forge webhook the server forwarded, tenant-resolved.
    // Deliver it to the provider worker for `(tenant, plugin)`; the provider
    // normalizes it and emits to any live consumer subscriptions of that tenant.
    if (msg.method === 'webhook/deliver' && msg.params) {
      const wp = msg.params;
      const plugin = typeof wp['plugin'] === 'string' ? (wp['plugin'] as string) : undefined;
      const tenant = typeof msg.tenant === 'string' ? msg.tenant : DEFAULT_TENANT;
      const event = typeof wp['event'] === 'string' ? (wp['event'] as string) : '';
      if (plugin) {
        try {
          host.deliverWebhook(plugin, tenant, event, wp['payload']);
        } catch (err) {
          logErr(`webhook delivery to ${plugin} (tenant ${tenant}) failed: ${String(err)}`);
        }
      }
      return;
    }
    if (msg.method !== 'contribution/event' || !msg.params) {
      return;
    }
    const p = msg.params;
    const contributionId =
      typeof p['contributionId'] === 'string' ? p['contributionId'] : undefined;
    if (!contributionId) return;
    const pluginId = pluginOfContribution(contributionId);
    if (!consumerIds.includes(pluginId)) return;
    const tenant = typeof msg.tenant === 'string' ? msg.tenant : undefined;
    const surface = typeof p['surface'] === 'string' && p['surface'] === 'tui' ? 'tui' : 'web';
    const ev = (p['event'] as Record<string, unknown> | undefined) ?? p;
    const event: ContributionEvent = {
      contributionId,
      surface,
      type: typeof ev['type'] === 'string' ? (ev['type'] as string) : 'action',
      ...(typeof ev['name'] === 'string' ? { name: ev['name'] as string } : {}),
      ...(ev['value'] !== undefined ? { value: ev['value'] } : {}),
    };
    try {
      host.sendConsumerEvent(pluginId, event, tenant);
    } catch (err) {
      logErr(`event routing to ${pluginId} failed: ${String(err)}`);
    }
  };

  // The lines that arrived while the workers started, in order.
  ready = true;
  for (const msg of held.splice(0)) applyMessage(msg);

  const shutdown = async (): Promise<void> => {
    rl.close();
    await host.shutdown();
    process.exit(0);
  };
  process.on('SIGTERM', () => void shutdown());
  process.on('SIGINT', () => void shutdown());
}

main().catch(err => {
  logErr(`fatal: ${String(err)}`);
  process.exit(1);
});
