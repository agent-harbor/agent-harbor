// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The API surface a plugin sees inside its worker, plus the internal messages a
 * worker exchanges with the {@link PluginHost}. This is deliberately tiny for
 * X0: register one panel and push one static frame per surface.
 */

/** A deterministic clock/seed injected by the host so frames are byte-exact. */
export interface FixedClock {
  /** Milliseconds since the Unix epoch, frozen for the run. */
  nowMs: number;
  /** ISO-8601 rendering of {@link nowMs}. */
  nowIso: string;
  /** A fixed seed for any pseudo-randomness a plugin needs. */
  seed: number;
}

/** A `panel` contribution declaration. */
export interface PanelContribution {
  id: string;
  title?: string;
  minSize?: { w: number; h: number };
  /**
   * Placement hint: `"row"` asks the WebUI Analytics screen for the whole row of
   * its plugin-panel grid; the TUI ignores it. Any other value is ignored at
   * runtime, never rejected (see `panel-span.ts`).
   */
  span?: PanelSpan;
  [key: string]: unknown;
}

/**
 * A typed interaction the container forwards to a contribution. Mirrors the
 * `contribution/event` protocol message: `type` is one of `action`, `input`,
 * `key`, `scope`, `timeRange`, `theme`, `resize` (a TUI box, `value: { w, h }`),
 * and, for a status row widget (protocol 1.4, specs/Plugin-Framework.md
 * § Per-viewer slot content), `open` (`value: {@link SlotViewerOpen}`: a viewer
 * shows the widget, or its session or view changed) and `close`
 * (`value: { viewer }`: that viewer stopped showing it).
 */
export interface ContributionEvent {
  contributionId: string;
  surface: 'web' | 'tui';
  type: string;
  name?: string;
  value?: unknown;
}

/**
 * What an `open` event of a status row widget tells its plugin (protocol 1.4):
 * the viewer's id, to address content to it with {@link SlotContent.viewer},
 * the id of the session it shows, and the view it shows it in.
 */
export interface SlotViewerOpen {
  viewer: string;
  session: string;
  view: 'native-live' | 'post-record' | 'activity';
}

/** A handler a plugin registers to react to `contribution/event`s. */
export type ContributionEventHandler = (event: ContributionEvent) => void | Promise<void>;

// The canonical `RepoRef` / `ProviderRef` live in `services.ts`; re-use them so a
// consumer sees one shape across the batch and live paths (imported, not
// re-exported, to keep a single export site).
import type { ProviderRef, RepoRef } from './services.js';
import type { PanelSpan } from './panel-span.js';
import type { PluginOptionValues } from './plugin-options.js';

/**
 * A handler a plugin registers to learn that its options changed (protocol 1.2).
 * It receives the new resolved object, which is also `ctx.options` by then.
 */
export type OptionsChangedHandler = (options: PluginOptionValues) => void | Promise<void>;

/**
 * A provider's `service/invoke` handler (X4/X5). Runs **in the provider's own
 * worker** with the provider's secrets; answers a brokered call with normalized
 * data. May be async.
 */
export type ServiceInvokeHandler = (method: string, args: unknown) => unknown | Promise<unknown>;

/** Cancel a live forge/CI event subscription (F3). Contract's `Unsubscribe`. */
export type Unsubscribe = () => void;

/** A sink the consumer registers to receive live normalized events (F3). */
export type EventSink = (event: unknown) => void;

/**
 * (Provider) The `subscribe(repo, sink)` implementation a forge provider registers
 * (F3 / `forge.provider@1` §Events). The host calls it — in the provider's own
 * worker — when a consumer subscribes; the provider stores `(repo, sink)` and, on a
 * delivered webhook, normalizes the payload and calls `sink(event)` for each
 * matching subscription. Returns an {@link Unsubscribe} that drops that binding.
 */
export type SubscribeHandler = (repo: RepoRef, sink: EventSink) => Unsubscribe;

