---
title: Plugin Framework
status: Draft (Experimental)
last_updated: 2026-07-18
---

# Plugin Framework

> **Experimental.** This whole framework — the host protocol, the extension
> points, the service interfaces — is unstable and iterated in place until we
> have proven the contracts against real plugins. Nothing here carries a
> backward-compatibility promise yet. It ships **off by default** behind an
> experimental config flag. Stabilizing the v1 contracts is an explicit,
> named milestone, not an assumption (see
> [Plugin-Framework.milestones.org](../milestones/Plugin-Framework.milestones.org)).

## Summary

The Plugin Framework lets third parties extend the Agent Harbor UI — starting
with the [Analytics](Session-Analytics.md) screen — by shipping installable
**plugins**. A plugin declares typed **contributions** to host-defined
**extension points** and provides live content for host-allocated regions
(**boxes**) that **Agent Harbor places within its own surfaces and composites** —
**HTML fragments** on the WebUI, **ANSI terminal frames** on the TUI — and may
**compose** with other plugins through versioned **service interfaces**. Agent
Harbor owns the surface layout and where each box goes; the plugin owns the box's
content in the surface-native format.

A plugin is distributed as an **extension**, the packaging unit of the **Extensions
marketplace**. An extension may bundle a plugin together with skills and plugin files
for the third-party coding agents (see
[Packaging](#packaging-plugins-and-extensions)).

The design deliberately borrows the proven shape of VS Code's extension model —
a static `contributes` manifest, an out-of-process **extension host**, and
extension-to-extension APIs exposed as typed exports — and adapts it to Agent
Harbor's dual WebUI/TUI reality and its existing Rust core. The **primary design
goal is a small, orthogonal, elegant model**: one rendering mechanism, one data
mechanism, one composition mechanism, and a short catalog of extension points.

## Goals

- Let a plugin contribute rich, live-updating UI to the Analytics screen
  (and, later, other surfaces) without modifying core code.
- Keep **one** rendering mechanism across every extension point and both
  surfaces, differing only in who owns layout.
- Let a plugin bring its **own** data (external APIs, CI output) and store
  time series without shipping its own database.
- Let plugins **compose**: an abstract aggregator plugin consumes typed
  services that platform-specific plugins provide (GitHub, GitLab, Linear, a
  CI system), so a new platform is a new provider package and no aggregator
  change.
- Keep credentials and network egress owned by the plugin that needs them; an
  aggregator that consumes a provider never sees the provider's secrets.
- Isolate plugins from the core and from each other so an experimental,
  marketplace-installed plugin can never crash or corrupt Agent Harbor.
- Treat every contract as versioned and negotiated so the framework can churn
  freely while experimental.

## Non-Goals

- **Not** a general application-scripting or automation API. Plugins extend
  _surfaces_; they do not drive the orchestrator, agents, or sessions. (That is
  the province of the [Task Orchestration SDK](Task-Orchestration-SDK.md) and
  the agent adapter layer.)
- **Not** a replacement for [AMPA](Agent-Messaging-and-Presence-Adapters.md).
  AMPA remains the answer for genuinely untrusted, non-JS, sandboxed,
  per-process adapters. The Plugin Framework is the _lighter, trusted-ish_
  tier for marketplace UI extensions (see
  [Relationship to Existing Systems](#relationship-to-existing-systems)).
- **Not** a new notification _delivery/routing_ system. Cross-channel delivery
  (email, SMS, chat, presence) remains
  [Notification Routing](Notification-Routing.md)'s job. `inbox-item`
  contributions populate the **dashboard inbox UI**; a plugin may _optionally_
  also route an item to other channels via Notification Routing, but that
  plumbing is not redefined here.
- **Not** the environment-setup component installer (the `EXTRAS="nix,direnv"`
  mechanism, now documented as [Cloud Setup Mixins](Cloud-Setup-Mixins.md)).
  That is an unrelated build/provisioning subsystem that formerly held the
  "Extras" name; see [Naming](#naming-extensions-plugins-and-cloud-setup-mixins).

## Status and Stability

- **Feature-gated.** The framework is enabled by an experimental
  [config-core](../../crates/config-core) flag (`experimental.plugins`), off by
  default. Only opted-in deployments load plugins, so churn never touches the
  default product.
- **Versioned and negotiated.** The host protocol, every extension-point
  contract, and every service interface carry a semver. The host and each
  plugin negotiate versions at load, reusing AMPA's manifest discipline:
  additive minor versions, and **unknown fields are preserved** rather than
  rejected, so a plugin built against a newer minor keeps working on an older
  host.
- **Experimental namespace.** Contracts still in flux are marked
  `experimental: true` (or an `x-` prefix on capability/interface names).
  Promotion to a stable, back-compat-guaranteed contract is a deliberate act,
  mirroring VS Code's _proposed API_ → _stable API_ graduation.
- **Contained blast radius.** Process isolation, per-plugin capability scoping,
  crash-restart-with-backoff, and per-frame size/rate budgets mean an
  experimental plugin cannot wedge the render loop, exceed its data scope, or
  destabilize core. This is what _lets_ the framework ship while experimental.

## V1 Contract Freeze

The stabilization milestone (X6) freezes **v1** of the contract surface. What is
frozen is the **contract**, not the feature: the framework still ships **off by
default** behind `experimental.plugins`, and freezing v1 does not turn it on. It
means the wire surface plugin authors build against is now stable and carries a
back-compatibility promise.

**What is frozen at v1.**

- The **Plugin Protocol** at `1.0` (`PROTOCOL_MAJOR`/`PROTOCOL_MINOR`), including
  the shared JSON Schema and the golden packet set.
- The four **extension-point contracts** — `panel`, `inbox-item`,
  `activity-feed`, `slot`.
- The two promoted **service interfaces** — `forge.provider@1` and
  `ci.provider@1` — lifted from their `repo-stats`-owned drafts to host-level
  shared contracts (resolving the open question on interface ownership).

**The back-compatibility guarantee.** Within protocol major version 1, a plugin
built against any `1.x` contract keeps working on any host that speaks `1.y`.
Minor versions are strictly **additive**: new optional message fields, new
methods, and new extension-point / service-interface minors may be introduced,
but **no existing field is removed or retyped and no new required field is
added**. Unknown (newer-minor) fields are **preserved, never rejected**, and
versions negotiate down to the highest common minor. A change that would break
this promise requires a **new major** version. Any contract still marked
`experimental: true` (or `x-`-prefixed) is explicitly outside this guarantee
until promoted.

**How the freeze is enforced.** The freeze is machine-checkable, not a comment: a
recorded **baseline** (`fixtures/v1-baseline/contract-v1.json`) pins the SHA-256
of the schema and every golden packet plus the frozen version constants. The
conformance kit's baseline check trips if the surface drifts, so a change to the
wire contract cannot land silently — it forces a deliberate, reviewed re-freeze.
The same kit ships a **compatibility checker** that classifies a candidate
contract against the baseline as _additive_ (a legal new minor) or _breaking_ (a
required major bump), and a **host mock + plugin mock** so authors can validate
their producer packets against a pinned contract version with no running core.

## Concepts

The whole model is five concepts. Everything else is detail on these.

1. **Plugin** — an installable package with a **manifest** declaring its
   contributions, the services it provides/consumes, and the host capabilities
   it requests. Plugin code runs in the Plugin Host, never in the core process
   or the WebUI's browser context.
2. **Plugin Host** — an Agent-Harbor-shipped JavaScript process that loads
   plugin packages and speaks the **Plugin Protocol** to the Rust core on their
   behalf. The host is the easy on-ramp; **the protocol is the real contract**,
   so an advanced author may implement it directly as their own process in any
   language.
3. **Extension Point** — a named, typed, versioned slot that the host (or
   another plugin) defines and a plugin fills, each carrying a **tier** (OSS core
   or commercial platform). The host defines a short catalog: `panel`,
   `inbox-item`, `activity-feed`, `slot`.
4. **Frame** — the universal render unit: an HTML fragment (WebUI) or an ANSI
   terminal frame (TUI), streamed live and composited into a host-allocated
   **box**, with an event back-channel for interaction. Panels own a large box;
   inbox/feed/slot contributions get small, host-placed boxes.
5. **Service** — a versioned interface a plugin **provides** or **consumes**,
   brokered by the host. Services are how plugins compose; brokering is where
   the credential-ownership boundary is enforced.

Two supporting mechanisms round these out: **Capabilities** (the resource-access
layer — data read, time series, secrets, network, webhook) and the **Manifest**
(the static declaration that ties it all together).

## Packaging: Plugins and Extensions

A **plugin** is the technical artifact this spec defines. An **extension** is the
_distribution_ unit of the Extensions marketplace, and it is the larger concept. An
extension may bundle:

- one or more **plugins** — UI contributions, services, capabilities (this spec);
- **skills and plugin files for the third-party coding agents** (e.g. a Claude
  Code skill or an agent plugin) that Agent Harbor installs into the relevant
  agent when the extension is installed;
- supporting assets (icons, docs, default config).

Installing an extension installs each part into the right place: plugins into the
Plugin Host, agent skills/plugins into the agent adapter layer
([`ah-agents`](../../crates/ah-agents)). So one marketplace entry — say a
`repo-stats` extension — can ship both the repo-stats UI plugin _and_ a companion
agent skill that teaches a coding agent to query those stats. This spec covers
the plugin part; the extension manifest that lists an extension's parts is the unified
`extension.toml` superset defined in [Extensions](Extensions.md), which references a UI
plugin via a `[[ui_plugins]]` entry (`path = "<dir with ah-plugin.json>"`)
alongside its `[[skills]]` / `[[mcp_servers]]` / `[[credentials]]`. The
standalone `ah-extra.json` envelope is retired into that superset, so a plugin
and its agent pieces install and enable under **one** path. Whether the extension
_affects agent sessions_ is the `extension.toml` `affects_sessions` classification;
a pure `[[ui_plugins]]` extension is workspace-surface-only.

## Architecture

```
  ┌─────────────────────────── Agent Harbor core (Rust) ───────────────────────────┐
  │  ah-rest-server (SSE/WS fan-out)      ah-tui (ratatui render loop)               │
  │        │ web frames + events                 │ tui frames + key/resize events    │
  │        └──────────────┬──────────────────────┘                                   │
  │                       │  Plugin Protocol (JSON-RPC over stdio/WS)                 │
  └───────────────────────┼──────────────────────────────────────────────────────── ┘
                          │
              ┌───────────▼──────────── Plugin Host (JavaScript) ──────────────┐
              │  loads packages · brokers services · enforces capability scopes │
              │   ┌──────────┐   ┌──────────┐   ┌──────────┐   ┌──────────┐     │
              │   │repo-stats│──▶│  github  │   │  gitlab  │   │  ci-x    │     │
              │   │aggregator│   │(provider)│   │(provider)│   │(provider)│     │
              │   └──────────┘   └──────────┘   └──────────┘   └──────────┘     │
              │        │ consumes forge.provider / ci.provider (host-brokered)  │
              └────────┴──────────────────────────────────────────────────────┘
```

- **Isolation.** Plugins run in the Plugin Host, out of the Rust core process.
  Within the host, each plugin runs in its own **worker** (worker thread /
  isolate) so one plugin's CPU or crash is contained. Plugin code never runs in
  the WebUI browser context — the browser only ever receives host-mediated
  frames.
- **Transport reuse.** WebUI frames and events ride the existing
  [`js-libs/sse-client`](../../js-libs/sse-client) + `ah-rest-server` WebSocket
  fan-out; a single connection multiplexes all panels, demuxed by contribution
  id. TUI frames feed the existing `ah-tui` ratatui render loop.
- **Supervision.** The host starts under core supervision, restarts crashed
  plugin workers with backoff, and reports plugin health.

## Extension Points

The host defines four kinds. They share the frame/compositing model and differ in
**who owns placement**, **what typed data accompanies the item**, and the
**tier** (OSS core vs commercial platform) of the surface they target.

| Kind            | Tier       | Placement owner                     | Plugin supplies                                                                                       | First target                           |
| --------------- | ---------- | ----------------------------------- | ----------------------------------------------------------------------------------------------------- | -------------------------------------- |
| `panel`         | OSS        | Plugin, inside a host-allocated box | Full frame + interaction handlers                                                                     | Analytics screen tiles                 |
| `inbox-item`    | OSS        | Host (dashboard inbox)              | Typed **actionable** item (kind, title, body, urgency, `actions[]`, state, links)                     | Dashboard Input-Required inbox         |
| `activity-feed` | Commercial | Host (per-user activity feed)       | Typed **informational** item (kind, sortKey, ts, title, body, links) **+ optional constrained frame** | Per-user activity feed                 |
| `slot`          | OSS        | Host                                | Tiny typed widget or frame                                                                            | Status bar, task-card badge, indicator |

- **`panel`** is box-ownership: the plugin free-renders. The Analytics screen
  becomes a **container** that lays panels out (grid on web, stacked/tabbed
  `Rect`s in the TUI), owns the scope tab strip (session/project/global) and
  time range, and forwards resize/theme/scope/interaction events to the plugin.
  This is also where the user-arrangeable dashboard the Analytics screen lacks
  today comes from.
- **`inbox-item`** adds **actionable items** to the dashboard **Input-Required
  inbox** — the attention surface (header bell + counter, Input Required Modal,
  task cards) that today holds agent-driving tasks (sessions needing input). A
  plugin item is _not_ an agent session; it is an external attention item — "a PR
  is waiting for your review", "an incident was opened", "an approval is
  requested" — so the inbox becomes the user's whole-work-life command center,
  not just an agent driver. Items are **actionable** (`actions[]`: open, approve,
  snooze, dismiss) and carry **state** (pending/done/dismissed); the host owns
  ordering, grouping, and the card render, and attributes each item to its source
  so plugin items are visibly distinct from agent tasks. This is a UI surface,
  **not** the [Notification Routing](Notification-Routing.md) delivery layer (see
  [Relationship](#relationship-to-existing-systems)).
- **`activity-feed`** contributes **informational** per-user activity items —
  "performed a code review", "created an issue" — to the **per-user activity
  feed** (commercial, platform-gated), a review surface adjacent to the existing
  Prompt Feed. The host owns ordering, virtualization, and accessibility, and
  **sanitizes** item text — extending the existing
  [`activity_feed_sanitization`](../../crates/ah-tui/tests/activity_feed_sanitization.rs)
  discipline to plugin content. A plugin _may_ supply a size-limited per-item
  frame, but never controls where the item sorts.
- **`slot`** is a tiny box in a host-managed inline location.

**Targeting is explicit.** Because each extension point declares its tier, a
plugin's **manifest makes plain what it targets** — and a plugin that contributes
to _any_ commercial-tier point is a commercial plugin: on an OSS deployment those
contributions are never loaded, fetched, or rendered (the same way the
`commercialAnalytics` / `promptFeed` capabilities gate today). The marketplace
surfaces each extension's targets and tier so install-time expectations are legible.

## The Frame Protocol

One mechanism, two surface encodings, live, with an event round-trip. The
WebUI half is deliberately an "Agent Harbor mini-LiveView": since SolidJS has no
first-party server-driven-UI story, the host provides a small client runtime.

**WebUI (HTML).**

- The plugin (server-side, in the host) holds contribution state and emits an
  HTML fragment on each change.
- The AH client runtime **morphs** the fragment into the contribution's box
  (idiomorph/morphdom — preserving focus, form, and scroll), rather than
  replacing `innerHTML`.
- **Event round-trip.** The HTML carries declarative bindings
  (`data-ah-action="refresh"`, `data-ah-model="range"`). The runtime delegates
  those events and forwards them over the wire to the plugin, which updates
  state and pushes a new fragment. This is `wire:click` / `phx-click`.
- **Trust boundary.** Plugin code runs only in the host; the browser receives
  HTML + declarative bindings, never plugin JavaScript. A buggy plugin can
  corrupt its own box's HTML but cannot execute script in the AH page, read
  another contribution's DOM, or crash the WebUI.

**TUI (ANSI terminal frame).**

- Agent Harbor owns the ratatui layout and allocates each contribution a `Rect`;
  the plugin renders the **content of that box** as an **ANSI terminal frame**,
  drawing to a virtual terminal sized to the box. `ah-tui` runs a VT parser over
  the plugin's output and composites the resulting screen into the `Rect` — the
  technique tmux/zellij panes and the ratatui `tui-term` widget use. Because the
  parser renders into a fixed-size grid, a plugin cannot draw outside its box.
  The plugin may therefore use any terminal-rendering library it likes. (A
  structured **cell buffer** is an equivalent wire alternative to a raw ANSI
  byte stream; see [Open Questions](#open-questions).)
- **Focus + input.** When a contribution is focused, `ah-tui` forwards key
  events to the plugin; resize sends new box dimensions so the plugin re-renders
  to the new size.

A plugin that wants both surfaces implements two renderers (`renderWeb` →
HTML, `renderTui` → cells) over shared internal state/data logic. This is the
accepted cost of surface-native fidelity; the framework does **not** derive both
from one representation.

## Services and Composition

Plugins compose through versioned service interfaces, following VS Code's
extension-to-extension `exports` model but **host-brokered** so trust is
enforced at the boundary.

- A plugin **`provides`** an implementation of a named, versioned interface
  (e.g. `forge.provider@1`, `ci.provider@1`).
- A plugin **`consumes`** one or more implementations of an interface, declared
  with a cardinality. The host resolves consumers to providers at load and
  hands the consumer a **registry handle** (`forges.detect(repo) → [provider…]`)
  — the same "registry of typed provider adapters with runtime detection"
  idiom the Rust core already uses in
  [`cloud-providers`](../../crates/cloud-providers) (`ProviderRegistry`) and
  [`ah-agents`](../../crates/ah-agents) (`AgentExecutor`), lifted into the
  plugin layer.
- **Brokering + credential ownership.** Cross-plugin calls route through the
  host, never peer-to-peer, so the host enforces capability scoping and rate
  limits. The security property this buys: **the provider owns the credential,
  the network egress, and the webhook; the consumer owns none of them.**
  `repo-stats` calls `forge.listOpenPRs(repo)` and gets normalized data — it
  never holds the GitHub token and cannot exfiltrate it. This is AMPA's
  tenant-safety property applied between plugins.
- **Interface ownership.** An interface may be defined by a plugin (simplest —
  the consumer owns the contract) or promoted to a **host-level shared
  contract** once a second consumer appears. `repo-stats` defines
  `forge.provider` / `ci.provider` initially (drafted in [Forge & CI Provider
  Contracts](Forge-CI-Provider-Contracts.md)); promotion is an
  [open question](#open-questions).

## Host Capabilities

The resource-access layer. Capabilities are requested in the manifest and
granted at install; "trusted-ish" still means _scoped_.

| Capability   | Grants                                                                                                               | Backed by                                           |
| ------------ | -------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------- |
| `data.read`  | Scoped, tenant-safe read of the `ah-analytics` rollup + event stream, honoring the host's current scope + time range | [`ah-analytics`](../../crates/ah-analytics) views   |
| `timeseries` | A plugin-namespaced append/query time-series store; host owns retention + rollup                                     | `ah-analytics` substrate (plugin-namespaced series) |
| `secrets`    | Named secrets from the host secret store (e.g. `github_token`)                                                       | Host secret store                                   |
| `network`    | Egress to an allow-listed host set                                                                                   | Host egress proxy                                   |
| `webhook`    | An inbound, signature-verified route `POST /extensions/{plugin}/webhook`                                             | `ah-rest-server`                                    |
| `poll`       | A managed poll scheduler with durable cursors (watermark resume)                                                     | Host scheduler                                      |

The `timeseries` capability is the one that makes "time series for X" cheap for
_every_ plugin: a plugin computes and stores a view, it does not reinvent
collection, storage, retention, or rollup.

## Shared and Tenant Tiers (EXPERIMENTAL)

A plugin declares, per contribution and per service, an optional
`scope: "shared" | "tenant"` (default `"tenant"` — the safest). This partitions
its work into two host **execution tiers**:

- **Shared tier** — tenant-agnostic work: a forge's public-metadata cache,
  connection/rate pools, static compute. It runs **once**, in a single shared
  execution with **no tenant `CallContext`**, so it structurally _cannot_ be
  granted or read tenant secrets/data. Its output is reusable across every
  tenant.
- **Tenant tier** — work that touches tenant secrets/data/config. It runs with a
  per-tenant `CallContext{tenant}` and its state is **tenant-namespaced** (the
  same `(tenant, plugin, …)` keying the capability layer already uses). Its
  output belongs to that tenant only.

The tier is a property of the `CallContext`, not a convention: a shared context
(`CallContext::shared(plugin)`) has **no** tenant field to read, while a tenant
context (`CallContext::new(tenant, plugin)`) carries one. The capability broker
uses this fact to make the shared tier's tenant-blindness **structural**:

- **Broker denial.** For a shared context, the broker denies every _tenant-scoped_
  capability — `secrets`, `data.read`, `timeseries`, and every other capability
  whose backing state is tenant-keyed — _before any grant is consulted_. A shared
  execution has no tenant, so there is nothing to key the resource by; the denial
  is not a policy that could be forgotten. Only tenant-agnostic egress
  (`network`, which carries no tenant credential) is reachable from the shared
  tier, so it can still do useful public work. Even a shared install that was
  _granted_ `secrets`/`data` can never exercise them.
- **State partitioning.** Host-owned plugin state is keyed by a state namespace:
  the one **shared** namespace (not tenant-keyed, common to all tenants) or a
  per-**tenant** namespace (isolated, the tenant-tier keying). A tenant read
  layers its own namespace over the common shared namespace (shared is read-only
  from a tenant context); a shared read sees only shared state. So one shared
  computation serves every tenant, while tenant A's state remains invisible to
  tenant B — isolation is in the key, not a filter.

**Host wiring.** The host runs a plugin's shared-scope contributions/services in
one shared execution (no tenant) and its tenant-scope work per tenant. The
simplest correct model: a shared context (no tenant) for the shared units and a
per-tenant context for the tenant units; the shared unit's output is published
to the shared state namespace and reused by each tenant. Everything stays behind
the off-by-default `experimental.plugins` gate.

**Deployed path (X9b-2).** In the DEPLOYED supervised host the model above runs
over real `worker_threads`, per tenant:

- **Per-`(tenant, plugin)` enablement.** Enabling a plugin is scoped to a tenant.
  The authoritative enablement is **configuration** — the `extensions.<name>.enabled`
  keys of the `extensions` config fragment specified in [Extensions](Extensions.md)
  "Configuration-Backed Enablement" — not an ephemeral, rewritten-on-change file. The
  enablement file the supervised host reads on (re)spawn
  (`AH_PLUGIN_HOST_ENABLEMENT_FILE`) is now a **read-only projection regenerated
  from the merged configuration** on reload, so enablement **survives restart**
  rather than being lost to an in-memory map that boot does not rehydrate; absent
  ⇒ the single-tenant default (every discovered plugin enabled for the default
  tenant `t1`). `POST /api/v1/plugin/enable` and `.../disable` (`{tenant, plugin}`)
  set the `extensions.<name>.enabled` key in the tenant's `extensions` fragment and reload
  the running host, so a change goes live without a caller-seeded restart.
  Enabling for tenant A never enables for tenant B — it is a distinct
  `(tenant, plugin)` enablement key in that tenant's fragment.
- **Execution.** For each enabled plugin the host runs its **shared-scope**
  contributions in ONE shared worker (no tenant context) and its **tenant-scope**
  contributions in one worker **per enabled tenant**. Each emitted frame is
  tagged: a tenant-tier frame with its tenant, a shared-tier frame with the list
  of tenants the plugin is enabled for.
- **Routing + authorization ("client sends + server authorizes").** The
  `GET /api/v1/plugin/{frames,inbox,activity,tui-frames}` SSE routes and the
  `POST /api/v1/plugin/{events,resize}` routes resolve their tenant from the
  authenticated viewer, then the `X-AH-Tenant` header (then the `?tenant=`
  query), defaulting to `t1` when none is present. The **clients derive the
  tenant from the authenticated viewer and send it**: the WebUI plugin surfaces
  append `?tenant=<tenantId>` (the viewer's tenant from `/api/v1/user/me` — the
  same identifier the server authorizes against; an org IS a tenant, so
  `org_members.org_id` references `tenants(id)`) to the `EventSource` URL and
  open it with `withCredentials: true` so the same-origin session cookie reaches
  the server, and send `X-AH-Tenant` on the events POST;
  the `ah-tui` dashboard sends `X-AH-Tenant` (from `AH_PLUGIN_TENANT`) on its
  GET + POSTs. The **server then authorizes** the requested tenant: when a
  request is genuinely authenticated (the tenant middleware injected a real,
  non-default `TenantContext`), that session's tenant is **authoritative** and a
  client that supplied a _different_ `?tenant=`/`X-AH-Tenant` is rejected `403`
  (the server never silently serves the wrong — or the client's — tenant). When
  there is no authenticated session (single-user default, tests, headless) the
  routes fall back to the header/query/default resolution byte-identically, so
  the single-tenant path is unchanged. The `PluginFrameHub` keeps a **separate
  broadcast channel per tenant**: a tenant-tier frame is delivered only to its
  producing tenant's channel, and a shared-tier frame is fanned to exactly the
  channels of the tenants the plugin is enabled for. A subscriber for tenant B
  therefore receives B's tenant-tier frames plus the shared-tier frames of
  plugins enabled for B, and **never** another tenant's tenant-tier frames — the
  isolation is a routing fact (now also a server-enforced authorization fact),
  not a filter the subscriber sets.

`scope` is an **additive, optional** manifest field: a plugin that never declares
it behaves exactly as before (every contribution/service is `tenant`-tier),
preserving the frozen v1 contract and unknown-field preservation.

## Manifest

A static declaration, VS Code-style. (Packaging format — a `package.json` field
vs a standalone `ah-plugin.json` — is an [open question](#open-questions); shape
shown below is illustrative.)

```jsonc
{
  "id": "repo-stats",
  "version": "0.3.0",
  "experimental": true,
  "surfaces": ["web", "tui"],
  "consumes": [
    { "interface": "forge.provider", "version": "^1", "cardinality": "many" },
    { "interface": "ci.provider", "version": "^1", "cardinality": "many" },
  ],
  "contributes": {
    "panels": [
      { "id": "repo-overview", "title": "Repository Stats", "minSize": { "w": 40, "h": 12 } },
    ],
    "inboxItems": [{ "id": "review-waiting", "kinds": ["pr.review-requested", "ci.broken"] }],
  },
  "capabilities": { "data": ["read"], "timeseries": true },
}
```

A platform provider is smaller and owns the credentials:

```jsonc
{
  "id": "github",
  "version": "1.2.0",
  "provides": [{ "interface": "forge.provider", "version": "1.2", "impl": "GithubForge" }],
  "capabilities": { "network": ["api.github.com"], "secrets": ["github_token"], "webhook": true },
}
```

A commercial plugin targets a commercial-tier surface — which is what makes it a
commercial plugin; the host loads it only on the platform:

```jsonc
{
  "id": "work-activity",
  "version": "0.1.0",
  "experimental": true,
  "surfaces": ["web"],
  "consumes": [{ "interface": "forge.provider", "version": "^1", "cardinality": "many" }],
  "contributes": {
    "activityFeed": [{ "id": "user-activity", "kinds": ["review.performed", "issue.created"] }],
  },
}
```

## Plugin Protocol

JSON-RPC-style, host ↔ core, over stdio or WS. Versioned and negotiated at
`hello`.

```
Host → Core
  hello                 { protocol: "1", plugins: [{ id, version, contributes, consumes, provides, capabilities }] }
  panel/web/frame       { contributionId, viewer, html, morph: "outer" | "inner" }
  panel/tui/frame       { contributionId, viewer, ansi | cells, cursor? }
  activity/item         { contributionId, item: { kind, sortKey, ts, title, body, links, frame? } }  // → activity feed (commercial)
  inbox/upsert          { contributionId, item: { kind, title, body, urgency, actions, state, links, ts } }  // → dashboard inbox
  inbox/retract         { contributionId, itemId }
  data/subscribe        { scope: "session" | "project" | "global", id?, metrics: [...] }
  data/query            { ... }                          // one-shot rollup read
  timeseries/append     { series, points: [{ labels, value, unit?, ts }] }
  timeseries/query      { series, scope, range, rollup }

Core → Host
  contribution/open     { contributionId, surface, viewer, box: {w,h}, scope, timeRange, theme }
  contribution/event    { contributionId, surface, event: { type: "action" | "input" | "key", name, value } }
  contribution/resize   { contributionId, box }
  contribution/close    { contributionId }
  data/sample           { ... }                          // streamed metric samples
  service/invoke        { requestId, interface, method, args }   // broker → provider
  service/result        { requestId, value | error }
```

## CI Custom Metrics Scheme

The standardized per-file metric export for `ci.provider` plugins. A CI job
writes metric artifacts under a conventional path (e.g. `.ah/metrics/*.jsonl`),
one record per line:

```json
{ "metric": "coverage.line", "value": 87.4, "unit": "percent",
  "file": "src/router.rs", "labels": { "project": "core" }, "ts": "2026-07-17T10:03:00Z" }
{ "metric": "bundle.bytes", "value": 148213, "unit": "bytes",
  "file": "webui/app/dist/index.js", "labels": { "project": "webui" } }
```

- The optional **`file`** field is what makes a metric "per file": it attributes
  the value to a source path, enabling per-file time series and file×time
  heatmaps (coverage, complexity, bundle size, lint counts over time).
- On CI completion (webhook or artifact fetch), the `ci.provider` plugin — or a
  generic host collector — ingests the file and appends to the `timeseries`
  store keyed by `(plugin, project, file, metric)`.
- The `metric` namespace and `labels` are the plugin's to define; the host only
  stores and serves. JSONL is the friendly default for per-file attribution;
  export stays **OpenMetrics-compatible** so existing CI tooling can emit it.

## Worked Example: repo-stats

`repo-stats` is the framework's first plugin and its proof of composition. It is
**platform-agnostic**: it contains no GitHub/GitLab/Linear code.

- **Consumes** `forge.provider` (commits, PRs, reviewer data, PR event streams)
  and `ci.provider` (job status, durations, custom-metric artifacts) — drafted in
  [Forge & CI Provider Contracts](Forge-CI-Provider-Contracts.md).
- **Provides** (all OSS-tier): an Analytics `panel` (merged-commit and merged-PR
  counts; PRs-waiting-for-review time series; human-reviewer stats; current CI
  status + CI-status time series; average CI job time per project + time series;
  custom-project-metric time series) and `inbox-item`s — _actionable_ attention
  items like "PR waiting for your review > N days" (actions: Open, Snooze) and
  "CI broken on `main`" (actions: Open run, Dismiss).
- **Owns no secrets.** The `github` / `gitlab` / `ci-x` provider plugins hold
  the tokens, the network egress, and the webhooks, and normalize their APIs
  into the common model. Adding Gitea or Bitbucket is a new provider package and
  **no `repo-stats` change**.

A sibling **`work-activity`** plugin (commercial-tier) reuses the _same_
`forge.provider` implementations to emit `activity-feed` items — "performed a
code review", "created an issue" — into the per-user activity feed. Two plugins,
one provider set, different surfaces and tiers: this makes the "what does a plugin
target?" distinction concrete — `repo-stats` is an OSS plugin (panel + inbox),
`work-activity` is a commercial plugin (activity feed), and an OSS deployment
loads only the former.

Together they exercise the whole framework: composition, the panel / inbox-item /
activity-feed extension points across both tiers, the time-series store, and the
CI custom-metrics scheme.

## Testing Strategy

The framework has many producer/consumer pairs (N plugins × M surfaces × K scopes
× 2 tiers), so a naive end-to-end matrix would both explode combinatorially and be
too heavy to run often. Instead we test **at the contract seams** and use pinned
**golden packets** to decouple the two halves of each seam — keeping the
frequently-run tiers fast and headless and reserving browser/e2e for a thin wiring
layer. This is only possible because the data contracts (below) are defined
sharply enough to serialize.

### Layers

- **T0 — Contract conformance (pure, milliseconds).** Every wire contract — the
  Plugin Protocol messages, the `inbox-item` / `activity-feed` item shapes, the
  service interfaces (`forge.provider`, `ci.provider`), the `AnalyticsRollup` /
  `data/sample` / `timeseries` packets, and the CI metrics JSONL — has a shared
  schema. Producers and consumers both validate against it, so a contract change
  fails loudly on both sides. This tier is the fast graduation path for the X6
  conformance harness.
- **T1 — Producer golden tests (headless).** Given fixed inputs, a component
  emits a byte-exact / schema-valid **golden packet**: recorded session events →
  golden `AnalyticsRollup` (this _is_ the "analytics data is processed correctly"
  proof); a golden CI `.ah/metrics` file → golden `timeseries/append`; recorded
  forge API responses → golden normalized model; `repo-stats` given a golden
  rollup + golden provider data → golden `panel/web/frame` HTML, golden
  `inbox/upsert` items, and a golden TUI frame. No browser, no network (forge/CI
  responses are recorded fixtures).
- **T2 — Consumer golden tests (mostly headless, some browser).** Given a golden
  packet, a renderer produces the expected surface. The TUI renderer VT-parses a
  golden ANSI frame into a **text cell-grid snapshot** (pure Rust, diffable). The
  WebUI renderer morphs a golden HTML fragment and asserts a **serialized DOM
  snapshot** (headless jsdom/happy-dom). Only a handful of canonical surfaces get
  **browser** tests (Playwright) — visual regression + the interaction round-trip
  (`data-ah-action` → event → new frame).
- **T3 — Seam / wiring integration (few).** One representative path per surface
  proves T1 output actually reaches T2 input over the real protocol + transport
  (host → core → SSE → browser; host → core → `ah-tui`). A thin layer, not the
  matrix.
- **T4 — Tenant isolation & security (focused, headless).** Multi-tenant
  scenarios asserted at the protocol/data layer: a plugin enabled for tenant A is
  never loaded, fetched, or rendered for tenant B (no protocol traffic, no data,
  no UI); `data.read` / `timeseries` reads are denied across tenants and no
  cross-tenant bytes appear in any packet; a plugin crash/hang in one tenant's
  worker does not perturb another's rendering. A couple of browser checks confirm
  the UI reflects the isolation.

Because T1 and T2 are decoupled by the golden packet, "many plugins × many
surfaces" coverage is bought by composing independently-verified halves — so the
expensive tiers (T3, T4, browser) stay small and stable.

### Fixtures and test-data management

The goal is thorough golden coverage **without ballooning the git repo**.

- **Prefer generate-don't-store.** Where inputs are large but deterministic
  (analytics sample corpora, synthetic forge/CI histories), commit a small
  **seed + generator** and produce the corpus at test time rather than storing the
  artifact. Store golden **outputs** (smaller, summarized), not large golden
  **inputs**.
- **Text goldens live in git.** JSON packets, HTML fragments, DOM snapshots, and
  TUI cell-grid snapshots are text — diffable and reviewable, so a contract change
  shows up as a golden diff in code review. Keep them in-repo.
- **Large binaries live outside git via git-annex.** Browser visual-regression
  images and any unavoidable large corpora are annexed: pointers in git, content
  on a remote, fetched on demand. Devs running the T0–T2 text tiers need **no**
  annexed content; CI fetches only the subset the browser/visual tier needs — so
  clones stay small and most runs stay light. (git-lfs is the simpler alternative
  if the team prefers hosting-integrated tooling, but it pulls all referenced
  pointers; git-annex's on-demand, multi-remote, droppable content fits the
  "don't balloon the repo, fetch a subset" goal better.)
- **Determinism.** Golden tests inject a fixed clock/seed and pin ids and ordering
  so packets are stable across runs — a prerequisite for byte-exact goldens and
  cheap diffs.

## Trust and Security Model

- **Two tiers under one marketplace.** The Plugin Framework is the _lighter_
  tier: marketplace-vetted, trusted-ish packages loaded into the shared JS host,
  isolated from core by a process boundary and from each other by per-plugin
  workers, and constrained by capability scoping. Genuinely untrusted or non-JS
  extensions remain [AMPA](Agent-Messaging-and-Presence-Adapters.md)'s job.
- **Rendering isolation.** Plugin code never reaches the browser JS context; the
  WebUI receives host-mediated HTML only (scripts stripped, styles scoped to the
  box). TUI ANSI frames are VT-parsed by `ah-tui` into a fixed-size grid and
  clipped to the contribution's `Rect`, and feed/slot text is sanitized by the
  host.
- **Data isolation.** `data.read` and `timeseries` are scope-checked against the
  viewer's tenant and the host's current scope. A plugin cannot read outside its
  granted scopes or another plugin's namespaced series.
- **Credential isolation.** Secrets are held by the provider that declares them;
  consumers reach data only through host-brokered service calls.
- **Resource budgets.** Per-frame size and per-contribution frame-rate budgets
  prevent a plugin from wedging the render loop; workers are killed and
  restarted with backoff on crash or budget breach.

## Relationship to Existing Systems

- **AMPA** — the out-of-process, manifest-declared, sandboxed adapter model for
  untrusted, capability-negotiated, any-language extensions. The Plugin
  Framework reuses AMPA's _manifest discipline_ (versioning, unknown-field
  preservation) and _credential-ownership_ property, but is a lighter,
  JS-hosted, UI-focused tier. AMPA's human-attention items surface in the same
  dashboard inbox that `inbox-item` contributions populate.
- **Notification Routing** — the cross-channel **delivery/routing** layer
  (email, SMS, chat, presence, the `WebUiInbox` sink) is unchanged and remains
  how notifications reach the user across channels. The `inbox-item` extension
  point instead populates the **dashboard inbox attention surface** (the
  Input-Required inbox UI); the two interoperate — a plugin inbox item may
  optionally be routed to other channels through Notification Routing — but the
  extension point is a UI-surface contribution, not a new sink or source on the
  router.
- **ah-analytics** — the `data.read` and `timeseries` capabilities are scoped
  views over the existing analytics substrate. Plugin metrics live as
  plugin-namespaced series so a panel can correlate them with core metrics.
- **config-core** — the `experimental.plugins` flag and per-plugin capability
  grants are layered config.

### Naming: Extensions, plugins, and Cloud Setup Mixins

**Extensions** is the user-facing **marketplace**; an **extension** is its packaging unit
(see [Packaging](#packaging-plugins-and-extensions)). The **Plugin Framework** (this
spec) is the technical contract for the plugin part of an extension. The former
"Extras Framework" document — the `EXTRAS="nix,direnv"` environment installer —
has been renamed to [Cloud Setup Mixins](Cloud-Setup-Mixins.md) to free the name,
and the stale [Notification Routing](Notification-Routing.md) reference to it as
"the AH plugin loader" now points here. (The `EXTRAS` environment variable is
retained in that subsystem for backward compatibility and is unrelated to the
marketplace.)

## Open Questions

Decisions locked during design review are recorded here; the one remaining open
item is called out at the end.

1. **Plugin host topology.** _Resolved:_ a single shared JS Plugin Host with one
   **worker thread/isolate per plugin** — contains a plugin's CPU and crashes,
   lighter than process-per-plugin; escalate a specific plugin to its own process
   only if it proves necessary.
2. **TUI content model.** _Resolved:_ plugins render the box content as an **ANSI
   terminal frame**; `ah-tui` composites it into the allocated `Rect` via a VT
   parser (the tmux/zellij / `tui-term` technique), confined to its box. A
   structured **cell buffer** is an equivalent wire alternative. Agent Harbor owns
   all layout — `Rect` allocation, tabs, the scope strip, focus — the plugin owns
   only its box's content.
3. **Extension packaging / manifest location.** _Resolved (superseded):_ the extension
   manifest is the unified `extension.toml` superset defined in [Extensions](Extensions.md),
   which lists the extension's parts — `[[skills]]` / `[[mcp_servers]]` /
   `[[credentials]]` / `[[plugins]]` and `[[ui_plugins]]` (each referencing a
   per-plugin `ah-plugin.json` directory). The earlier standalone `ah-extra.json`
   envelope is folded into that superset, so a plugin and its agent pieces share
   ONE install/enable path; enablement is the `extensions` config fragment model in
   [Extensions](Extensions.md) (`extensions.<name>.enabled` keys across scopes), not a bare
   npm package and not a second manifest format.
4. **Time-series store ownership.** _Resolved:_ the **unified `ah-analytics`
   substrate with plugin-namespaced series** — one retention policy, and panels
   can correlate plugin metrics with core metrics.
5. **Service-interface ownership.** _Resolved:_ `repo-stats` **defines**
   `forge.provider` / `ci.provider` initially (drafted in [Forge & CI Provider
   Contracts](Forge-CI-Provider-Contracts.md)); **promote** them to host-level
   shared contracts at the X6 stabilization milestone.
6. **Feed & inbox targets.** _Resolved:_ `activity-feed` targets the **commercial
   per-user activity feed** (activities like "performed a code review", "created
   an issue"), delivered by commercial-tier plugins; `inbox-item` targets the
   **OSS dashboard Input-Required inbox** as _actionable_ items alongside agent
   tasks.
7. **Naming.** _Resolved:_ "Extensions" is the marketplace; the old installer doc is
   now [Cloud Setup Mixins](Cloud-Setup-Mixins.md); this spec is the Plugin
   Framework. See [Naming](#naming-extensions-plugins-and-cloud-setup-mixins).

**Resolved in X3 (was the last open item — the `inbox-item` UX design).**

- **`actions[]` vocabulary — a small, closed, typed set.** An inbox action is
  `{ id, label, kind, href?, confirm? }` where `kind` is one of exactly four:

  | kind      | semantics                 | link (`href`) | `confirm?` | resolves state      |
  | --------- | ------------------------- | ------------- | ---------- | ------------------- |
  | `open`    | navigate to a link target | **required**  | no         | — (non-terminal)    |
  | `approve` | affirm / accept           | no            | optional   | → `done`            |
  | `snooze`  | defer, resurface later    | no            | no         | — (stays `pending`) |
  | `dismiss` | reject / close            | no            | optional   | → `dismissed`       |

  `open`/`snooze` are **non-terminal** (the item stays actionable); `approve`/
  `dismiss` are **terminal** and resolve the item's `state`. Every click is
  delivered to the plugin as a `contribution/event` of `type: "action"`
  (`name` = the action id, `value` carries `itemId`/`actionKind`/`href`); the host
  may _additionally_ follow an `open` action's link. The plugin stays the source of
  truth and confirms a resolution with a fresh `inbox/upsert` or `inbox/retract`.
  Unknown kinds are rejected — the vocabulary is closed so the host card render is
  total.

- **Coexistence with agent task cards.** The inbox is a **single unified list** (so
  it is the user's whole-work-life command center), but every item declares a
  **source**: `agent` (a session needing input — the existing task cards) or
  `plugin:{id}` (attributed, visibly distinct via a source badge). Ordering is
  deterministic: **`(urgency desc, source: agent-before-plugin, ts asc)`** — the
  most urgent items lead; within an urgency band the agent's own task cards stay
  ahead of external plugin items; oldest-first breaks the final tie. Terminal or
  retracted items drop out of the rendered list.

  Both are implemented + tested in `crates/ah-plugin-protocol`
  (`inbox.rs::InboxModel`, `tests/inbox_item.rs`).
