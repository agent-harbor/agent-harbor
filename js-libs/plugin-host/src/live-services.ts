// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The **live** service broker (X5): the X4 registry + broker realized over real
 * `worker_threads`. This is where X4's deferred "live delivery" becomes concrete —
 * a consumer plugin reaches a provider plugin ONLY through a host-mediated
 * `service/invoke` → `service/result` round-trip across two separate worker
 * threads. There is no peer-to-peer channel: the host owns every hop, enforces the
 * capability/consume boundary and (optionally) a rate limit, and records the hop
 * in an audit log.
 *
 * Credential ownership is realized at the thread boundary too: a provider worker
 * is spawned with ONLY its own granted secrets injected into its `workerData`; the
 * consumer worker is spawned with none. So the provider authenticates its
 * (recorded-fixture) calls with a token the consumer never receives.
 *
 * This module deliberately reuses the X2 {@link CapabilityBroker} for enablement +
 * grants and mirrors the policy in the synchronous {@link ServiceHost}; the only
 * difference is that dispatch travels the wire to a live worker instead of calling
 * an in-process handler.
 *
 * **Core providers (protocol 1.6).** A provider may also be the server itself
 * (`core:github`, the server's `forge.provider@1.1` for GitHub, which holds the
 * server's own token): it is listed to a consumer beside the plugin providers,
 * but only to one whose `consumes` entry requires minor 1 or later of the
 * interface (a `^1` consumer, written before any core provider existed, never
 * sees it), and a call to it passes the same checks and goes to the
 * {@link LiveServiceHostOptions.coreServiceSource} (in `serve.ts`, a
 * `service/invoke` line to the core). No secret is involved on this side.
 */

import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { Worker } from 'node:worker_threads';
import { CapabilityBroker, type CallContext, type TenancyScope } from './capabilities.js';
import type {
  ContributionEvent,
  HostToWorker,
  IntentsErrorCode,
  PluginSession,
  RepositoriesErrorCode,
  RepositoriesQuery,
  RepositoryChangeNotice,
  RepositoryComparison,
  RepositoryRelationQuery,
  RepositoryState,
  SessionsErrorCode,
  SessionsQuery,
  StoreErrorCode,
  WorkerToHost,
} from './plugin-api.js';
import {
  type CoreProviderDecl,
  type CoreServiceSource,
  coreProvidersFromEnv,
  recordedCoreServicesFromEnv,
} from './core-services.js';
import { isViewerId } from './viewer-opens.js';
import { ensureStorageDir } from './plugin-storage.js';
import { TimeseriesStore, validateAppend, validateQuery } from './timeseries-store.js';
import { type PanelSpan, PanelSpans } from './panel-span.js';
import {
  type PluginOptionDecl,
  type PluginOptionDiagnostic,
  type PluginOptionValues,
  parseOptionDecls,
  resolvePluginOptions,
  sameOptionValues,
} from './plugin-options.js';
import {
  type BrokeredCall,
  type CallOutcome,
  type ConsumeRequirement,
  type ProviderRef,
  type RateLimit,
  type RepoRef,
  type ServiceInterface,
  interfaceString,
  negotiateInterface,
  parseConsumes,
  parseProvides,
  parseServiceInterface,
} from './services.js';

const WORKER_URL = new URL('./worker.mjs', import.meta.url);

/** Separator for composite `(tenant, plugin)` worker keys (X9b-2). */
const SEP = '\u{1f}';

/** A collected web frame from a consumer worker. */
export interface CollectedFrame {
  contributionId: string;
  html?: string;
  ansi?: string;
  /** A web frame's placement hint, copied from its panel declaration. */
  span?: PanelSpan;
}

/** A collected host-managed inline slot frame from a consumer worker. */
export interface CollectedSlot {
  contributionId: string;
  location: string;
  web?: string;
  tui?: string;
  box: { w: number; h: number };
}

/** A collected `slot/upsert` (protocol 1.1) from a consumer worker. */
export interface CollectedSlotUpsert {
  contributionId: string;
  visible: boolean;
  forms: { text: string; style?: string }[];
  action?: Record<string, unknown>;
  /** Protocol 1.4: the viewer the content is addressed to. */
  viewer?: string;
}

/** A collected inbox upsert from a consumer worker. */
export interface CollectedInbox {
  contributionId: string;
  item: unknown;
}

/** A collected inbox retract from a consumer worker. */
export interface CollectedInboxRetract {
  contributionId: string;
  itemId: string;
}

/** A collected activity item from a (commercial) consumer worker. */
export interface CollectedActivity {
  contributionId: string;
  item: unknown;
}

/** Everything a live consumer produced during activation. */
export interface ConsumerArtifacts {
  pluginId: string;
  threadId: number;
  webFrames: CollectedFrame[];
  inbox: CollectedInbox[];
  inboxRetracts: CollectedInboxRetract[];
  activity: CollectedActivity[];
}

/**
 * Where a collected artifact originated (X9b-2): the tenancy tier + bound tenant
 * of the worker that produced it, so the live host can tag each emitted frame with
 * the tenant it belongs to (tenant tier) or fan a shared-tier frame to every
 * enabled tenant.
 */
export interface FrameOrigin {
  /** The bound tenant, or `undefined` for a shared-tier execution. */
  tenant: string | undefined;
  /** The tenancy tier this worker runs in. */
  scope: TenancyScope;
  /** The worker thread id (a shared execution runs in exactly one thread). */
  threadId: number;
}

interface WorkerRec {
  pluginId: string;
  ctx: CallContext;
  scope: TenancyScope;
  role: 'provider' | 'consumer';
  worker: Worker;
  threadId: number;
  // provider:
  interface?: ServiceInterface;
  implName?: string;
  /** The `repo.provider` value this forge supports; undefined ⇒ supports all. */
  forge?: string;
  pendingResults: Map<string, { resolve: (v: unknown) => void; reject: (e: Error) => void }>;
  // consumer:
  consumes?: ConsumeRequirement[];
  webFrames: CollectedFrame[];
  inbox: CollectedInbox[];
  inboxRetracts: CollectedInboxRetract[];
  activity: CollectedActivity[];
  /** The span of each panel the plugin declared or registered. */
  spans: PanelSpans;
  /** The plugin's declared options (protocol 1.2). */
  optionDecls: PluginOptionDecl[];
  /** The options this worker was last given (`ctx.options` in the worker). */
  options: PluginOptionValues;
}

interface RateWindow {
  start: number;
  count: number;
}

export interface LiveServiceHostOptions {
  caps: CapabilityBroker;
  /** Logical clock for deterministic rate windows (default `Date.now`). */
  now?: () => number;
  /**
   * Called for every web frame a consumer worker pushes — during activation AND
   * after, once the session is kept live for the LiveView event round-trip
   * (X7). The live WebUI host uses this to stream each frame onto the SSE
   * fan-out as it is produced; the batch (X5) tests ignore it and read the
   * collected {@link ConsumerArtifacts.webFrames} snapshot instead.
   */
  onConsumerFrame?: (pluginId: string, frame: CollectedFrame, origin: FrameOrigin) => void;
  /**
   * Called for every **TUI** (ANSI) panel frame a consumer worker pushes (X8b).
   * The live host uses this to stream each `panel/tui/frame` up to the server so
   * the `ah-tui` dashboard can re-composite it through the frozen VT compositor.
   */
  onConsumerTuiFrame?: (pluginId: string, frame: CollectedFrame, origin: FrameOrigin) => void;
  /**
   * Called for every host-managed inline **slot** frame a consumer worker pushes
   * (X8b). The live host streams each `slot/frame` up to the server; the
   * consuming surface places + clamps it into its host-managed location.
   */
  onConsumerSlotFrame?: (pluginId: string, slot: CollectedSlot, origin: FrameOrigin) => void;
  /**
   * Called for every `slot/upsert` (protocol 1.1) a consumer worker sends —
   * during activation AND after it, as the plugin updates its widget.
   */
  onConsumerSlotUpsert?: (
    pluginId: string,
    upsert: CollectedSlotUpsert,
    origin: FrameOrigin,
  ) => void;
  /**
   * Called for every inbox `upsert` a consumer worker pushes — during activation
   * AND after, once the session is kept live for the X7b LiveView round-trip. The
   * live WebUI host uses this to feed each item into its host-owned inbox model
   * and re-broadcast the ordered card snapshot as items arrive.
   */
  onConsumerInbox?: (pluginId: string, item: CollectedInbox, origin: FrameOrigin) => void;
  /** Called for every inbox `retract` a consumer worker pushes (X7b). */
  onConsumerInboxRetract?: (
    pluginId: string,
    retract: CollectedInboxRetract,
    origin: FrameOrigin,
  ) => void;
  /**
   * Called for every activity item a (commercial) consumer worker pushes (X7b).
   * The live WebUI host uses this to feed the host-owned, host-sanitized activity
   * feed. Never invoked for a plugin that was refused on an OSS deployment.
   */
  onConsumerActivity?: (pluginId: string, item: CollectedActivity, origin: FrameOrigin) => void;
  /**
   * Called for every report raised while resolving a worker's options
   * (protocol 1.2): `plugin_option_invalid` (a configured value did not fit its
   * declaration, so the worker got the default) and `plugin_option_missing` (a
   * required option has no value and no default). A report never carries the
   * value.
   */
  onOptionDiagnostic?: (diagnostic: PluginOptionDiagnostic) => void;
  /**
   * Where a granted plugin's `ctx.sessions.list` is answered (protocol 1.3,
   * `sessions.read`): the live host (`serve.ts`) asks the core over its
   * `sessions/query` → `sessions/result` round-trip. Called only after the
   * broker authorized the capability for the worker's tenant; never for a
   * shared-tier worker. Without it every read is refused as `unavailable`.
   */
  sessionsSource?: (request: SessionsRequest) => Promise<SessionsAnswer>;
  /**
   * Where a granted plugin's `ctx.repositories.query` is answered (protocol
   * 1.7, `repositories.read`): the live host (`serve.ts`) asks the core over
   * its `repositories/query` → `repositories/result` round-trip. Called only
   * after the broker authorized the capability for the worker's tenant; never
   * for a shared-tier worker. Without it every read is refused as
   * `unavailable`.
   */
  repositoriesSource?: (request: RepositoriesRequest) => Promise<RepositoriesAnswer>;
  /**
   * Where a granted plugin's `ctx.repositories.registerInterest` goes
   * (protocol 1.7): the live host asks the core over its
   * `repositories/register` → `repositories/register-result` round-trip, and
   * the core checks the plugin's options and the cap. Never called for a
   * shared-tier worker. Without it every registration is `unavailable`.
   */
  repositoryInterestSource?: (
    request: RepositoryInterestRequest,
  ) => Promise<RepositoryInterestAnswer>;
  /**
   * Where a granted plugin's `ctx.repositories.compare` is answered (protocol
   * 1.8): the live host asks the core over its `repositories/compare` →
   * `repositories/compare-result` round-trip. Never called for a shared-tier
   * worker or a malformed comparison. Without it every comparison is
   * `unavailable`.
   */
  repositoryCompareSource?: (request: RepositoryCompareRequest) => Promise<RepositoryCompareAnswer>;
  /**
   * The providers the core implements (protocol 1.6), listed to consumers that
   * require the interface at minor 1 or later. Default: the recorded
   * `core:github` when the environment selects one (tests), else the core
   * providers the supervisor named in `AH_PLUGIN_HOST_CORE_PROVIDERS`.
   */
  coreProviders?: CoreProviderDecl[];
  /**
   * Where a call to a core provider goes, after the broker's checks. Without
   * one every such call is refused as `unavailable`. Default: the recorded
   * `core:github` when the environment selects one.
   */
  coreServiceSource?: CoreServiceSource;
  /**
   * Where a plugin's `ctx.intents.run` is decided (protocol 1.5,
   * specs/Intents.md § Capabilities, "Using"): the live host (`serve.ts`)
   * asks the core over its `intent/run` → `intent/result` round-trip, and the
   * core checks the Extension's grant. Never called for a shared-tier worker.
   * Without it every intent is refused as `unavailable`.
   */
  intentsSource?: (request: IntentRequest) => Promise<IntentAnswer>;
  /**
   * The host's state root (PF-AREQ6, PF-AREQ7; `plugin-storage.ts`
   * `resolveStateRoot`): where a granted plugin's `storage` directory and its
   * time series live. Without it both capabilities answer `unavailable`.
   */
  stateRoot?: string | null;
  /**
   * The time-series store over {@link stateRoot} (default: one with the
   * specified retention). Tests inject one with a small cap or a clock.
   */
  timeseriesStore?: TimeseriesStore;
}

/**
 * One intent the host forwards to the core (protocol 1.5): the plugin, the
 * tenant its worker runs for, the URL and, when the plugin acts for one, the
 * viewer it was told of. The core, not the host, checks the grant.
 */
export interface IntentRequest {
  pluginId: string;
  tenant: string;
  url: string;
  viewer?: string;
}

/** The core's answer to an {@link IntentRequest}. */
export type IntentAnswer = { ok: true } | { ok: false; code: IntentsErrorCode; error: string };

/** The longest intent URL a plugin may send, in bytes (the protocol's limit). */
export const INTENT_URL_MAX_BYTES = 2048;

/**
 * Whether `url` can be an intent URL: a string of at most
 * {@link INTENT_URL_MAX_BYTES} bytes naming the `agent-harbor` scheme. The
 * core parses it; this only keeps an oversized or foreign value off the wire.
 */
export function isIntentUrl(url: unknown): url is string {
  return (
    typeof url === 'string' &&
    Buffer.byteLength(url, 'utf8') <= INTENT_URL_MAX_BYTES &&
    /^agent-harbor:\/\//i.test(url)
  );
}

/**
 * One `sessions.read` request the host forwards to the core (protocol 1.3): a
 * plugin the broker granted the capability asks for the sessions of the tenant
 * its worker runs for. The host has already checked the grant and the tier.
 */
export interface SessionsRequest {
  pluginId: string;
  tenant: string;
  query: SessionsQuery;
}

/** The core's answer to a {@link SessionsRequest}, or why it refused. */
export type SessionsAnswer =
  | { ok: true; sessions: PluginSession[] }
  | { ok: false; code: SessionsErrorCode; error: string };

/**
 * One `repositories.read` request the host forwards to the core (protocol
 * 1.7): a plugin the broker granted the capability asks about one repository
 * of the tenant its worker runs for. The host has already checked the grant,
 * the tier and the request's shape; the core canonicalizes the URL.
 */
export interface RepositoriesRequest {
  pluginId: string;
  tenant: string;
  url: string;
  relations: RepositoryRelationQuery[];
  /** Protocol 1.8: list only the branches starting with this. */
  branchPrefix?: string;
}

/**
 * One `repositories.compare` request the host forwards to the core (protocol
 * 1.8): exactly one of `heads` and `branchPrefix` is set, the host has
 * checked the limits, and the core checks them again.
 */
export interface RepositoryCompareRequest {
  pluginId: string;
  tenant: string;
  url: string;
  base: string;
  heads?: string[];
  branchPrefix?: string;
}

/** The core's answer to a {@link RepositoryCompareRequest}. */
export type RepositoryCompareAnswer =
  | { ok: true; comparison: RepositoryComparison }
  | { ok: false; code: RepositoriesErrorCode; error: string };

/** The core's answer to a {@link RepositoriesRequest}, or why it refused. */
export type RepositoriesAnswer =
  | { ok: true; state: RepositoryState }
  | { ok: false; code: RepositoriesErrorCode; error: string };

/** One interest registration the host forwards to the core (protocol 1.7). */
export interface RepositoryInterestRequest {
  pluginId: string;
  tenant: string;
  url: string;
}

/** The core's answer to a {@link RepositoryInterestRequest}. */
export type RepositoryInterestAnswer =
  | { ok: true; canonical: string }
  | { ok: false; code: RepositoriesErrorCode; error: string };

/** The longest repository URL a plugin may name, in bytes (the protocol's limit). */
export const REPOSITORY_URL_MAX_BYTES = 2048;
/** The most relations one query may ask for (the protocol's limit). */
export const REPOSITORY_RELATIONS_MAX = 64;
/** The longest branch prefix, and the longest revision, in bytes (protocol 1.8). */
export const REPOSITORY_BRANCH_PREFIX_MAX_BYTES = 255;
/** The longest revision a comparison names, in bytes. */
export const REPOSITORY_REVISION_MAX_BYTES = 255;
/** The most heads one comparison may list (protocol 1.8). */
export const REPOSITORY_COMPARE_HEADS_MAX = 64;

/** Whether `value` is a string of `min` to `max` UTF-8 bytes. */
function stringOfBytes(value: unknown, min: number, max: number): value is string {
  if (typeof value !== 'string') return false;
  const bytes = Buffer.byteLength(value, 'utf8');
  return bytes >= min && bytes <= max;
}

/**
 * A query's or comparison's branch prefix: `undefined` when absent, `null`
 * when it is not a string of at most {@link REPOSITORY_BRANCH_PREFIX_MAX_BYTES}.
 */
export function branchPrefixOf(value: unknown): string | undefined | null {
  if (value === undefined) return undefined;
  return stringOfBytes(value, 0, REPOSITORY_BRANCH_PREFIX_MAX_BYTES) ? value : null;
}

/**
 * The heads of a `ctx.repositories.compare`, checked as the core checks them:
 * exactly one of a list of at most {@link REPOSITORY_COMPARE_HEADS_MAX}
 * revisions (each 1 to 255 bytes) and a branch prefix, with a base of 1 to
 * 255 bytes. `undefined` when malformed.
 */
export function comparisonOf(
  base: unknown,
  heads: unknown,
  branchPrefix: unknown,
): { base: string; heads: string[] } | { base: string; branchPrefix: string } | undefined {
  if (!stringOfBytes(base, 1, REPOSITORY_REVISION_MAX_BYTES)) return undefined;
  const prefix = branchPrefixOf(branchPrefix);
  if (prefix === null) return undefined;
  if (heads === undefined) return prefix === undefined ? undefined : { base, branchPrefix: prefix };
  if (prefix !== undefined) return undefined;
  if (!Array.isArray(heads) || heads.length > REPOSITORY_COMPARE_HEADS_MAX) return undefined;
  const list = heads as unknown[];
  if (!list.every(h => stringOfBytes(h, 1, REPOSITORY_REVISION_MAX_BYTES))) return undefined;
  return { base, heads: list as string[] };
}

/**
 * The relations of a `ctx.repositories.query`, reduced to their fields, or
 * `undefined` when one is not a relation (an unknown kind, a revision that is
 * not a non-empty string) or there are more than
 * {@link REPOSITORY_RELATIONS_MAX}. The core checks them again.
 */
export function relationsOf(value: unknown): RepositoryRelationQuery[] | undefined {
  if (value === undefined) return [];
  if (!Array.isArray(value) || value.length > REPOSITORY_RELATIONS_MAX) return undefined;
  const out: RepositoryRelationQuery[] = [];
  const rev = (v: unknown): v is string => typeof v === 'string' && v.length > 0;
  for (const item of value as unknown[]) {
    const r = (item ?? {}) as Record<string, unknown>;
    if (r['kind'] === 'ahead-behind' && rev(r['a']) && rev(r['b'])) {
      out.push({ kind: 'ahead-behind', a: r['a'], b: r['b'] });
    } else if (r['kind'] === 'contains' && rev(r['tip']) && rev(r['commit'])) {
      out.push({ kind: 'contains', tip: r['tip'], commit: r['commit'] });
    } else {
      return undefined;
    }
  }
  return out;
}

/** Whether `status` can be a session status word (the core's `is_status_word`). */
export function isStatusWord(status: string): boolean {
  return /^[a-z0-9_-]{1,32}$/.test(status);
}

/** The {@link FrameOrigin} of a worker record (its tenancy tier + bound tenant). */
function originOf(rec: WorkerRec): FrameOrigin {
  return { tenant: rec.ctx.tenant, scope: rec.scope, threadId: rec.threadId };
}

/** Read + parse a plugin's `ah-plugin.json`. */
function readManifest(dir: string): Record<string, unknown> {
  return JSON.parse(readFileSync(join(dir, 'ah-plugin.json'), 'utf8')) as Record<string, unknown>;
}

/**
 * The live host service registry + broker over `worker_threads`. Providers and
 * consumers are separate real workers; every cross-plugin call is a brokered wire
 * round-trip.
 */
export class LiveServiceHost {
  private readonly caps: CapabilityBroker;
  private readonly now: () => number;
  private readonly onConsumerFrame:
    | ((pluginId: string, frame: CollectedFrame, origin: FrameOrigin) => void)
    | undefined;
  private readonly onConsumerTuiFrame:
    | ((pluginId: string, frame: CollectedFrame, origin: FrameOrigin) => void)
    | undefined;
  private readonly onConsumerSlotFrame:
    | ((pluginId: string, slot: CollectedSlot, origin: FrameOrigin) => void)
    | undefined;
  private readonly onConsumerSlotUpsert:
    | ((pluginId: string, upsert: CollectedSlotUpsert, origin: FrameOrigin) => void)
    | undefined;
  private readonly onConsumerInbox:
    | ((pluginId: string, item: CollectedInbox, origin: FrameOrigin) => void)
    | undefined;
  private readonly onConsumerInboxRetract:
    | ((pluginId: string, retract: CollectedInboxRetract, origin: FrameOrigin) => void)
    | undefined;
  private readonly onConsumerActivity:
    | ((pluginId: string, item: CollectedActivity, origin: FrameOrigin) => void)
    | undefined;
  private readonly onOptionDiagnostic: ((d: PluginOptionDiagnostic) => void) | undefined;
  private readonly sessionsSource:
    | ((request: SessionsRequest) => Promise<SessionsAnswer>)
    | undefined;
  private readonly repositoriesSource:
    | ((request: RepositoriesRequest) => Promise<RepositoriesAnswer>)
    | undefined;
  private readonly repositoryInterestSource:
    | ((request: RepositoryInterestRequest) => Promise<RepositoryInterestAnswer>)
    | undefined;
  private readonly repositoryCompareSource:
    | ((request: RepositoryCompareRequest) => Promise<RepositoryCompareAnswer>)
    | undefined;
  private readonly coreProviders: CoreProviderDecl[];
  private readonly coreServiceSource: CoreServiceSource | undefined;
  private readonly intentsSource: ((request: IntentRequest) => Promise<IntentAnswer>) | undefined;
  private readonly stateRoot: string | null;
  private readonly timeseriesStore: TimeseriesStore | null;
  /**
   * The configured option values per `(tenant, plugin)`: the tenant's
   * `extensions.<name>.options` object, unresolved (protocol 1.2).
   */
  private readonly configuredOptions = new Map<string, Readonly<Record<string, unknown>>>();
  private readonly workers = new Map<string, WorkerRec>();
  private readonly secrets = new Map<string, string>(); // `${tenant} ${name}` → value
  private readonly limits = new Map<string, RateLimit>();
  private readonly windows = new Map<string, RateWindow>();
  private readonly log: BrokeredCall[] = [];
  private callSeq = 0;
  /**
   * Live event subscriptions (F3), keyed by a HOST-minted, globally-unique `subId`.
   * The subId is minted here — never by a consumer worker — so two tenants' consumers
   * can never collide, and a provider worker's emitted `providerEvent` is routed only
   * to the one consumer that owns that subId.
   */
  private readonly subscriptions = new Map<
    string,
    { consumer: WorkerRec; provider: WorkerRec; tenant: string }
  >();
  private subSeq = 0;
  private deliverySeq = 0;

  constructor(opts: LiveServiceHostOptions) {
    this.caps = opts.caps;
    this.now = opts.now ?? (() => Date.now());
    this.onConsumerFrame = opts.onConsumerFrame;
    this.onConsumerTuiFrame = opts.onConsumerTuiFrame;
    this.onConsumerSlotFrame = opts.onConsumerSlotFrame;
    this.onConsumerSlotUpsert = opts.onConsumerSlotUpsert;
    this.onConsumerInbox = opts.onConsumerInbox;
    this.onConsumerInboxRetract = opts.onConsumerInboxRetract;
    this.onConsumerActivity = opts.onConsumerActivity;
    this.onOptionDiagnostic = opts.onOptionDiagnostic;
    this.sessionsSource = opts.sessionsSource;
    this.repositoriesSource = opts.repositoriesSource;
    this.repositoryInterestSource = opts.repositoryInterestSource;
    this.repositoryCompareSource = opts.repositoryCompareSource;
    // A recording the environment selects (tests only) answers `core:github`
    // in-process; otherwise the core providers are the ones the supervisor named.
    const recorded =
      opts.coreProviders === undefined && opts.coreServiceSource === undefined
        ? recordedCoreServicesFromEnv()
        : undefined;
    this.coreProviders = opts.coreProviders ?? recorded?.providers ?? coreProvidersFromEnv();
    this.coreServiceSource = opts.coreServiceSource ?? recorded?.source;
    this.intentsSource = opts.intentsSource;
    this.stateRoot = opts.stateRoot ?? null;
    this.timeseriesStore =
      opts.timeseriesStore ??
      (this.stateRoot !== null ? new TimeseriesStore(this.stateRoot) : null);
  }

  /**
   * Record a tenant's configured option values for a plugin (the enablement
   * projection's `options[tenant][plugin]`), used when that plugin's workers for
   * that tenant are spawned. Call before starting them; for a running worker use
   * {@link updateOptions}.
   */
  setConfiguredOptions(
    tenant: string,
    pluginId: string,
    values: Readonly<Record<string, unknown>> | undefined,
  ): void {
    const key = this.workerKey(tenant, pluginId);
    if (values && typeof values === 'object' && !Array.isArray(values)) {
      this.configuredOptions.set(key, values);
    } else {
      this.configuredOptions.delete(key);
    }
  }

  /**
   * Apply a `plugin/options` update (protocol 1.2): record the tenant's new
   * configured values for `pluginId`, re-resolve the options of that plugin's
   * running tenant-tier worker(s) for that tenant, and send each worker whose
   * resolved object changed an `optionsChanged` message. The worker is not
   * restarted. A shared-tier worker has no tenant and keeps its defaults; no
   * other tenant's worker is touched. Returns how many workers were told.
   */
  updateOptions(
    tenant: string,
    pluginId: string,
    values: Readonly<Record<string, unknown>> | undefined,
  ): number {
    this.setConfiguredOptions(tenant, pluginId, values);
    let told = 0;
    for (const rec of this.workers.values()) {
      if (rec.pluginId !== pluginId || rec.scope !== 'tenant' || rec.ctx.tenant !== tenant) {
        continue;
      }
      const next = this.resolveOptionsFor(rec.pluginId, rec.optionDecls, tenant, rec.scope);
      if (sameOptionValues(next, rec.options)) continue;
      rec.options = next;
      this.post(rec, { type: 'optionsChanged', options: next });
      told += 1;
    }
    return told;
  }

  /** The options a running worker was last given (for test assertions). */
  optionsOf(pluginId: string, tenant?: string): PluginOptionValues | undefined {
    return this.findWorker(pluginId, tenant)?.options;
  }

  /**
   * Resolve a worker's options: a tenant-tier worker from its tenant's configured
   * values, a shared-tier worker from the defaults only. Reports go to
   * {@link onOptionDiagnostic}.
   */
  private resolveOptionsFor(
    pluginId: string,
    decls: PluginOptionDecl[],
    tenant: string | undefined,
    scope: TenancyScope,
  ): PluginOptionValues {
    const shared = scope === 'shared' || tenant === undefined;
    const configured = shared
      ? undefined
      : this.configuredOptions.get(this.workerKey(tenant, pluginId));
    const { options, diagnostics } = resolvePluginOptions(
      pluginId,
      decls,
      configured,
      shared ? 'shared' : `tenant:${tenant}`,
    );
    for (const d of diagnostics) this.onOptionDiagnostic?.(d);
    return options;
  }

  /**
   * The composite key a worker is stored under (X9b-2). A plugin can run in several
   * executions at once — one shared execution and one per enabled tenant — so the
   * plugin id alone is not unique; the key includes the tenancy dimension.
   */
  private workerKey(tenant: string | undefined, plugin: string): string {
    return `${tenant ?? ' shared'}${SEP}${plugin}`;
  }

  /** Find a live worker for `plugin`: the one bound to `tenant`, else any. */
  private findWorker(plugin: string, tenant?: string): WorkerRec | undefined {
    if (tenant !== undefined) return this.workers.get(this.workerKey(tenant, plugin));
    for (const rec of this.workers.values()) if (rec.pluginId === plugin) return rec;
    return undefined;
  }

  /**
   * Forward a `contribution/event` down to a still-live consumer worker (the X7
   * LiveView round-trip). The consumer's registered `onEvent` handler updates
   * state and pushes a new web frame, delivered via {@link onConsumerFrame}. When
   * a plugin runs for several tenants (X9b-2), `tenant` selects the right worker;
   * omitting it targets any live consumer for that plugin (single-tenant default).
   */
  sendConsumerEvent(pluginId: string, event: ContributionEvent, tenant?: string): void {
    const rec = this.findWorker(pluginId, tenant);
    if (!rec || rec.role !== 'consumer') {
      throw new Error(`no live consumer worker ${pluginId}`);
    }
    this.post(rec, { type: 'event', event });
  }

  /**
   * Deliver a verified inbound forge webhook (F3) to the provider worker for
   * `(tenant, pluginId)`. The provider normalizes it and emits to any live sinks;
   * events flow back through {@link onWorkerMessage} to the subscribed consumers of
   * THIS tenant only. Returns whether a matching provider worker was found (so the
   * caller/test can assert the delivery landed on a running provider). Tenant is
   * the security boundary: a webhook for tenant A is delivered only to A's provider
   * worker, whose sinks belong to A's consumers — B's provider worker is never
   * touched, so B can never observe A's event.
   */
  deliverWebhook(pluginId: string, tenant: string, event: string, payload: unknown): boolean {
    const provider = this.findWorker(pluginId, tenant);
    if (!provider || provider.role !== 'provider') return false;
    const deliveryId = `wh${this.deliverySeq++}`;
    this.post(provider, { type: 'webhookDeliver', deliveryId, event, payload });
    return true;
  }

  /** Store a secret value the host may inject into a granted provider worker. */
  setSecret(tenant: string, name: string, value: string): void {
    this.secrets.set(`${tenant} ${name}`, value);
  }

  /** Set a per-`(tenant, consumer, interface)` rate limit at the broker boundary. */
  setRateLimit(tenant: string, consumer: string, iface: string, limit: RateLimit): void {
    this.limits.set(`${tenant} ${consumer} ${iface}`, limit);
  }

  /** The immutable audit log of brokered hops (a copy). */
  callLog(): BrokeredCall[] {
    return this.log.slice();
  }

  /** The live thread id a running plugin worker occupies (for test assertions). */
  threadIdOf(pluginId: string, tenant?: string): number | undefined {
    return this.findWorker(pluginId, tenant)?.threadId;
  }

  /**
   * Start a **provider** plugin: spawn its worker with ONLY its own granted
   * secrets injected, register its `provides` interface, and resolve once it
   * activates. The provider's secrets are never handed to any consumer.
   */
  async startProvider(dir: string, tenant: string, scope: TenancyScope = 'tenant'): Promise<void> {
    const manifest = readManifest(dir);
    const pluginId = String(manifest['id']);
    const provides = parseProvides(manifest);
    const decl = provides[0];
    if (!decl) throw new Error(`provider ${pluginId} declares no provides[]`);

    // Inject only this provider's granted secrets.
    const grants = this.caps.grants({ tenant, plugin: pluginId });
    const injected: Record<string, string> = {};
    for (const name of grants?.secrets ?? []) {
      const v = this.secrets.get(`${tenant} ${name}`);
      if (v !== undefined) injected[name] = v;
    }

    // A `forge` field in the provides entry declares which repos it supports.
    const provideRaw = Array.isArray(manifest['provides'])
      ? (manifest['provides'] as Record<string, unknown>[])[0]
      : undefined;
    const forge =
      typeof provideRaw?.['forge'] === 'string' ? (provideRaw['forge'] as string) : undefined;

    await this.spawn(dir, manifest, pluginId, tenant, scope, 'provider', injected, rec => {
      // Set role fields SYNCHRONOUSLY, before any worker message is processed, so
      // a consumer resolving providers mid-activation always sees them.
      rec.interface = decl.interface;
      rec.implName = decl.implName;
      if (forge !== undefined) rec.forge = forge;
    });
  }

  /**
   * Start a **consumer** plugin: bind its `consumes`, spawn its worker with NO
   * secrets, and resolve once it activates — returning the panel frames + inbox
   * items it produced by composing the providers over the wire.
   */
  async startConsumer(
    dir: string,
    tenant: string | undefined,
    scope: TenancyScope = 'tenant',
  ): Promise<ConsumerArtifacts> {
    const manifest = readManifest(dir);
    const pluginId = String(manifest['id']);
    const consumes = parseConsumes(manifest);
    // Bind `consumes` SYNCHRONOUSLY before the worker's activate() can round-trip:
    // the consumer calls listProviders/invokeService during activation.
    const rec = await this.spawn(dir, manifest, pluginId, tenant, scope, 'consumer', {}, r => {
      r.consumes = consumes;
    });
    return {
      pluginId,
      threadId: rec.threadId,
      webFrames: rec.webFrames,
      inbox: rec.inbox,
      inboxRetracts: rec.inboxRetracts,
      activity: rec.activity,
    };
  }

  /** Terminate every worker. */
  async shutdown(): Promise<void> {
    await Promise.all([...this.workers.values()].map(r => r.worker.terminate()));
    this.workers.clear();
  }

  // -------------------------------------------------------------------------

  private spawn(
    dir: string,
    manifest: Record<string, unknown>,
    pluginId: string,
    tenant: string | undefined,
    scope: TenancyScope,
    role: 'provider' | 'consumer',
    secrets: Record<string, string>,
    setup: (rec: WorkerRec) => void,
  ): Promise<WorkerRec> {
    const main = typeof manifest['main'] === 'string' ? (manifest['main'] as string) : 'index.mjs';
    // A manifest whose options declaration is invalid is refused, as install
    // refuses it: the plugin would otherwise run on settings it cannot read.
    const { decls: optionDecls, errors } = parseOptionDecls(pluginId, manifest);
    if (errors.length > 0) {
      return Promise.reject(new Error(`invalid options: ${errors.join('; ')}`));
    }
    const options = this.resolveOptionsFor(pluginId, optionDecls, tenant, scope);
    const worker = new Worker(fileURLToPath(WORKER_URL), {
      workerData: {
        pluginDir: dir,
        main,
        pluginId,
        clock: DEFAULT_CLOCK,
        secrets,
        tenant,
        scope,
        options,
      },
    });
    const rec: WorkerRec = {
      pluginId,
      ctx: tenant === undefined ? { plugin: pluginId } : { tenant, plugin: pluginId },
      scope,
      role,
      worker,
      threadId: worker.threadId,
      pendingResults: new Map(),
      webFrames: [],
      inbox: [],
      inboxRetracts: [],
      activity: [],
      spans: new PanelSpans(pluginId, manifest),
      optionDecls,
      options,
    };
    // Configure role fields synchronously, before the worker's messages are
    // handled on the event loop.
    setup(rec);
    this.workers.set(this.workerKey(tenant, pluginId), rec);

    return new Promise<WorkerRec>((resolve, reject) => {
      let settled = false;
      worker.on('message', (m: WorkerToHost) =>
        this.onWorkerMessage(
          rec,
          m,
          () => {
            if (!settled) {
              settled = true;
              resolve(rec);
            }
          },
          err => {
            if (!settled) {
              settled = true;
              reject(err);
            }
          },
        ),
      );
      worker.on('error', err => {
        if (!settled) {
          settled = true;
          reject(err);
        }
      });
      worker.on('exit', code => {
        if (!settled && code !== 0) {
          settled = true;
          reject(new Error(`worker ${pluginId} exited with code ${code}`));
        }
      });
    });
  }

  private post(rec: WorkerRec, msg: HostToWorker): void {
    rec.worker.postMessage(msg);
  }

  private onWorkerMessage(
    rec: WorkerRec,
    m: WorkerToHost,
    onReady: () => void,
    onError: (e: Error) => void,
  ): void {
    switch (m.type) {
      case 'ready':
        onReady();
        break;
      case 'error':
        onError(new Error(m.message));
        break;
      case 'registerPanel':
        rec.spans.register(m.panel);
        break;
      case 'webFrame': {
        const span = rec.spans.spanOf(m.contributionId);
        const frame: CollectedFrame = {
          contributionId: m.contributionId,
          html: m.html,
          ...(span ? { span } : {}),
        };
        rec.webFrames.push(frame);
        if (rec.role === 'consumer') this.onConsumerFrame?.(rec.pluginId, frame, originOf(rec));
        break;
      }
      case 'tuiFrame': {
        const frame: CollectedFrame = { contributionId: m.contributionId, ansi: m.ansi };
        rec.webFrames.push(frame);
        if (rec.role === 'consumer') this.onConsumerTuiFrame?.(rec.pluginId, frame, originOf(rec));
        break;
      }
      case 'slotFrame': {
        const slot: CollectedSlot = {
          contributionId: m.contributionId,
          location: m.location,
          box: m.box,
          ...(m.web !== undefined ? { web: m.web } : {}),
          ...(m.tui !== undefined ? { tui: m.tui } : {}),
        };
        if (rec.role === 'consumer') this.onConsumerSlotFrame?.(rec.pluginId, slot, originOf(rec));
        break;
      }
      case 'slotUpsert': {
        const upsert: CollectedSlotUpsert = {
          contributionId: m.contributionId,
          visible: m.visible,
          forms: m.forms,
          ...(m.action !== undefined ? { action: m.action as Record<string, unknown> } : {}),
          ...(typeof m.viewer === 'string' ? { viewer: m.viewer } : {}),
        };
        if (rec.role === 'consumer') {
          this.onConsumerSlotUpsert?.(rec.pluginId, upsert, originOf(rec));
        }
        break;
      }
      case 'inboxUpsert': {
        const item: CollectedInbox = { contributionId: m.contributionId, item: m.item };
        rec.inbox.push(item);
        if (rec.role === 'consumer') this.onConsumerInbox?.(rec.pluginId, item, originOf(rec));
        break;
      }
      case 'inboxRetract': {
        const retract: CollectedInboxRetract = {
          contributionId: m.contributionId,
          itemId: m.itemId,
        };
        rec.inboxRetracts.push(retract);
        if (rec.role === 'consumer')
          this.onConsumerInboxRetract?.(rec.pluginId, retract, originOf(rec));
        break;
      }
      case 'activityItem': {
        const item: CollectedActivity = { contributionId: m.contributionId, item: m.item };
        rec.activity.push(item);
        if (rec.role === 'consumer') this.onConsumerActivity?.(rec.pluginId, item, originOf(rec));
        break;
      }
      case 'listProviders':
        this.post(rec, {
          type: 'providersList',
          queryId: m.queryId,
          providers: this.resolveProviders(rec, m.interface, m.repo),
        });
        break;
      case 'serviceCall':
        this.brokerCall(rec, m.callId, m.interface, m.provider, m.method, m.args);
        break;
      case 'serviceResult': {
        // The provider worker `rec` answered a brokered service/invoke.
        const pending = rec.pendingResults.get(m.requestId);
        if (pending) {
          rec.pendingResults.delete(m.requestId);
          if (m.error !== undefined) pending.reject(new Error(m.error));
          else pending.resolve(m.value);
        }
        break;
      }
      // --- Protocol 1.3: sessions.read ---
      case 'sessionsQuery':
        void this.answerSessions(rec, m.reqId, m.query);
        break;
      // --- Protocol 1.7: repositories.read ---
      case 'repositoriesQuery':
        void this.answerRepositories(rec, m.reqId, m.url, m.query);
        break;
      case 'repositoriesRegister':
        void this.answerRepositoryInterest(rec, m.reqId, m.url);
        break;
      // --- Protocol 1.8: repositories.read comparisons ---
      case 'repositoriesCompare':
        void this.answerRepositoryCompare(rec, m);
        break;
      // --- PF-AREQ6 / PF-AREQ7: the host's stores ---
      case 'timeseriesAppend':
      case 'timeseriesQuery':
      case 'storageDir':
        void this.answerStore(rec, m);
        break;
      // --- Protocol 1.5: the intents layer ---
      case 'intentRun':
        void this.answerIntent(rec, m.reqId, m.url, m.viewer);
        break;
      // --- F3: live event subscriptions ---
      case 'subscribe':
        this.openSubscription(rec, m.reqId, m.interface, m.provider, m.repo);
        break;
      case 'unsubscribe': {
        const sub = this.subscriptions.get(m.subId);
        // Only the consumer that owns the subscription may cancel it.
        if (sub && sub.consumer === rec) {
          this.subscriptions.delete(m.subId);
          this.post(sub.provider, { type: 'providerUnsubscribe', subId: m.subId });
        }
        break;
      }
      case 'providerEvent': {
        // A provider worker emitted a normalized event for a live subscription.
        const sub = this.subscriptions.get(m.subId);
        // Route ONLY if this event came from the provider worker that owns the
        // subscription (same plugin AND same tenant) — defense in depth against a
        // provider worker addressing another tenant's subscription.
        if (sub && sub.provider === rec && sub.consumer.ctx.tenant === sub.tenant) {
          this.post(sub.consumer, { type: 'forgeEvent', subId: m.subId, event: m.event });
        }
        break;
      }
      default:
        break;
    }
  }

  /**
   * Open a live subscription (F3): validate it exactly like a brokered call
   * (consumer enabled, consumes the interface, a provider of the SAME tenant
   * exists), mint a host-unique subId, activate it in the provider worker, and
   * answer the consumer. Denied subscriptions never mint a subId, so a delivered
   * webhook can reach no consumer that was not authorized.
   */
  private openSubscription(
    consumer: WorkerRec,
    reqId: string,
    iface: string,
    providerId: string,
    repo: RepoRef,
  ): void {
    const fail = (error: string) =>
      this.post(consumer, { type: 'subscribeResponse', reqId, ok: false, error });

    const tenant = consumer.ctx.tenant;
    if (tenant === undefined) {
      return fail(
        `shared-tier consumer ${consumer.pluginId} cannot subscribe to tenant-scoped events`,
      );
    }
    if (!this.caps.isEnabled(tenant, consumer.pluginId)) {
      return fail(`consumer ${consumer.pluginId} not enabled`);
    }
    // The consumer must consume this interface.
    const binding = (consumer.consumes ?? []).find(c => c.interface === iface);
    if (!binding) {
      return fail(`consumer ${consumer.pluginId} does not consume ${iface}`);
    }
    // A provider of the SAME tenant with a negotiable version.
    const provider = this.findWorker(providerId, tenant);
    if (
      !provider ||
      provider.role !== 'provider' ||
      provider.ctx.tenant !== tenant ||
      !provider.interface ||
      provider.interface.name !== iface ||
      !negotiateInterface(binding.req, provider.interface.version)
    ) {
      return fail(`no provider ${providerId} for ${iface}`);
    }
    const subId = `sub${this.subSeq++}`;
    this.subscriptions.set(subId, { consumer, provider, tenant });
    this.post(provider, { type: 'providerSubscribe', subId, repo });
    this.post(consumer, { type: 'subscribeResponse', reqId, subId, ok: true });
  }

  /**
   * Answer a worker's `ctx.timeseries.append` / `.query` (PF-AREQ6) or
   * `ctx.storage.dir` (PF-AREQ7). The broker authorizes the capability for the
   * worker's context first (a shared-tier worker is refused before any grant
   * is read, a plugin without the declaration is not granted); the arguments
   * are checked before anything is stored or read; and the store is keyed by
   * the worker's own tenant and plugin, never by anything the plugin sends.
   * Every outcome answers the worker exactly once.
   */
  private async answerStore(
    rec: WorkerRec,
    m: Extract<
      WorkerToHost,
      { type: 'timeseriesAppend' } | { type: 'timeseriesQuery' } | { type: 'storageDir' }
    >,
  ): Promise<void> {
    const refuse = (code: StoreErrorCode, error: string) =>
      this.post(rec, { type: 'storeResult', reqId: m.reqId, ok: false, code, error });
    const isStorage = m.type === 'storageDir';
    const auth = this.caps.authorize(
      rec.ctx,
      isStorage ? { kind: 'storage.dir' } : { kind: 'timeseries' },
    );
    if (!auth.ok) {
      const declaration = isStorage ? '"storage": ["dir"]' : '"timeseries": true';
      return refuse(
        auth.reason === 'shared-denied-tenant-resource' ? 'shared-tier' : 'not-granted',
        auth.reason === 'not-granted'
          ? `${auth.detail} (its manifest must declare "capabilities": { ${declaration} })`
          : auth.detail,
      );
    }
    const tenant = rec.ctx.tenant;
    if (tenant === undefined) {
      // `authorize` already refuses a shared context; kept so the tenant below is typed.
      return refuse('shared-tier', `shared-tier plugin ${rec.pluginId} has no tenant`);
    }
    if (this.stateRoot === null || this.timeseriesStore === null) {
      return refuse('unavailable', 'this plugin host has no state directory');
    }
    try {
      if (m.type === 'storageDir') {
        const dir = ensureStorageDir(this.stateRoot, tenant, rec.pluginId);
        this.post(rec, { type: 'storeResult', reqId: m.reqId, ok: true, value: dir });
      } else if (m.type === 'timeseriesAppend') {
        const checked = validateAppend(m.series, m.points);
        if (!checked.ok) return refuse('invalid', checked.error);
        const appended = await this.timeseriesStore.append(
          tenant,
          rec.pluginId,
          m.series as string,
          checked.value,
        );
        this.post(rec, { type: 'storeResult', reqId: m.reqId, ok: true, value: { appended } });
      } else {
        const checked = validateQuery(m.series, m.query);
        if (!checked.ok) return refuse('invalid', checked.error);
        const result = await this.timeseriesStore.query(
          tenant,
          rec.pluginId,
          m.series as string,
          checked.value,
        );
        this.post(rec, { type: 'storeResult', reqId: m.reqId, ok: true, value: result });
      }
    } catch (err) {
      // The reason stays in the host's log; the plugin learns only the code.
      process.stderr.write(
        `plugin_store_failed plugin=${rec.pluginId} tenant=${tenant} op=${m.type}: ${String(err)}\n`,
      );
      refuse(
        'failed',
        `the host could not ${isStorage ? 'create the directory' : 'read or write the series'}`,
      );
    }
  }

  /**
   * Answer a worker's `ctx.sessions.list` (protocol 1.3): the broker authorizes
   * `sessions.read` for the worker's context first (a shared-tier worker is
   * refused before any grant is read, a plugin without the declaration is not
   * granted), then the {@link sessionsSource} is asked for the worker's own
   * tenant only. Every outcome answers the worker exactly once.
   */
  private async answerSessions(
    rec: WorkerRec,
    reqId: string,
    query: SessionsQuery | undefined,
  ): Promise<void> {
    const refuse = (code: SessionsErrorCode, error: string) =>
      this.post(rec, { type: 'sessionsResult', reqId, ok: false, code, error });
    const auth = this.caps.authorize(rec.ctx, { kind: 'sessions.read' });
    if (!auth.ok) {
      return refuse(
        auth.reason === 'shared-denied-tenant-resource' ? 'shared-tier' : 'not-granted',
        auth.reason === 'not-granted'
          ? `${auth.detail} (its manifest must declare "capabilities": { "sessions": ["read"] })`
          : auth.detail,
      );
    }
    const tenant = rec.ctx.tenant;
    if (tenant === undefined) {
      // `authorize` already refuses a shared context; kept so the tenant below is typed.
      return refuse('shared-tier', `shared-tier plugin ${rec.pluginId} has no tenant`);
    }
    const status = query?.status;
    if (status !== undefined && (typeof status !== 'string' || !isStatusWord(status))) {
      return refuse(
        'invalid',
        `plugin ${rec.pluginId} asked for a status that is not a status word`,
      );
    }
    if (!this.sessionsSource) {
      return refuse('unavailable', 'this plugin host has no session source');
    }
    let answer: SessionsAnswer;
    try {
      answer = await this.sessionsSource({
        pluginId: rec.pluginId,
        tenant,
        query: status !== undefined ? { status } : {},
      });
    } catch (err) {
      return refuse('failed', `reading the sessions failed: ${String(err)}`);
    }
    if (!answer.ok) return refuse(answer.code, answer.error);
    this.post(rec, { type: 'sessionsResult', reqId, ok: true, sessions: answer.sessions });
  }

  /**
   * The checks every `repositories.read` request of a worker shares (protocol
   * 1.7): the broker authorizes the capability for the worker's context (a
   * shared-tier worker is refused before any grant is read, a plugin without
   * the declaration is not granted), and the URL is a string of 1 to
   * {@link REPOSITORY_URL_MAX_BYTES} bytes. Answers the worker's tenant, or
   * the refusal.
   */
  private repositoriesPreflight(
    rec: WorkerRec,
    url: unknown,
  ):
    | { ok: true; tenant: string; url: string }
    | { ok: false; code: RepositoriesErrorCode; error: string } {
    const auth = this.caps.authorize(rec.ctx, { kind: 'repositories.read' });
    if (!auth.ok) {
      return {
        ok: false,
        code: auth.reason === 'shared-denied-tenant-resource' ? 'shared-tier' : 'not-granted',
        error:
          auth.reason === 'not-granted'
            ? `${auth.detail} (its manifest must declare "capabilities": { "repositories": ["read"] })`
            : auth.detail,
      };
    }
    const tenant = rec.ctx.tenant;
    if (tenant === undefined) {
      // `authorize` already refuses a shared context; kept so the tenant is typed.
      return {
        ok: false,
        code: 'shared-tier',
        error: `shared-tier plugin ${rec.pluginId} has no tenant`,
      };
    }
    if (!stringOfBytes(url, 1, REPOSITORY_URL_MAX_BYTES)) {
      return {
        ok: false,
        code: 'invalid',
        error: `plugin ${rec.pluginId} named a repository URL that is not a string of 1 to ${REPOSITORY_URL_MAX_BYTES} bytes`,
      };
    }
    return { ok: true, tenant, url };
  }

  /**
   * Answer a worker's `ctx.repositories.query` (protocol 1.7; the branch
   * prefix 1.8): {@link repositoriesPreflight}, then relations or a prefix of
   * the wrong shape are `invalid`, then the {@link repositoriesSource} is
   * asked for the worker's own tenant only. Every outcome answers the worker
   * exactly once.
   */
  private async answerRepositories(
    rec: WorkerRec,
    reqId: string,
    url: unknown,
    query: RepositoriesQuery | undefined,
  ): Promise<void> {
    const refuse = (code: RepositoriesErrorCode, error: string) =>
      this.post(rec, { type: 'repositoriesResult', reqId, ok: false, code, error });
    const pre = this.repositoriesPreflight(rec, url);
    if (!pre.ok) return refuse(pre.code, pre.error);
    const relations = relationsOf(query?.relations);
    if (relations === undefined) {
      return refuse(
        'invalid',
        `plugin ${rec.pluginId} asked for relations that are not at most ${REPOSITORY_RELATIONS_MAX} ahead-behind or contains relations of two revisions`,
      );
    }
    const branchPrefix = branchPrefixOf(query?.branchPrefix);
    if (branchPrefix === null) {
      return refuse(
        'invalid',
        `plugin ${rec.pluginId} named a branch prefix that is not a string of at most ${REPOSITORY_BRANCH_PREFIX_MAX_BYTES} bytes`,
      );
    }
    if (!this.repositoriesSource) {
      return refuse('unavailable', 'this plugin host has no repository state source');
    }
    let answer: RepositoriesAnswer;
    try {
      answer = await this.repositoriesSource({
        pluginId: rec.pluginId,
        tenant: pre.tenant,
        url: pre.url,
        relations,
        ...(branchPrefix !== undefined ? { branchPrefix } : {}),
      });
    } catch (err) {
      return refuse('failed', `reading the repository state failed: ${String(err)}`);
    }
    if (!answer.ok) return refuse(answer.code, answer.error);
    this.post(rec, { type: 'repositoriesResult', reqId, ok: true, state: answer.state });
  }

  /**
   * Answer a worker's `ctx.repositories.compare` (protocol 1.8):
   * {@link repositoriesPreflight}, then a comparison with both or neither of
   * heads and a prefix, more than {@link REPOSITORY_COMPARE_HEADS_MAX} heads,
   * or an over-long prefix or revision is `invalid`, then the
   * {@link repositoryCompareSource} is asked for the worker's own tenant only.
   * Every outcome answers the worker exactly once.
   */
  private async answerRepositoryCompare(
    rec: WorkerRec,
    m: { reqId: string; url: unknown; base: unknown; heads?: unknown; branchPrefix?: unknown },
  ): Promise<void> {
    const reqId = m.reqId;
    const refuse = (code: RepositoriesErrorCode, error: string) =>
      this.post(rec, { type: 'repositoriesCompared', reqId, ok: false, code, error });
    const pre = this.repositoriesPreflight(rec, m.url);
    if (!pre.ok) return refuse(pre.code, pre.error);
    const comparison = comparisonOf(m.base, m.heads, m.branchPrefix);
    if (comparison === undefined) {
      return refuse(
        'invalid',
        `plugin ${rec.pluginId} asked for a comparison that does not name a base and exactly one of at most ${REPOSITORY_COMPARE_HEADS_MAX} heads and a branch prefix of at most ${REPOSITORY_BRANCH_PREFIX_MAX_BYTES} bytes`,
      );
    }
    if (!this.repositoryCompareSource) {
      return refuse('unavailable', 'this plugin host has no repository state source');
    }
    let answer: RepositoryCompareAnswer;
    try {
      answer = await this.repositoryCompareSource({
        pluginId: rec.pluginId,
        tenant: pre.tenant,
        url: pre.url,
        ...comparison,
      });
    } catch (err) {
      return refuse('failed', `comparing in the repository failed: ${String(err)}`);
    }
    if (!answer.ok) return refuse(answer.code, answer.error);
    this.post(rec, {
      type: 'repositoriesCompared',
      reqId,
      ok: true,
      comparison: answer.comparison,
    });
  }

  /**
   * Answer a worker's `ctx.repositories.registerInterest` (protocol 1.7):
   * {@link repositoriesPreflight}, then the {@link repositoryInterestSource}
   * asks the core, which checks the plugin's options and the cap. Every
   * outcome answers the worker once.
   */
  private async answerRepositoryInterest(
    rec: WorkerRec,
    reqId: string,
    url: unknown,
  ): Promise<void> {
    const refuse = (code: RepositoriesErrorCode, error: string) =>
      this.post(rec, { type: 'repositoriesRegistered', reqId, ok: false, code, error });
    const pre = this.repositoriesPreflight(rec, url);
    if (!pre.ok) return refuse(pre.code, pre.error);
    if (!this.repositoryInterestSource) {
      return refuse('unavailable', 'this plugin host has no repository state source');
    }
    let answer: RepositoryInterestAnswer;
    try {
      answer = await this.repositoryInterestSource({
        pluginId: rec.pluginId,
        tenant: pre.tenant,
        url: pre.url,
      });
    } catch (err) {
      return refuse('failed', `registering the interest failed: ${String(err)}`);
    }
    if (!answer.ok) return refuse(answer.code, answer.error);
    this.post(rec, {
      type: 'repositoriesRegistered',
      reqId,
      ok: true,
      canonical: answer.canonical,
    });
  }

  /**
   * Deliver a `repositories/changed` notice (protocol 1.8) to the tenant-tier
   * worker of `pluginId` for `tenant`, only when the broker authorizes
   * `repositories.read` for it. Returns whether a worker was told; a notice
   * for no running, granted worker is dropped (notices are not durable).
   */
  deliverRepositoriesChanged(
    tenant: string,
    pluginId: string,
    notice: RepositoryChangeNotice,
  ): boolean {
    const rec = this.findWorker(pluginId, tenant);
    if (!rec || rec.scope !== 'tenant' || rec.ctx.tenant !== tenant) return false;
    if (!this.caps.authorize(rec.ctx, { kind: 'repositories.read' }).ok) return false;
    this.post(rec, { type: 'repositoriesChanged', notice });
    return true;
  }

  /**
   * Answer a worker's `ctx.intents.run` (protocol 1.5, specs/Intents.md §
   * Capabilities, "Using"): a shared-tier worker is refused before anything
   * is asked (an intent names tenant data), a URL or viewer of the wrong
   * shape is `invalid`, and otherwise the {@link intentsSource} asks the core,
   * which checks the Extension's grant. Every outcome answers the worker
   * exactly once.
   */
  private async answerIntent(
    rec: WorkerRec,
    reqId: string,
    url: unknown,
    viewer: unknown,
  ): Promise<void> {
    const refuse = (code: IntentsErrorCode, error: string) =>
      this.post(rec, { type: 'intentResult', reqId, ok: false, code, error });
    const tenant = rec.ctx.tenant;
    if (rec.scope === 'shared' || tenant === undefined) {
      return refuse(
        'not-granted',
        `plugin ${rec.pluginId} sent an intent from its shared-tier execution, which holds no tenant's grants`,
      );
    }
    if (!isIntentUrl(url)) {
      return refuse(
        'invalid',
        `plugin ${rec.pluginId} sent an intent that is not an agent-harbor:// URL of at most ${INTENT_URL_MAX_BYTES} bytes`,
      );
    }
    if (viewer !== undefined && !isViewerId(viewer)) {
      return refuse('invalid', `plugin ${rec.pluginId} named a viewer that is not a viewer id`);
    }
    if (!this.intentsSource) {
      return refuse('unavailable', 'this plugin host has no intents layer to ask');
    }
    let answer: IntentAnswer;
    try {
      answer = await this.intentsSource({
        pluginId: rec.pluginId,
        tenant,
        url,
        ...(viewer !== undefined ? { viewer } : {}),
      });
    } catch (err) {
      return refuse('unavailable', `asking the intents layer failed: ${String(err)}`);
    }
    if (!answer.ok) return refuse(answer.code, answer.error);
    this.post(rec, { type: 'intentResult', reqId, ok: true });
  }

  /** The providers of `iface` a consumer is bound to, negotiated + repo-filtered. */
  private resolveProviders(consumer: WorkerRec, iface: string, repo?: RepoRef): ProviderRef[] {
    const binding = (consumer.consumes ?? []).find(c => c.interface === iface);
    if (!binding) return [];
    const out: ProviderRef[] = [];
    for (const rec of this.workers.values()) {
      if (rec.role !== 'provider' || rec.ctx.tenant !== consumer.ctx.tenant) continue;
      if (!rec.interface || rec.interface.name !== iface) continue;
      const neg = negotiateInterface(binding.req, rec.interface.version);
      if (!neg) continue;
      if (repo && rec.forge !== undefined && rec.forge !== repo.provider) continue;
      out.push({
        plugin: rec.pluginId,
        interface: { name: iface, version: neg },
        implName: rec.implName ?? rec.pluginId,
      });
    }
    out.sort((a, b) => a.plugin.localeCompare(b.plugin));
    // Core providers (1.6) after the plugin ones, for a tenant-tier consumer
    // that requires minor 1 or later.
    if (consumer.ctx.tenant !== undefined) {
      for (const core of this.coreProviders) {
        const neg = this.negotiateCore(binding.req, core, iface);
        if (!neg) continue;
        if (repo && core.forge !== undefined && core.forge !== repo.provider) continue;
        out.push({ plugin: core.id, interface: { name: iface, version: neg }, implName: core.id });
      }
    }
    return out;
  }

  /**
   * The version a consumer requiring `req` speaks with core provider `core` of
   * `iface`, or `undefined`: a core provider is offered only to a requirement
   * of at least minor 1 (`"1.1"`), never to `^1`.
   */
  private negotiateCore(
    req: ConsumeRequirement['req'],
    core: CoreProviderDecl,
    iface: string,
  ): ReturnType<typeof negotiateInterface> {
    const provided = parseServiceInterface(core.interface);
    if (!provided || provided.name !== iface) return undefined;
    if (req.kind !== 'atLeast' || req.minor < 1) return undefined;
    return negotiateInterface(req, provided.version);
  }

  /**
   * Broker a call to a core provider (protocol 1.6): the same enablement,
   * consume and rate checks as a plugin provider, then the
   * {@link coreServiceSource} with the consumer's own tenant. The answer's
   * error code reaches the consumer beside the message.
   */
  private brokerCoreCall(
    consumer: WorkerRec,
    callId: string,
    core: CoreProviderDecl,
    method: string,
    args: unknown,
    tenant: string,
    deny: (outcome: CallOutcome, detail: string, code?: string) => void,
  ): void {
    const iface = parseServiceInterface(core.interface)?.name ?? core.interface;
    const binding = (consumer.consumes ?? []).find(c => c.interface === iface);
    const neg = binding ? this.negotiateCore(binding.req, core, iface) : undefined;
    if (!neg) {
      return deny(
        'denied-not-consumed',
        `consumer ${consumer.pluginId} does not consume ${iface} at minor 1 or later, so the core's ${core.id} is not offered to it`,
        'not-granted',
      );
    }
    if (!this.withinRateLimit(tenant, consumer.pluginId, iface)) {
      return deny('rate-limited', `rate limit exceeded on ${iface}`, 'rate-limited');
    }
    const negStr = interfaceString({ name: iface, version: neg });
    const record = (outcome: CallOutcome) =>
      this.log.push({
        tenant,
        consumer: consumer.pluginId,
        provider: core.id,
        interface: negStr,
        method,
        outcome,
      });
    const source = this.coreServiceSource;
    if (!source) {
      record('provider-failed');
      this.post(consumer, {
        type: 'serviceResponse',
        callId,
        ok: false,
        error: `this plugin host has no route to the core's ${core.id}`,
        code: 'unavailable',
      });
      return;
    }
    void source({
      pluginId: consumer.pluginId,
      tenant,
      provider: core.id,
      interface: negStr,
      method,
      args,
    })
      .catch(err => ({ ok: false as const, code: 'failed', error: String(err) }))
      .then(answer => {
        if (answer.ok) {
          record('delivered');
          this.post(consumer, { type: 'serviceResponse', callId, ok: true, value: answer.value });
        } else {
          record('provider-failed');
          this.post(consumer, {
            type: 'serviceResponse',
            callId,
            ok: false,
            error: answer.error,
            code: answer.code,
          });
        }
      });
  }

  /** Count one call against the `(tenant, consumer, interface)` rate limit. */
  private withinRateLimit(tenant: string, consumer: string, iface: string): boolean {
    const key = `${tenant}\u0000${consumer}\u0000${iface}`;
    const limit = this.limits.get(key);
    if (!limit) return true;
    const t = this.now();
    let w = this.windows.get(key);
    if (!w) {
      w = { start: t, count: 0 };
      this.windows.set(key, w);
    }
    if (t - w.start >= limit.windowSecs) {
      w.start = t;
      w.count = 0;
    }
    if (w.count >= limit.maxCalls) return false;
    w.count += 1;
    return true;
  }

  /** Broker one consumer→provider call over the wire, capability + rate checked. */
  private brokerCall(
    consumer: WorkerRec,
    callId: string,
    iface: string,
    providerId: string,
    method: string,
    args: unknown,
  ): void {
    // Live service workers are tenant-tier (X5/X9b): they are always spawned with
    // a real tenant. Shared-tier live brokering is X9b-2; guard defensively.
    const tenant = consumer.ctx.tenant;
    const deny = (outcome: CallOutcome, detail: string, code?: string) => {
      this.log.push({
        tenant: tenant ?? '',
        consumer: consumer.pluginId,
        provider: providerId,
        interface: iface,
        method,
        outcome,
      });
      this.post(consumer, {
        type: 'serviceResponse',
        callId,
        ok: false,
        error: detail,
        ...(code !== undefined ? { code } : {}),
      });
    };

    if (tenant === undefined) {
      return deny(
        'denied-not-enabled',
        `shared-tier consumer ${consumer.pluginId} cannot broker tenant-scoped service calls`,
      );
    }
    // 1. Structural tenant isolation: the consumer must be enabled.
    if (!this.caps.isEnabled(tenant, consumer.pluginId)) {
      return deny('denied-not-enabled', `consumer ${consumer.pluginId} not enabled`, 'not-granted');
    }
    // 1b. A core provider (protocol 1.6): the server answers, not a worker.
    const core = this.coreProviders.find(c => c.id === providerId);
    if (core) {
      return this.brokerCoreCall(consumer, callId, core, method, args, tenant, deny);
    }
    // 2. Locate the provider worker under this tenant.
    const provider = this.findWorker(providerId, tenant);
    if (
      !provider ||
      provider.role !== 'provider' ||
      provider.ctx.tenant !== consumer.ctx.tenant ||
      !provider.interface
    ) {
      return deny('no-provider', `no provider ${providerId}`);
    }
    const ifaceName = provider.interface.name;
    // 3. Capability boundary: the consumer must consume this interface + negotiate.
    const binding = (consumer.consumes ?? []).find(c => c.interface === ifaceName);
    const neg = binding ? negotiateInterface(binding.req, provider.interface.version) : undefined;
    if (!neg) {
      return deny(
        'denied-not-consumed',
        `consumer ${consumer.pluginId} does not consume ${ifaceName}`,
      );
    }
    const negStr = interfaceString({ name: ifaceName, version: neg });
    // 4. Rate limit at the boundary.
    if (!this.withinRateLimit(tenant, consumer.pluginId, ifaceName)) {
      return deny('rate-limited', `rate limit exceeded on ${ifaceName}`);
    }
    // 5. Dispatch over the wire to the PROVIDER worker (a real service/invoke).
    const requestId = `r${this.callSeq++}`;
    provider.pendingResults.set(requestId, {
      resolve: value => {
        this.log.push({
          tenant,
          consumer: consumer.pluginId,
          provider: providerId,
          interface: negStr,
          method,
          outcome: 'delivered',
        });
        this.post(consumer, { type: 'serviceResponse', callId, ok: true, value });
      },
      reject: err => {
        this.log.push({
          tenant,
          consumer: consumer.pluginId,
          provider: providerId,
          interface: negStr,
          method,
          outcome: 'provider-failed',
        });
        this.post(consumer, { type: 'serviceResponse', callId, ok: false, error: err.message });
      },
    });
    this.post(provider, { type: 'serviceInvoke', requestId, interface: negStr, method, args });
  }
}

const DEFAULT_CLOCK = {
  nowMs: Date.parse('2026-07-17T10:00:00Z'),
  nowIso: '2026-07-17T10:00:00Z',
  seed: 0,
};

/** Re-export for consumers of this module. */
export { readManifest };