/**
 * (Provider) The webhook-delivery handler a forge provider registers (F3). The host
 * calls it — in the provider's own worker — with the forge event-type header and
 * the raw payload; the provider normalizes it and emits to its active sinks.
 */
export type WebhookHandler = (event: string, payload: unknown) => void | Promise<void>;

/**
 * One session as the `sessions.read` capability shows it (protocol 1.3,
 * specs/Plugin-Framework.md § Host Capabilities, "Sessions read"): what
 * identifies it and whether it needs someone, never its prompt, events or logs.
 */
export interface PluginSession {
  /** The full session id. */
  id: string;
  /** The one-line label the operator gave the launch (`--description`), when set. */
  description?: string;
  /** The session's status word (`running`, `completed`, ...). */
  status: string;
  /** Whether the session waits for input. */
  awaitingInput: boolean;
  /** When the session record last changed (RFC 3339, UTC). */
  updatedAt: string;
  /** The host its workspace runs on, when known. */
  host?: string;
}

/** What a plugin asks `ctx.sessions.list` for. */
export interface SessionsQuery {
  /** Only the sessions in this status (a status word such as `running`); absent: every status. */
  status?: string;
}

/**
 * Why a sessions read was refused or failed: the `code` of the core's (or the
 * host's) `sessions/result` error. `not-granted`, `shared-tier`, `invalid`,
 * `unavailable` (no session source, or no answer in time) or `failed`; a later
 * minor may add codes.
 */
export type SessionsErrorCode =
  | 'not-granted'
  | 'shared-tier'
  | 'invalid'
  | 'unavailable'
  | 'failed'
  | (string & {});

/** The `sessions.read` capability's API (protocol 1.3). */
export interface SessionsApi {
  /**
   * The sessions of the tenant this worker runs for, most recently updated
   * first (at most 1000). Rejects with an `Error` whose `code` is a
   * {@link SessionsErrorCode} when the plugin was not granted `sessions.read`
   * (its manifest must declare `"capabilities": { "sessions": ["read"] }`), runs
   * in the shared tier, or the read fails. Read-only: there is no write.
   */
  list(query?: SessionsQuery): Promise<PluginSession[]>;
}

/**
 * One relation `ctx.repositories.query` asks for between two revisions of the
 * repository (protocol 1.7, `repositories.read`). Each revision is a branch of
 * the remote, as the model names it, or a full commit id (40 or 64
 * hexadecimal digits); anything else answers unknown.
 */
export type RepositoryRelationQuery =
  /** How far `a` and `b` have diverged (`git rev-list --left-right --count a...b`). */
  | { kind: 'ahead-behind'; a: string; b: string }
  /** Whether `commit` is reachable from `tip` (a commit contains itself). */
  | { kind: 'contains'; tip: string; commit: string };

/**
 * One answered relation, echoing what was asked. `known` is false when the
 * remote's model or mirror does not hold one of the revisions: unknown, which
 * is neither an error nor "no".
 */
export interface RepositoryRelationAnswer {
  kind: string;
  a?: string;
  b?: string;
  tip?: string;
  commit?: string;
  known: boolean;
  /** `ahead-behind`, when known: the commits reachable from `a` and not `b`. */
  ahead?: number;
  /** `ahead-behind`, when known: the commits reachable from `b` and not `a`. */
  behind?: number;
  /** `contains`, when known. */
  contains?: boolean;
}

/**
 * One remote of a repository as `repositories.read` shows it: the repository
 * state fetcher's model of it, never its mirror's content.
 */
export interface PluginRepositoryRemote {
  /** The state of its last round (`pending`, `ok`, `auth_required`, `not_found`, `unreachable`, `timed_out`, `offline`, `error`). */
  state: string;
  /** The last failure's reason, with user info removed. */
  error?: string;
  defaultBranch?: string;
  defaultTip?: string;
  /** When a round last succeeded (RFC 3339): "this state was true at". */
  confirmedAt?: string;
  /** Branch name → tip, at most 1000 by name. */
  branches: Record<string, string>;
  /** Whether the remote has more branches than `branches` carries. */
  branchesTruncated?: boolean;
  /** The relations asked, in order. */
  relations?: RepositoryRelationAnswer[];
}

/** What `ctx.repositories.query` answers about one repository. */
export interface RepositoryState {
  /** The canonical `host/path` form of the URL asked. */
  canonical: string;
  /**
   * Whether any of `remotes` has been fetched successfully: `false` is "not
   * fetched yet", never an empty repository.
   */
  fetched: boolean;
  /** The tenant's remotes of that form. */
  remotes: PluginRepositoryRemote[];
}

/** What a plugin asks `ctx.repositories.query` for besides the URL. */
export interface RepositoriesQuery {
  /** At most 64 relations, answered in each remote. */
  relations?: RepositoryRelationQuery[];
  /**
   * Protocol 1.8: list only the branches whose names start with this (at most
   * 255 bytes); the relations still resolve against every branch.
   */
  branchPrefix?: string;
}

/**
 * The heads `ctx.repositories.compare` compares with the base (protocol 1.8):
 * exactly one of a list of revisions (at most 64; each a branch of the remote
 * or a full commit id) and a branch prefix (the matching branches, at most
 * 1000 by name).
 */
export type RepositoryCompareHeads = { heads: string[] } | { branchPrefix: string };

/**
 * One head compared with the base. `known` is false when the model or the
 * mirror does not hold the head or the base: unknown, neither an error nor
 * "equal".
 */
export interface RepositoryCompareHead {
  /** The head as asked, or the matching branch's name. */
  head: string;
  known: boolean;
  /** When known: the commits the head has and the base lacks. */
  ahead?: number;
  /** When known: the commits the base has and the head lacks. */
  behind?: number;
  /** When known: the head tip's committer date (strict ISO 8601). */
  committedAt?: string;
}

/** One remote of a compared repository. */
export interface RepositoryCompareRemote {
  /** The commit the base resolved to; absent when the model does not name it. */
  baseTip?: string;
  /** The heads in the order asked (by name for a prefix). */
  heads: RepositoryCompareHead[];
  /** A prefix matched more than 1000 branches; `heads` holds the first by name. */
  truncated?: boolean;
}

/** What `ctx.repositories.compare` answers (protocol 1.8). */
export interface RepositoryComparison {
  /** The canonical `host/path` form of the URL asked. */
  canonical: string;
  /** Whether any remote has been fetched successfully (`false`: not fetched yet). */
  fetched: boolean;
  /** The tenant's remotes of that form. */
  remotes: RepositoryCompareRemote[];
}

/** One branch a round created (no `old`), moved, or deleted (no `new`). */
export interface RepositoryChangedBranch {
  name: string;
  old?: string;
  new?: string;
}

/**
 * A `repositories/changed` notice (protocol 1.8): a repository this plugin
 * holds interest in changed for this worker's tenant. A hint to read again,
 * never the state itself; notices are not durable, so a plugin reads when it
 * starts and whenever it suspects it missed one.
 */
export interface RepositoryChangeNotice {
  /** The canonical form the interest names. */
  canonical: string;
  /** The remote's model generation after the change. */
  generation: number;
  /** The branches created, moved or deleted, by name. */
  branches?: RepositoryChangedBranch[];
  /** Whether the default branch or its tip changed. */
  defaultChanged?: boolean;
  /** The remote's new state, when only its state changed. */
  state?: string;
}

/**
 * Why a repositories read was refused or failed: `not-granted`, `shared-tier`,
 * `invalid` (not a forge URL, over 2048 bytes, more than 64 relations or a
 * malformed one), `unavailable` (no repository state fetcher runs, or no
 * answer in time) or `failed`; an interest registration also `not-named`
 * (the options do not name the repository) or `limit` (200 already held for
 * the tenant). A later minor may add codes.
 */
export type RepositoriesErrorCode =
  | 'not-named'
  | 'limit'
  | 'not-granted'
  | 'shared-tier'
  | 'invalid'
  | 'unavailable'
  | 'failed'
  | (string & {});

/** The `repositories.read` capability's API (protocol 1.7; compare and onChanged 1.8). */
export interface RepositoriesApi {
  /**
   * The Git-visible state of the repository `url` names (any spelling Git
   * accepts; the core canonicalizes it), from the repository state fetcher's
   * model of the tenant this worker runs for. Rejects with an `Error` whose
   * `code` is a {@link RepositoriesErrorCode} when the plugin was not granted
   * `repositories.read` (its manifest must declare
   * `"capabilities": { "repositories": ["read"] }`), runs in the shared tier,
   * the query is invalid or the read fails. Read-only.
   */
  query(url: string, query?: RepositoriesQuery): Promise<RepositoryState>;
  /**
   * Register interest in the repository `url` names, so the repository state
   * fetcher keeps it in its set and fetches it. Accepted only for a
   * repository this plugin's current options for the tenant name in a field
   * whose schema carries `"format": "repository-url"`, and for at most 200
   * per plugin per tenant; rejects with `code` `not-named` or `limit`
   * otherwise (or a {@link RepositoriesErrorCode}). The interest is renewed
   * while the options name the repository and released when they stop.
   * Resolves with the canonical form it is held for.
   */
  registerInterest(url: string): Promise<{ canonical: string }>;
  /**
   * Protocol 1.8: compare `base` with each head (a list, or the branches a
   * prefix matches), per remote: the commits each head has that the base
   * lacks, the reverse, and its tip's committer date. Revisions resolve as a
   * relation's do. Rejects with `code` `invalid` for both or neither of
   * `heads` and `branchPrefix`, more than 64 heads or a prefix over 255
   * bytes, and with the codes of {@link query} otherwise.
   */
  compare(url: string, base: string, heads: RepositoryCompareHeads): Promise<RepositoryComparison>;
  /**
   * Protocol 1.8: call `handler` with each `repositories/changed` notice for a
   * repository this plugin holds interest in for this worker's tenant. Never
   * called for a plugin without the grant or in the shared tier.
   */
  onChanged(handler: (notice: RepositoryChangeNotice) => void | Promise<void>): void;
}

/**
 * Why an intent was refused (protocol 1.5, specs/Intents.md § Capabilities,
 * "Using"); a later minor may add codes, which a plugin treats as `refused`.
 */
export type IntentsErrorCode =
  | 'not-granted'
  | 'invalid'
  | 'unavailable'
  | 'refused'
  | (string & {});

/** Options of {@link IntentsApi.run}. */
export interface IntentRunOptions {
  /**
   * The viewer the plugin acts for: one it was told of by an `open`
   * contribution event. A grant scoped to the viewed session (`sessions:
   * "viewed"`) covers only the session that viewer shows.
   */
  viewer?: string;
}

/** The intents layer as a plugin sees it (protocol 1.5). */
export interface IntentsApi {
  /**
   * Ask Agent Harbor to do one thing for the user, named by an
   * `agent-harbor://` URL (specs/Intents.md § The first intent forms), with
   * this plugin's Extension as the origin. Resolves when it ran; rejects with
   * an `Error` whose `code` is an {@link IntentsErrorCode}: `not-granted` when
   * the Extension holds no grant for the URL's form (`capabilities.intents` in
   * its manifest, approved at install), `invalid`, `unavailable` or `refused`.
   * A shared-tier worker is always refused.
   */
  run(url: string, options?: IntentRunOptions): Promise<void>;
}

/** The context handed to a plugin's `activate` function. */
/** One time-series point as a plugin appends it (PF-AREQ6). */
export interface TimeseriesPointInput {
  /** Milliseconds since the epoch, or an RFC 3339 time. */
  ts: number | string;
  value: number;
  unit?: string;
  labels?: Record<string, string>;
}

/** One stored point as a query returns it. */
export interface TimeseriesPointOutput {
  ts: number;
  value: number;
  unit?: string;
  labels: Record<string, string>;
}

/** A time-series query (specs/Plugin-Framework.md § Time series). */
export interface TimeseriesQueryOptions {
  from?: number | string;
  to?: number | string;
  labels?: Record<string, string>;
  latestBy?: string[];
  perGroup?: number;
  limit?: number;
}

/**
 * Why a `timeseries` or `storage` call was refused. A plugin treats a code it
 * does not know as `failed`.
 */
export type StoreErrorCode = 'not-granted' | 'shared-tier' | 'invalid' | 'unavailable' | 'failed';

/**
 * The `timeseries` capability (PF-AREQ6): the plugin's own series, for the
 * worker's tenant, kept by the host.
 */
export interface TimeseriesApi {
  /** Store points; resolves once they are on disk. */
  append(series: string, points: TimeseriesPointInput[]): Promise<{ appended: number }>;
  /** Read points back, oldest first. */
  query(
    series: string,
    options?: TimeseriesQueryOptions,
  ): Promise<{ points: TimeseriesPointOutput[]; truncated: boolean }>;
}

/** The `storage` capability (PF-AREQ7): the plugin's private directory. */
export interface StorageApi {
  /** The absolute path of the directory, created on first use. */
  dir(): Promise<string>;
}

export interface PluginContext {
  readonly pluginId: string;
  readonly clock: FixedClock;
  /**
   * The plugin's settings (protocol 1.2; specs/Plugin-Framework.md § Plugin
   * Options): a frozen object holding, for every option the manifest declares,
   * the value configured for this worker's tenant under
   * `extensions.<name>.options.<key>` or else the option's default. Keys with
   * neither are absent and undeclared keys are never passed; a `duration`
   * stays the string as written. A shared-tier worker sees the defaults only.
   * The host replaces the object when the values change (see
   * {@link onOptionsChanged}), so read it when needed rather than caching it.
   */
  readonly options: PluginOptionValues;
  /**
   * Register a handler the host calls, after replacing {@link options}, with the
   * new object whenever a configuration change alters this worker's resolved
   * options. The worker is not restarted: the plugin keeps its state and applies
   * the change itself (a new poll interval, a new repository list).
   */
  onOptionsChanged(handler: OptionsChangedHandler): void;
  /** Register one panel contribution. Returns its fully-qualified id. */
  registerPanel(panel: PanelContribution): string;
  /** Push a static/streamed HTML frame to a contribution's WebUI box. */
  pushWebFrame(contributionId: string, html: string, morph?: 'outer' | 'inner'): void;
  /** Push a static/streamed ANSI terminal frame to a contribution's TUI box. */
  pushTuiFrame(contributionId: string, ansi: string): void;
  /**
   * Push a tiny typed frame to a host-managed inline **slot** location (the
   * status bar, a task-card badge, an indicator). The host owns placement and a
   * hard size cap per location; the plugin supplies a small web/TUI frame.
   */
  pushSlotFrame(contributionId: string, slot: SlotFrame): void;
  /**
   * Upsert the typed content of one of this plugin's `slots[]` whose location
   * fits and degrades it like its own widgets (`session-viewer.status-bar`):
   * protocol 1.1 `slot/upsert`. `slotId` is the manifest slot's `id`; the
   * contribution id is `<pluginId>:<slotId>`. The host sanitizes the text and
   * drops this plugin's updates beyond 4 per second.
   */
  upsertSlot(slotId: string, content: SlotContent): void;
  /**
   * React to interactions the container forwards (action/input/key/scope/
   * timeRange/theme). The handler runs **in the worker** — never in the browser
   * — and typically updates state and pushes a new frame (the LiveView loop).
   */
  onEvent(handler: ContributionEventHandler): void;

  // --- X5: services & composition over live worker_threads ---

  /**
   * (Provider) Register the handler for brokered `service/invoke` calls. The host
   * routes a consumer's call to this handler, which runs in THIS worker with this
   * plugin's own secrets, and returns normalized data.
   */
  onServiceInvoke(handler: ServiceInvokeHandler): void;
  /**
   * (Provider) Read one of this plugin's own granted secrets (injected by the
   * host into this worker only). The consumer never receives these.
   */
  secret(name: string): string | undefined;
  /**
   * (Consumer) The registry handle over the wire: enumerate the providers of an
   * interface, optionally filtered to those supporting `repo`
   * (`forges.detect(repo)`). Round-trips to the host broker.
   */
  listProviders(iface: string, repo?: RepoRef): Promise<ProviderRef[]>;
  /**
   * (Consumer) Invoke a provider method through the host broker over a real
   * `service/invoke` → `service/result` round-trip. Never peer-to-peer. The
   * provider may be the core (protocol 1.6, `core:github`). A failed call
   * rejects with an `Error` whose `code`, when the broker or provider gave one,
   * says why (`not-found`, `rate-limited`, `unauthorized`, `unavailable`,
   * `not-granted`, `unsupported`, `invalid`, `failed`, ...).
   */
  invokeService(iface: string, provider: string, method: string, args: unknown): Promise<unknown>;
  /**
   * (Consumer) Open a LIVE event subscription (F3): ask the host broker to bind
   * `sink` to `provider`'s events for `repo`. The broker registers the subscription
   * in the provider's own worker; a delivered webhook the provider normalizes flows
   * back as a `forgeEvent` and fires `sink(event)` in THIS worker. Resolves with an
   * {@link Unsubscribe}. Tenant-isolated: only providers of this consumer's tenant
   * are bound, exactly like {@link invokeService}.
   */
  subscribeService(
    iface: string,
    provider: string,
    repo: RepoRef,
    sink: EventSink,
  ): Promise<Unsubscribe>;
  /**
   * (Provider) Register the `subscribe(repo, sink)` implementation for live events
   * (F3). Present iff the provider declares `capabilities.events`.
   */
  onSubscribe(handler: SubscribeHandler): void;
  /**
   * (Provider) Register the webhook-delivery handler (F3): the host calls it with a
   * verified inbound payload; the provider normalizes + emits to its sinks.
   */
  onWebhook(handler: WebhookHandler): void;
  /**
   * Read-only visibility of the tenant's sessions (protocol 1.3, the
   * `sessions.read` capability). Every call round-trips to the core through the
   * host; a plugin not granted the capability, or a shared-tier worker, is
   * refused.
   */
  readonly sessions: SessionsApi;
  /**
   * Read-only, Git-visible state of the tenant's repositories (protocol 1.7,
   * the `repositories.read` capability). Every call round-trips to the core
   * through the host; a plugin not granted the capability, or a shared-tier
   * worker, is refused.
   */
  readonly repositories: RepositoriesApi;
  /**
   * The intents layer (protocol 1.5): run an `agent-harbor://` intent with
   * this plugin's Extension as the origin. The core checks the grant.
   */
  readonly intents: IntentsApi;
  /**
   * The plugin's own time series (PF-AREQ6, the `timeseries` capability),
   * answered by the host. Refused unless the manifest declares
   * `"timeseries": true`.
   */
  readonly timeseries: TimeseriesApi;
  /**
   * The plugin's private directory (PF-AREQ7, the `storage` capability).
   * Refused unless the manifest declares `"storage": ["dir"]`.
   */
  readonly storage: StorageApi;
  /** (Consumer) Upsert an actionable inbox item (attributed to this plugin). */
  upsertInbox(contributionId: string, item: unknown): void;
  /** (Consumer) Retract a previously-upserted inbox item by id. */
  retractInbox(contributionId: string, itemId: string): void;
  /**
   * (Commercial) Contribute one informational per-user activity item. The host
   * owns ordering/sanitization and NEVER invokes this on an OSS deployment.
   */
  pushActivity(contributionId: string, item: unknown): void;
}

/** A tiny typed frame for a host-managed inline slot location. */
export interface SlotFrame {
  /** `status-bar` | `task-card-badge` | `indicator`. */
  location: string;
  /** The web (HTML) content, if the plugin targets web. */
  web?: string;
  /** The TUI (ANSI) content, if the plugin targets the TUI. */
  tui?: string;
  /** The requested content size (the host clamps to the location max). */
  box: { w: number; h: number };
}

/** One form of a `slot/upsert` widget, widest first. */
export interface SlotForm {
  text: string;
  /** A theme role: `text`, `muted`, `accent`, `success`, `warning`, `error`. */
  style?: string;
}

/** What a click on a `slot/upsert` widget does. */
export type SlotAction =
  | { kind: 'panel'; panel: string }
  | { kind: 'command'; command: string }
  | { kind: 'link'; href: string };

/** The typed content of a `slot/upsert` (protocol 1.1). */
export interface SlotContent {
  /** Whether the widget is shown at the moment (a hidden one takes no space). */
  visible: boolean;
  /** Its forms, widest first; the host shows the widest that fits. */
  forms: SlotForm[];
  action?: SlotAction;
  /**
   * Protocol 1.4: the viewer this content is for, as an `open` event named it;
   * only that viewer draws it. The host drops content addressed to a viewer
   * that has not opened the widget (or has closed it). Absent: every viewer.
   */
  viewer?: string;
}

/** A plugin module exports `activate(ctx)`. */
export interface PluginModule {
  activate(ctx: PluginContext): void | Promise<void>;
}

/** Messages a worker sends up to the host. */
export type WorkerToHost =
  | { type: 'registerPanel'; pluginId: string; panel: PanelContribution }
  | { type: 'webFrame'; contributionId: string; html: string; morph: 'outer' | 'inner' }
  | { type: 'tuiFrame'; contributionId: string; ansi: string }
  | {
      type: 'slotFrame';
      contributionId: string;
      location: string;
      web?: string;
      tui?: string;
      box: { w: number; h: number };
    }
  | ({ type: 'slotUpsert'; contributionId: string } & SlotContent)
  | { type: 'ready' }
  | { type: 'error'; message: string }
  // X5 — services & composition:
  | { type: 'inboxUpsert'; contributionId: string; item: unknown }
  | { type: 'inboxRetract'; contributionId: string; itemId: string }
  // X7b — commercial activity feed:
  | { type: 'activityItem'; contributionId: string; item: unknown }
  // (consumer) ask the host broker to enumerate/detect providers:
  | { type: 'listProviders'; queryId: string; interface: string; repo?: RepoRef }
  // (consumer) invoke a provider method through the broker:
  | {
      type: 'serviceCall';
      callId: string;
      interface: string;
      provider: string;
      method: string;
      args: unknown;
    }
  // (provider) answer a brokered service/invoke:
  | { type: 'serviceResult'; requestId: string; value?: unknown; error?: string }
  // F3 — live forge/CI event subscriptions:
  // (consumer) ask the host broker to open a subscription:
  | { type: 'subscribe'; reqId: string; interface: string; provider: string; repo: RepoRef }
  // (consumer) cancel a subscription (by host-minted subId):
  | { type: 'unsubscribe'; subId: string }
  // (provider) emit a normalized event for a live subscription:
  | { type: 'providerEvent'; subId: string; event: unknown }
  // Protocol 1.3 — ask for the tenant's sessions (`sessions.read`):
  | { type: 'sessionsQuery'; reqId: string; query: SessionsQuery }
  // Protocol 1.7 — ask about one repository (`repositories.read`):
  | { type: 'repositoriesQuery'; reqId: string; url: string; query: RepositoriesQuery }
  | { type: 'repositoriesRegister'; reqId: string; url: string }
  // Protocol 1.8 — compare a base with many heads:
  | {
      type: 'repositoriesCompare';
      reqId: string;
      url: string;
      base: string;
      heads?: string[];
      branchPrefix?: string;
    }
  // Protocol 1.5 — run an intent with the plugin's Extension as the origin:
  | { type: 'intentRun'; reqId: string; url: string; viewer?: string }
  // PF-AREQ6 — the plugin's own time series, answered by the host:
  | { type: 'timeseriesAppend'; reqId: string; series: unknown; points: unknown }
  | { type: 'timeseriesQuery'; reqId: string; series: unknown; query: unknown }
  // PF-AREQ7 — the plugin's private directory:
  | { type: 'storageDir'; reqId: string };

/** Messages the host sends down to a worker. */
export type HostToWorker =
  | { type: 'activate'; pluginId: string; clock: FixedClock; options?: PluginOptionValues }
  | { type: 'event'; event: ContributionEvent }
  // Protocol 1.2: the worker's resolved options changed (replaces `ctx.options`
  // and runs the plugin's `onOptionsChanged` handlers).
  | { type: 'optionsChanged'; options: PluginOptionValues }
  // X5:
  | { type: 'providersList'; queryId: string; providers: ProviderRef[] }
  | {
      type: 'serviceResponse';
      callId: string;
      ok: boolean;
      value?: unknown;
      error?: string;
      /** Why the call failed (protocol 1.6 codes: `not-found`, `rate-limited`, …). */
      code?: string;
    }
  // (provider) a brokered service/invoke to answer:
  | { type: 'serviceInvoke'; requestId: string; interface: string; method: string; args: unknown }
  // F3 — live forge/CI event subscriptions:
  // (consumer) the broker's answer to a `subscribe` (host-minted subId):
  | { type: 'subscribeResponse'; reqId: string; subId?: string; ok: boolean; error?: string }
  // (consumer) deliver a live event to a bound sink:
  | { type: 'forgeEvent'; subId: string; event: unknown }
  // (provider) activate a subscription for a repo (host-minted subId):
  | { type: 'providerSubscribe'; subId: string; repo: RepoRef }
  // (provider) cancel a subscription:
  | { type: 'providerUnsubscribe'; subId: string }
  // (provider) a verified inbound webhook to normalize + emit:
  | { type: 'webhookDeliver'; deliveryId: string; event: string; payload: unknown }
  // Protocol 1.3 — the answer to a `sessionsQuery`:
  | {
      type: 'sessionsResult';
      reqId: string;
      ok: boolean;
      sessions?: PluginSession[];
      error?: string;
      code?: SessionsErrorCode;
    }
  // Protocol 1.7 — the answer to a `repositoriesQuery`:
  | {
      type: 'repositoriesResult';
      reqId: string;
      ok: boolean;
      state?: RepositoryState;
      error?: string;
      code?: RepositoriesErrorCode;
    }
  // Protocol 1.8 — the answer to a `repositoriesCompare`:
  | {
      type: 'repositoriesCompared';
      reqId: string;
      ok: boolean;
      comparison?: RepositoryComparison;
      error?: string;
      code?: RepositoriesErrorCode;
    }
  // Protocol 1.8 — a change notice for a repository the plugin holds interest in:
  | { type: 'repositoriesChanged'; notice: RepositoryChangeNotice }
  // Protocol 1.7 — the answer to a `repositoriesRegister`:
  | {
      type: 'repositoriesRegistered';
      reqId: string;
      ok: boolean;
      canonical?: string;
      error?: string;
      code?: RepositoriesErrorCode;
    }
  // Protocol 1.5 — the answer to an `intentRun`:
  | { type: 'intentResult'; reqId: string; ok: boolean; error?: string; code?: IntentsErrorCode }
  // PF-AREQ6 / PF-AREQ7 — the answer to a `timeseriesAppend`, `timeseriesQuery`
  // or `storageDir`: `value` is `{ appended }`, `{ points, truncated }` or the path.
  | {
      type: 'storeResult';
      reqId: string;
      ok: boolean;
      value?: unknown;
      error?: string;
      code?: StoreErrorCode;
    };
