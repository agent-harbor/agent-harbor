---
title: Plugin Framework
status: Draft (Experimental)
last_updated: 2026-12-17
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
  the agent adapter layer.) The [`sessions.read`](#sessions-read) capability
  lets a granted plugin _see_ its tenant's sessions; it has no write.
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
  mechanism, later called Cloud Setup Mixins and since retired: a cloud
  environment's tools come from a Reprobuild bundle,
  [Cloud-Environments.md](Cloud-Environments.md) § What this replaces).
  That was an unrelated build/provisioning subsystem that formerly held the
  "Extras" name; see [Naming](#naming-extensions-plugins-and-cloud-setup-mixins).

## Authoritative requirements

Operator decisions of 2026-11-11, approved 2026-11-11 in the operator's review
of the promotion monitor's full-width table
([2026-11-04-Promotion-Monitor.milestones.org](../milestones/2026-11-04-Promotion-Monitor.milestones.org),
PMON-P1 "Operator review, round 2") (PF-AREQ1 to PF-AREQ3), and the operator's
decisions of 2026-11-22 on how a plugin reads the session list (PF-AREQ4,
approved 2026-11-22 by the operator, relayed by the promotions manager; same
file, PMON-M3) and how it reads GitHub (PF-AREQ5, approved the same way; same
file, PMON-M4), and the operator's decision of 2026-12-16 on where a plugin
keeps its data (PF-AREQ6 and PF-AREQ7, approved 2026-12-16 by ZK in the
cloud-fit monitor's planning,
[2026-12-15-Workspace-Cloud-Fit-Panel.milestones.org](../milestones/2026-12-15-Workspace-Cloud-Fit-Panel.milestones.org),
CFM-M1). PF-AREQ8 records the operator's requirement of 2026-12-17 that the
promotions page be reachable from every machine logged in to the central hub,
quoted from the session in which the operator stated it; the design that serves it
([Deployment: a packaged server runs plugins](#deployment-a-packaged-server-runs-plugins))
is proposed, not yet approved. The contracts specified before 2026-11-11 carry
no areq ids.

<a id="pf-areq1"></a>

### PF-AREQ1: A panel can ask for the whole row

A `panel` contribution can declare that it needs the whole width of the
container it is placed in, and the WebUI Analytics screen then gives it the
whole row of its panel grid, while panels that do not ask keep one cell.
Non-negotiable constraint (the operator chose the means): the request is an
optional placement hint `span: "row"` beside `minSize` in the manifest's panel
declaration. _Why_: a table of tens of repositories is unreadable in a third of
the screen, and a per-panel opt-in changes no other plugin's panel.
_Observed_: on the Analytics screen at 1280 px and wider, a panel declaring
`span: "row"` is as wide as the grid, and a panel without it is one column
wide. Design: [Panel placement hint](#panel-placement-hint-span).

<a id="pf-areq2"></a>

### PF-AREQ2: The host passes a plugin its settings

A plugin's settings (for example how often it refreshes, or which sessions own
which repositories) are configured per scope by an operator and reach the
plugin through the host, so the plugin hard-codes none of them, and a changed
value reaches the running plugin. _Why_: a plugin that hard-codes its settings
needs a new build for every campaign. _Observed_: setting
`extensions.promotion-monitor.options.refresh-interval` changes the interval at
which the running promotion monitor refreshes, with no plugin change and no
host restart. Design: [Plugin options](#plugin-options).

<a id="pf-areq3"></a>

### PF-AREQ3: A TUI plugin renders for its real box

The host tells a plugin the real size of its TUI box (columns × rows) when the
box is first laid out and whenever it changes, and the plugin renders for that
size. _Why_: a plugin told no size renders for a guess, so its frame is clipped
in a small terminal and leaves the band half empty in a large one.
_Observed_: in a 120 × 40 terminal the promotion monitor receives the
Analytics band's content size (118 × 6 today) once its panel is first laid out,
never the terminal's size, and its next frame fills that box; after the
terminal is resized to 80 columns it receives 78 × 6 and its next frame fits. Design: [Box size](#box-size).

<a id="pf-areq4"></a>

### PF-AREQ4: A plugin sees its tenant's sessions only when granted

A plugin can read which sessions its tenant has, and whether each awaits
input, only through a capability of its own that its manifest declares and
the host grants explicitly per plugin. Non-negotiable constraints (the
operator chose the means): it is a **new dedicated capability**, `sessions.read`,
not bundled into `data.read`; it is read-only; it never shows another
tenant's sessions or a session's content. _Why_: a monitor that tells an
operator which session owns a repository, and which waits for input, needs the
session list, and a session list is more sensitive than the analytics rollup,
so having `data.read` must not bring it along. _Observed_: the promotion
monitor, whose manifest declares `"sessions": ["read"]`, names the running
session that owns each repository and raises an inbox item for one that awaits
input; a plugin that declares only `data.read` asking the same is refused with
`not-granted`, and a plugin enabled for tenant A never receives a session of
tenant B. Design: [Sessions read](#sessions-read).

<a id="pf-areq5"></a>

### PF-AREQ5: A plugin reads GitHub without holding a credential

A plugin that needs a forge's branches, comparisons and pull request checks
gets them through the `forge.provider` service, and on a server configured
with a GitHub token the server itself provides that service for GitHub, so the
plugin never holds a token. Non-negotiable constraints (the operator chose the
means): `forge.provider@1` is **extended** with branch, comparison and
pull-request-check calls, additively; the server makes the GitHub calls with
its own token; secrets are **not** passed into the plugin host. _Why_: a
plugin that holds the token can leak it, and the promotion monitor cannot run
on a real server otherwise. _Observed_: the promotion monitor, whose manifest
declares no `network` and no `secrets`, shows every repository's promotion
phase on a server whose GitHub token is configured; the token appears in
neither the plugin host's environment nor any line between the server and the
host. Design: [Core providers](#core-providers),
[Forge & CI Provider Contracts](Forge-CI-Provider-Contracts.md#refs-comparisons-and-pull-request-checks-11).

<a id="pf-areq6"></a>

### PF-AREQ6: A plugin keeps time series without a database of its own

A plugin granted `timeseries` appends points to series it names, and reads
them back by time range and labels, including the newest points of each label
group. The host keeps the points across plugin and host restarts and owns
their retention. A plugin never sees another plugin's series, nor another
tenant's. The operator, verbatim (2026-12-16, choosing how the cloud-fit
monitor stores its measurements): "I think you should build the timeseries
abstraction." _Why:_ every monitoring plugin needs history (the latest value
per repository, a regression against the previous one), and one store owned
by the host beats a database per plugin. _Observed:_ the cloud-fit monitor
appends a measurement and reads it back as the newest point for its
repository after the plugin host restarts. A plugin whose manifest does not
declare `"timeseries": true` is refused with `not-granted`, and tenant B's
worker of the same plugin reads none of tenant A's points. Design:
[Time series](#time-series).

<a id="pf-areq7"></a>

### PF-AREQ7: A plugin can be given a private directory

A plugin granted `storage` gets a directory of its own on the server's disk,
per tenant, that persists across restarts. It can build any storage it needs
there. The operator, verbatim (2026-12-16): "Extensions can also be given a
directory they can use to implement arbitrary storage solutions". _Why:_ a
fixed set of host stores cannot anticipate every plugin, and an extension's
own tools (a CLI, a CI step) need somewhere to hand data to its plugin.
_Observed:_ the cloud-fit monitor, whose manifest declares
`"storage": ["dir"]`, reads the measurement files its CLI wrote into that
directory. Two tenants get two directories, and a plugin without the
declaration is refused with `not-granted`. Design:
[Plugin storage](#plugin-storage).

<a id="pf-areq8"></a>

### PF-AREQ8: The promotions page is reachable from every machine logged in to the central hub

The operator opens the up-to-date promotions page from any of their computers
that is logged in to the central hub.

The operator, verbatim, 2026-12-17, in the promotions manager's session on m4
(`/Users/zahary/.claude/projects/-Users-zahary-dotfiles/a84781b6-7386-4d9c-8b63-37116d1e084e.jsonl`):

- line 137921: "I'd like to be able to look at the up-to-date promotions page
  within agent harbor on m1-mini."
- line 138130, the operator's free-text answer to a question about where the
  page should run: "The architecture should be such that I can access the
  promotion page from any of my computers where I'm logged in with the
  central hub".

_Why:_ the monitor runs only where a source checkout starts its plugin host,
so the promotions page exists on one machine and not on the others.

_Observed:_ on a second machine logged in to the hub (m1-mini), the WebUI
Analytics screen shows the promotions table. Every column of every repository
equals `promotion-status --json` taken at the same time on m4, the owning
session included. Verified by PMON-M4.

☐ _Proposed, not the operator's words (2026-12-17, pending the operator):_
the hub itself serves the page, from the hub's own sessions and
configuration, so that no laptop or manager host has to be up for it. The hub
runs no source checkout: its plugin host and the monitor come from the Agent
Harbor package. The campaign map it uses is the one published to the hub, not
a file on m4.

Design: [Deployment: a packaged server runs plugins](#deployment-a-packaged-server-runs-plugins).

## Status and Stability

- **Feature-gated.** The framework is enabled by an experimental
  [config-core](../crates/config-core) flag (`experimental.plugins`), off by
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

- The **Plugin Protocol** at `1.6` (`PROTOCOL_MAJOR`/`PROTOCOL_MINOR`), including
  the shared JSON Schema and the golden packet set. Minor 1 is the `slot/upsert`
  method and the manifest's slot `location` ([Extension Points](#extension-points));
  minor 2 is the 2026-11-11 additions: the panel placement hint
  [`span`](#panel-placement-hint-span), plugin options and `plugin/options`
  ([Plugin Protocol](#plugin-protocol)); minor 3 is the 2026-11-22
  [`sessions.read`](#sessions-read) capability's `sessions/query` /
  `sessions/result` pair; minor 4 is the 2026-11-23
  [per-viewer slot content](#per-viewer-slot-content): `session` and `view` on
  `contribution/open` and `viewer` on `contribution/close`; minor 5 is the
  2026-11-25 intents layer ([Intents](Intents.md)): `intent/run` /
  `intent/result` and the `intent` slot action; minor 6 is the 2026-11-22
  [core providers](#core-providers): `service/invoke` from the host to the
  core with `plugin` and `provider`, and `service/result` with `plugin` and
  `code`.
  Each earlier minor's baseline and schema are recorded beside the current one
  (`fixtures/v1-baseline/contract-v1.<minor>.json` and
  `plugin-protocol-1.<minor>.schema.json`, each schema pinned by the SHA-256 its
  baseline carried), and the conformance kit checks with its own compatibility
  checker that each recorded minor is additive over the ones before it and the
  current contract over all of them. The schema requires no field of a slot contribution: `1.0` left
  `contributes` free-form, so a `1.0` manifest's slots, which carried no
  `location`, stay valid; a slot without one targets no location.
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
  Code skill or an agent plugin) that Agent Harbor delivers to the relevant
  agent when a session starts with the extension enabled;
- supporting assets (icons, docs, default config).

Installing an extension installs each part into the right place: plugins into the
Plugin Host, agent skills/plugins into the installed store, from which the agent
adapter layer ([`ah-agents`](../crates/ah-agents)) delivers them to each session
that enables the extension. So one marketplace entry — say a
`repo-stats` extension — can ship both the repo-stats UI plugin _and_ a companion
agent skill that teaches a coding agent to query those stats. This spec covers
the plugin part; the extension manifest that lists an extension's parts is the unified
`extension.toml` superset defined in [Extensions](Extensions.md), which references a UI
plugin via a `[[ui_plugins]]` entry (`path = "<dir with ah-plugin.json>"`)
alongside its `[[skills]]` / `[[mcp_servers]]` / `[[credentials]]`. The
standalone `ah-extra.json` envelope is retired into that superset, so a plugin
and its agent pieces install and enable under **one** path: the server fetches
the signed extension, verifies it, records its install and the approved grants
in the installing organization's owner grants record, and stages each
`[[ui_plugins]]` directory into the Plugin Host under its `ah-plugin.json` id
(`POST /api/v1/extensions/install`, [REST API](REST-Service/API.md) §
Extensions; [Extensions](Extensions.md) § Capability-bearing parts and grants). Whether the extension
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
  [`js-libs/sse-client`](../js-libs/sse-client) + `ah-rest-server` WebSocket
  fan-out; a single connection multiplexes all panels, demuxed by contribution
  id. TUI frames feed the existing `ah-tui` ratatui render loop.
- **Supervision.** The host starts under core supervision, restarts crashed
  plugin workers with backoff, and reports plugin health.

The diagram shows the topology deployed through X9 (one JavaScript host
process multiplexing plugins over `worker_threads`). Milestone X10 replaces it
with the process-per-plugin Rust host below; until the daemon migration (X10
slice 2) lands, the JavaScript host remains the deployed path.

## Rust Plugin Host (`ah-plugin-host`)

`crates/ah-plugin-host` is the reusable plugin-process supervisor every
long-running owner embeds: the unified daemon for UI/service plugins and each
foreground Active Proxy for its session's correction plugins (see
[Active-Proxy.md](Active-Proxy.md#management-plane-and-response-data-plane)).
It is a **library**, never a separately deployed service, and it owns no REST
server, Marketplace, Inbox, database or provider payload types. Two owners
share the crate, never a child process, stdio stream, queue, health sink or
crash circuit.

### Public API

| Item                                                            | Role                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| --------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `HostPlan` / `HostPlanBuilder` / `ChildSpec`                    | Immutable, BLAKE3-pinned plan from the owner's management plane: owner instance, and per `(plugin, isolation scope)` the package identity, package-relative executable + digest, arguments, constructed environment, protocol range, granted capabilities and limit requests. `HostPlan::digest()` pins the whole content; `ChildPlan::revision()` pins one child (it is the restart-policy revision in health generations). The environment is the only channel for owner configuration or credentials: `Debug` output of every type that carries it (`ChildSpec`, `HostPlanBuilder`, `ChildPlan`, `HostPlan`) shows its keys, never its values. Arguments must not carry secrets. |
| `PluginHostPolicy` / `PluginHostPolicyConfig`                   | The trusted `[plugin-host]` policy (below) and the tighten-only merge with manifest requests.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `HostOptions` / `LinuxCgroupUse` / `ReaperExecutable`           | Owner-local launch options outside the pinned plan: whether a Linux owner contains children in cgroups (`WhenWritable`, the default, or `Never`), and which executable serves as each generation's reaper on Linux / macOS (`CurrentExe`, the default, or a `Path`; see below).                                                                                                                                                                                                                                                                                                                                                                                                     |
| `reaper::main_if_requested`                                     | The hook every Linux / macOS owner executable calls first thing in `main`, so that it can serve as its own per-generation reaper (see "Process-tree cleanup and resources").                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| `RuntimeAdapter`                                                | Provider-neutral seam: `supported_protocols`, `handshake`, `accept_handshake`, optional `cancel_notification` and `shutdown_request`. Typed payloads stay in the adapter's crate (`UiRuntime`, `ActiveProxyRuntime`).                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| `PluginHealthSink`                                              | Injected health contract (below).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `PluginHost<R>`                                                 | `start` / `start_with_options` (prewarm every child), `request` (deadline + cancellation), `notify`, `take_inbound` / `respond` (child notifications and requests), `status` / `watch_status` / `wait_ready` (`ChildStatus`: phase `Starting`, `Ready`, `Terminating`, `Backoff`, `Open`, `Halted` or `Stopped`; generation; the generation's `TreeContainment`; circuit; negotiated protocol and concurrency), `queue_depth`, `queued` (requests waiting unwritten and their bytes), `stderr_tail`, `reset_circuit`, `stop_child` / `start_child`, `shutdown` (graceful), `cancel` (immediate). Dropping the host kills every process tree.                                        |
| `CrashLoopTracker`, `PendingTable`, `LineFramer`, `decode_line` | The pure state machines behind supervision and correlation, public for adapters and tests.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |

### Plan validation

`HostPlanBuilder::build` rejects, before any child starts: a duplicate
`(plugin, isolation scope)`; one plugin id planned from two packages or
executables; an executable path that is empty, absolute, rooted,
drive-prefixed, UNC, verbatim (`\\?\`) or device-namespace (`\\.\`), or
contains `.`/`..`, or whose canonical path (after symlinks/junctions) leaves
the package root; a missing or non-file executable; a digest that does not
match the file; a protocol range that does not intersect the runtime's;
malformed arguments, environment entries or capabilities; and limit requests
that widen, exceed the hard bounds of, or make impossible the trusted policy.
Containment is checked on canonical paths, which Windows reports in on-disk
case, so a package root or executable spelled in another case (or reached
through a differently spelled junction) is the same package. Building hashes
and canonicalizes, so it is blocking I/O for the caller.

The executable is re-verified at **every** spawn and executed in place, from
its real package — never relocated, so a plugin finds its own files next to
its executable (`$(dirname "$0")`, `require('./x')`, `__dirname`,
`/proc/self/exe`) and nothing is left behind when an owner dies:

- **Windows:** the file is opened with `FILE_SHARE_READ` only, hashed through
  that handle, and kept open until `CreateProcess` has mapped the image —
  while it is open nobody can write, delete, rename or replace the file or
  rename a directory above it. The bytes that run are exactly the bytes that
  were verified.
- **Linux and macOS:** the file is opened once and hashed through that
  descriptor; its identity (device, inode, size, modification and
  status-change times) must be unchanged after hashing and again immediately
  before `execve`, or the launch fails as `ExecutableChanged` (a persistent
  `integrity-failure`, nothing executed). On Linux a native image is executed
  _through the verified descriptor_ (`execveat(…, AT_EMPTY_PATH)`), so a path
  swapped after verification cannot substitute other bytes, and the kernel
  still reports the real path as `/proc/self/exe`. A `#!` script — and, on
  macOS, which has no `execveat`, every image — is executed by its real path
  after checking that the path still names the verified file. Residual windows
  (accepted, because no sound unprivileged alternative exists **without
  relocating the program**): a same-size in-place rewrite of the verified file
  within the file system's timestamp granularity, between the final check and
  the kernel's read of the image; for scripts and macOS images, a path swap in
  the microseconds between that check and `execve`; and for scripts, the
  interpreter re-opening the script by path after `execve`. Sealing the
  verified bytes in a `memfd` (`F_SEAL_WRITE` and friends) and executing that
  with `execveat` _would_ be sound for native images, but it moves
  `/proc/self/exe` to the anonymous `memfd` — the relocation this design
  refuses; handing an interpreter the verified descriptor makes it see
  `/dev/fd/N` and breaks every script-relative lookup; and copying the program
  relocates it. The plan pins the entry executable only: the files an
  interpreted plugin loads beside it are not digest-pinned at all, so for such
  plugins the digest proves the entry point, not the package (pinning whole
  package trees is a plan extension, not part of X10 slice 1).

Drift after planning halts the child with a persistent `integrity-failure`
condition and executes nothing.
`ChildPlan::verify_executable` remains as an advisory by-path check for owners.
`PluginHost::start` refuses a plan built for another runtime's protocol range.

### Trusted `[plugin-host]` policy

The policy is trusted owner-local or administrator configuration — never
repository content or a plugin manifest. The table denies unknown keys; every
key is optional and takes the default below. A manifest may request any
requestable key, but only to make it **stricter** (smaller for ceilings,
budgets and deadlines; larger for delays, windows and the recovery interval);
a widening, non-requestable or out-of-bounds request rejects the plan. The
combination must be satisfiable: `restart-max-delay-ms ≥
restart-initial-delay-ms` and `max-in-flight ≤ queue-capacity`.

| Key                                                                 | Default | Hard floor | Hard ceiling | Stricter | Requestable |
| ------------------------------------------------------------------- | ------- | ---------- | ------------ | -------- | ----------- |
| `restart-initial-delay-ms`                                          | 250     | 10         | 60 000       | higher   | yes         |
| `restart-max-delay-ms` (also the open-circuit cool-down)            | 30 000  | 10         | 3 600 000    | higher   | yes         |
| `restart-jitter-percent` (downward jitter of each delay)            | 20      | 0          | 100          | —        | no          |
| `crash-window-ms`                                                   | 60 000  | 100        | 86 400 000   | higher   | yes         |
| `max-crashes` (in the window → persistent)                          | 5       | 1          | 1 000        | lower    | yes         |
| `restart-budget` (per crash episode → halt)                         | 20      | 0          | 10 000       | lower    | yes         |
| `stable-recovery-ms`                                                | 60 000  | 10         | 86 400 000   | higher   | yes         |
| `handshake-timeout-ms`                                              | 10 000  | 10         | 300 000      | lower    | yes         |
| `request-deadline-ms` (default and maximum)                         | 30 000  | 1          | 3 600 000    | lower    | yes         |
| `shutdown-grace-ms`                                                 | 2 000   | 0          | 60 000       | lower    | yes         |
| `deadline-misses-before-kill`                                       | 3       | 1          | 1 000        | lower    | yes         |
| `abandon-grace-ms` (an abandoned request's answer is due within it) | 5 000   | 10         | 300 000      | lower    | yes         |
| `stderr-max-bytes` (retained tail)                                  | 65 536  | 0          | 16 MiB       | lower    | yes         |
| `max-line-bytes` (both directions)                                  | 1 MiB   | 1 024      | 64 MiB       | lower    | yes         |
| `max-json-depth`                                                    | 64      | 2          | 128          | lower    | yes         |
| `queue-capacity` (queued + in flight)                               | 64      | 1          | 65 536       | lower    | yes         |
| `max-in-flight`                                                     | 8       | 1          | 4 096        | lower    | yes         |
| `inbound-queue-capacity`                                            | 1 024   | 1          | 65 536       | lower    | yes         |
| `memory-max-bytes`                                                  | 1 GiB   | 16 MiB     | 64 GiB       | lower    | yes         |

```toml
[plugin-host]
restart-initial-delay-ms = 250
max-crashes = 5
queue-capacity = 64
memory-max-bytes = 536870912
```

The schema is `PluginHostPolicyConfig`, declared once (with the `Knob` table
above) in `ah_config_types::plugin_host` and re-exported by `ah_plugin_host`;
it is the `plugin-host` table of the layered configuration's `SchemaRoot`, so
`specs/config.schema.expected.json` states every key with its default and hard
floor/ceiling (`minimum` / `maximum`), and it is documented in
[Configuration.md → `[plugin-host]` Section](Configuration.md#plugin-host-section).
`ah_plugin_host::config::effective_policy(&config_core::Resolved)` yields an
owner's effective `PluginHostPolicy` from the configuration it loaded:

- **Trusted scopes only**, by the policy floor's single scope-trust mapping
  (`config_core::Scope::trust_tier`, see
  [Configuration.md → Security-critical keys and the monotonic policy floor](Configuration.md#security-critical-keys-and-the-monotonic-policy-floor)):
  the system and user files, the database layers, `--config` and flags are
  accepted; a repository's `.agents/config.toml` / `.agents/config.user.toml`
  setting any key is refused (`plugin_host_untrusted_scope`), even to a
  stricter value — a manifest tightens through `tighten`, never through
  configuration. A repository value that a trusted pin masked never reaches the
  resolved configuration and is not refused. Nor can a repository _pin_ the
  table away from the trusted scopes above it (`enforced = ["plugin-host"]`
  with no key set): the configuration engine applies an untrusted layer's pin
  only to keys that layer sets, and setting one is refused
  ([Configuration.md → Non-overridable pins](Configuration.md#non-overridable-pins-generalized)).
- **Invalid values are refused, never dropped silently.** A file layer whose
  `[plugin-host]` content fails the schema (unknown key, non-integer, out of
  bounds) is not loaded by the engine, and the policy is then refused
  (`plugin_host_layer_rejected`) rather than computed from defaults; values
  from layers the engine does not validate (database layers, flags) are
  checked key by key and against the bounds and the cross-key rules
  (`plugin_host_unknown_key`, `plugin_host_not_an_integer`,
  `plugin_host_not_a_table`, `plugin_host_invalid_policy`).
- No `[plugin-host]` anywhere yields `PluginHostPolicy::default()`.

`PluginHostPolicy::from_toml_document` still reads the table of a single
document. The daemon and the foreground proxy consume `effective_policy` in
X10 slice 2b and Active Proxy M3.

### Wire contract

JSON-RPC 2.0-style messages, one compact JSON object per line
([NDJSON](https://github.com/ndjson/ndjson-spec)), over the child's
stdin/stdout. The host writes requests
`{"jsonrpc":"2.0","id":"<generation>:<sequence>","method":…,"params":…}` and
notifications (no `id`). The child writes responses (`id` plus exactly one of
`result`/`error`, no other members), notifications (unknown top-level members
are preserved for the adapter) and its own requests (`id` plus `method`).
`params` is an object or array when present; `jsonrpc`, when present, is
`"2.0"`. Stdout is protocol-only: a line that is not valid UTF-8, nests deeper
than `max-json-depth`, exceeds `max-line-bytes`, is not a JSON object, is a
malformed envelope, or answers an id that this generation never issued, already
answered, or issued in an earlier generation ends the generation with a typed,
payload-free violation. The first request of every generation is the adapter's
handshake; the negotiated protocol must lie in the plan's range and the child's
declared concurrency may only narrow `max-in-flight`.

As JSON-RPC 2.0 requires, a child answers **every** request it receives —
including one the adapter's cancel notification told it to abandon (an error
answer, such as `-32800` "request cancelled", is fine) — and it must do so
within `abandon-grace-ms` of the cancel. A protocol whose servers drop
cancelled requests unanswered (as MCP's `notifications/cancelled` permits)
costs such a child a restart per unanswered cancel; it cannot wedge it. A child
should exit when its stdin reaches EOF; the host never relies on that — it
always kills the tree.

### Isolation, deadlines and backpressure

One OS process per `(plugin, isolation scope)`. Each child slot has its own
supervisor, request queue (`queue-capacity` permits; a full queue fails fast),
in-flight semaphore, writer (sole owner of stdin), reader (sole owner of
stdout), always-drained stderr with a bounded tail, inbound channel, restart
tracker and process tree. Ids embed the generation and each generation
correlates only its own ids, so a stale generation can never satisfy a current
request. An owner that subscribes to inbound messages but stops draining trips
only that child (`inbound-overflow`); unsubscribed messages are discarded and
counted.

A request's deadline covers queueing and restarts; a request still queued when
its child stops or its circuit opens fails at once. A request its owner
abandons — deadline, cancellation token, or a dropped request future — is
handled as follows:

- **Never written:** it never will be, and it holds nothing: it leaves the
  queue at once, with its queue slot and its encoded payload. A child's queue
  therefore never retains more than `queue-capacity` requests (each at most
  `max-line-bytes`), however many requests its owner abandons.
- **Written:** it becomes an _orphan_ of its generation. Its pending entry stays
  under its own id with the reply detached, so a late answer is matched to that
  id and discarded (never completing another request, and never a protocol
  violation); the adapter's cancel notification is sent; and the orphan **keeps
  its in-flight slot until the child answers it**, so the child never has more
  requests outstanding than the concurrency it declared. Owners therefore never
  exceed a child's concurrency, at the price that an orphan delays requests
  queued behind it by at most `abandon-grace-ms`.
- **Grace:** a child still sitting on an orphan when `abandon-grace-ms` ends is
  killed (`abandoned-unanswered`), so an orphan — in particular the only slot
  of a concurrency-1 child — is held for at most the request's deadline plus
  the grace.

**Deadline misses** are charged to the child when a written request expires
unanswered, and when a _queued_ request expires because of the child: while
the writer is blocked on the child's full stdin (the child stopped reading),
or while every in-flight slot is held by an orphan (the child sits on requests
it already failed to answer). Owner cancellation is never a miss, and nothing
is charged once the generation is ending (stopped, faulted or exited: its
counters die with it). `deadline-misses-before-kill` consecutive misses kill
the child
(`unresponsive`); an on-time answer resets the count. Either kill is an
ordinary crash: backoff, crash window, circuit, health transitions and a new
generation. A hung or wedged channel therefore always reaches its kill — and,
through `max-crashes`, its open circuit, after which requests fail fast instead
of paying the deadline again. An owner that wants a single deadline breach to
open the circuit (Active Proxy: "a deadline breach … opens the offending
plugin's circuit breaker, preventing repeated timeout payment") sets
`deadline-misses-before-kill = 1` and `max-crashes = 1`.

Intended semantics for Active Proxy M3: a queued request that expires behind a
child that is slow but answers every written request within its deadline is
**not** a miss — the child is not at fault; the owner's deadline was shorter
than the work queued ahead of it. Such expiries never kill the child, so they
never open its circuit, and they cost the caller only its own deadline. An
owner that needs them to count must give requests deadlines covering the queue
(or lower `queue-capacity` so excess requests fail fast with `QueueFull`).

Locks are taken in one order (a request's cell before its generation's
pending table; the slot state before the status `watch`), no `watch` read
guard is held across another acquisition or `.await`, and the health sink is
never called with a lock held.

### Restarts, circuits and health

Every unexpected end of a generation is a crash. Restarts use
`initial · 2^attempt` capped at `restart-max-delay-ms`, reduced by up to
`restart-jitter-percent` (never above the cap). `max-crashes` within
`crash-window-ms` opens the circuit (requests fail fast) and starts a
half-open probe after the cool-down; exhausting `restart-budget` in one
episode halts the child until `reset_circuit`. Only a child that stays ready
for `stable-recovery-ms` ends the episode and clears the condition. The phase
is `Terminating` while a generation's tree is torn down. `start_child` succeeds
only once a stopped child's previous supervisor has finished all of its
cleanup (`Stopped` is published last), and a new supervisor never overlaps an
old one.

A launch that fails for a passing reason is an ordinary crash (`spawn-failed`):
running out of file descriptors (`EMFILE`, `ENFILE`), memory (`ENOMEM`) or
processes (`EAGAIN`), an interrupted call, a reaper killed before it answered
or exited with status 127 before it answered, a `/proc/self/status` that cannot
be read, a Windows sharing violation on the
executable — anywhere in staging, the `/proc` check, cgroup creation, the
reaper's spawn and handshake — so the child restarts with backoff once the
resource is back, without an operator. Only causes that retrying cannot change
halt a child at once: a drifted or missing executable (`integrity-failure`), a
foreign `/proc`, a missing reaper hook, or a reaper executable that cannot be
executed or does not answer the reaper hello (`containment-unavailable`).
Status 127 is the dynamic loader's when it cannot load a program — a passing
shortage of memory as often as a persistent fault such as a missing shared
library — and the status cannot tell the two apart, so it is retried: a
persistent loader fault halts the child only once its restart budget is spent,
with the restart-budget halt rather than `containment-unavailable`.

The injected `PluginHealthSink` receives `Telemetry` (spawned, ready, exited
with a typed fault and exit status, restart scheduled, halted, deadline missed,
circuit reset, stopped, retirement unconfirmed, kill unconfirmed) and
`HealthTransition`s: exactly one `crash-loop`
(reason `crash-threshold`, `restart-budget-exhausted`, `integrity-failure` or
`containment-unavailable` — the last two halt the child before anything runs)
per crash episode, `recovered` after the stable interval, and `retired` when the
owner intentionally stops a child while a condition is asserted. Events carry
the owner, child key, package identity, executable digest and a generation
(plan revision, crash episode, process generation) — never payloads, remote
error messages, environment values or stderr bytes; stderr appears only as byte
counters, and its bounded tail is available on demand through `stderr_tail`.
`HealthSubject::correlation_key()` is the stable key Notification Routing A.9
uses for the level-triggered `PluginCrashLoop` row.

### Process-tree cleanup and resources

Every child gets a constructed environment (nothing inherited), the package
root as its working directory and a tree container, reported per generation
as `ChildStatus::containment`:

- **Windows (`WindowsJob`):** the workspace's `ah-proc-contain` launcher starts
  the child suspended inside a private, anonymous, kill-on-close Job Object
  that does not permit breakaway (with `memory-max-bytes` as the Job's
  committed-memory limit) before it runs; termination addresses the Job, and
  owner death closes the Job and kills the tree. Root exit is observed on the
  system thread pool (`RegisterWaitForSingleObject`), not a parked thread.
- **Linux and macOS:** every generation has its own **reaper**: a small,
  separate program that is the child's parent (the child leads its own process
  group), the owner-death watchdog, and the **only** process that signals the
  tree. Every signal goes through a guard anchored at the reaper that refuses
  PID 1 and below (so `kill(-1)` / `kill(0)` are unreachable), the reaper
  itself, its parent and every ancestor recorded when it started (the owner and
  the owner's ancestors), any process not proven — at signalling time, by
  re-reading parent links, each no younger than its child, up to the
  still-identical reaper — to descend from the reaper, and any process whose
  start time changed; on Linux the target is pinned with a `pidfd` before the
  checks and signalled through it. A process-group signal is allowed only for
  the group of the reaper's own unreaped child (the root), so its PGID cannot
  have been recycled. The owner never signals a process of the tree.
  Termination stops (`SIGSTOP`) every descendant of the reaper pass by pass, so
  nothing forks past the walk, then kills them, every member recorded before a
  graceful shutdown request (a root that exits on request orphans them), and
  the root's group. The reaper then tries, for at most 2 s, to **prove** the
  tree dead — the root, every process the walk signalled and every remembered
  member have exited, a complete walk finds no live descendant (anything it
  finds is killed again), and a cgroup, if any, holds no live process — and
  answers the kill as confirmed only then; otherwise it answers "unconfirmed"
  and keeps trying when the generation is retired. The walk's buffers start at
  32 768 processes and grow with fallible allocation (the reaper is a fresh,
  single-threaded program, so allocating there is safe); a listing it cannot
  complete — a buffer that cannot grow, a process whose state cannot be read, or
  a `/proc` mounted `hidepid` (a hardened host's `hidepid=2`, a systemd
  `ProtectProc=invisible`), which hides from the owner even processes it may
  still signal (a set-user-ID helper, a non-dumpable `ssh-agent`-style process)
  — is partial, and a partial walk proves nothing, so on a host with more
  processes than the reaper's memory allows, or behind a restricted `/proc`, a
  kill is never confirmed and a retirement is reported clean only by the
  subreaper's "no child left" proof (below), never through the `/proc` view,
  rather than silently skipping members.
  When an owner's `PluginHost` drop returns, its trees are dead — or a tree
  the reaper could not prove dead was reported (`kill-unconfirmed` telemetry
  and a `warn` trace). Then, by containment:
  - **Linux with a writable cgroup v2 (`LinuxCgroup`):** the root also joins
    a fresh cgroup below the owner's own cgroup before it executes, so every
    descendant stays in it; termination also writes `cgroup.kill` (kernels
    5.14+; the walk alone on older kernels) — only for a plugin cgroup directly
    below the reaper's own, never the owner's cgroup or an ancestor — so even a
    member that does not descend from the plugin dies, and retirement removes
    the emptied cgroup. A join refused for good (no delegation) falls back
    for that owner; a cgroup that cannot be created or joined for a passing
    reason (no descriptor or memory left) fails that launch transiently
    instead of weakening its containment. `LinuxCgroupUse::Never` opts out.
  - **Linux without one (`LinuxSubreaper`):** the reaper is a child subreaper
    (`PR_SET_CHILD_SUBREAPER`, unprivileged since Linux 3.4), so a descendant
    that loses its parent — a double fork, a `setsid()` escapee, a root that
    exited first — is reparented to the reaper instead of `init`. The reaper
    kills such escapees **directly as its own children**, through a `pidfd`
    pinned after the kernel confirms the target is the caller's own live child
    (`/proc/self/task/*/children`, or a bounded PID-space sweep via
    `waitid(P_PID, …, WNOWAIT)` where that file is absent), so even an escapee
    that a `hidepid` `/proc` hides from the walk is still found and killed; its
    descendants become the reaper's children as they reparent in turn. Having
    **no child left** is what proves the tree dead here, independent of the
    `/proc` view, which is why a retirement can be reported clean behind a
    restricted `/proc` even though the walk's listing cannot be. Still out of
    reach (never reported dead — the kill stays unconfirmed): a hidden process
    whose parent is still alive and so has not been orphaned to the reaper.
    This is the common case of a foreground owner started from a login shell,
    whose cgroup (`session-N.scope`) is root-owned.
  - **macOS (`ProcessGroupAndDescendants`):** there is no subreaper. The walk
    reads every process's parent, start time and state — another user's too,
    such as a set-user-ID helper or a command run through `sudo`:
    `proc_pidinfo(PROC_PIDTBSDINFO)` serves only the caller's own effective
    uid, so a process it refuses is read through `sysctl(KERN_PROC_PID)`,
    which XNU serves for every user (what `ps` relies on) from the same
    `p_start` / `p_ppid` / `p_stat` fields, so the (PID, start time) identity
    is the same either way. Such a process is a visible tree member: it is
    signalled, remembered, and must have exited before a kill is confirmed,
    so one this user may not signal (a `sudo` command) keeps the kill
    unconfirmed and the retirement unclean. A process the kernel refuses to
    describe even through `sysctl` (a sandbox or other MAC policy) makes the
    listing partial, as on Linux: without a subreaper, a hidden member that
    the kill orphans is reparented to `launchd`, where nothing below the
    reaper could vouch for it. **Not covered:** a descendant that both left
    the process group and lost every parent between it and the root before
    the tree was killed (a double fork, or a root that exited by itself
    first). It is reparented to `launchd` and can no longer be attributed to
    the child; macOS offers no unprivileged kernel mechanism to contain it.

**The reaper is a separate program, not a fork of the owner.** A fork that
never executes keeps a copy-on-write image of the owner: every page the owner
writes later is duplicated into it, so a daemon would pay up to its own
resident size once per live plugin generation, and the reaper would share the
owner's out-of-memory score. The owner therefore starts each reaper with
`posix_spawn` (no Rust code runs between the fork and the `exec`), handing it a
fixed descriptor layout; the reaper answers with a hello (protocol version and
magic), receives the launch plan over its control socket and forks the root.
The launch plan's wire version **is** that hello protocol version (not a
number of its own) and the reserved `argv[1]` carries it too, so any
wire-format change must bump the protocol: an incompatible reaper is always
caught at the hello as another protocol version (persistent) and can never be
misread as a transient malformed plan. The plan carries the whole child
environment; its `Debug` redacts the values (keys only), as every public plan
type does.
Its memory is its own and independent of the owner's size — what loading its
executable costs: a few hundred KiB for a small program such as the crate's
test fixture, about 14.5 MiB private for a debug `ah` (almost all of it the
pages the dynamic loader writes relocations into, measured below) — which
also gives it the lowest `oom_score` of owner, reaper and plugin (an
unprivileged process cannot lower its `oom_score_adj` below the inherited
value, so that is the lever there is; the plugin's own score is left alone).
The program is, by default, **the owner's own executable**
(`ReaperExecutable::CurrentExe`; `/proc/self/exe` on Linux, so a replaced or
deleted binary still runs the owner's very image), so the `ah` binary needs no
second shipped artifact, installer entry or Nix output. **Contract:** every
executable that embeds a `PluginHost` on Linux or macOS calls
`ah_plugin_host::reaper::main_if_requested()` first thing in `main`, before it
starts threads, parses arguments or builds a runtime; a process started with
the reserved `argv[1]` (`--ah-plugin-host-reaper-v1`) then serves as a reaper
and never returns. A missing hook fails loudly at launch: an owner that never
called it, a reaper executable that does not answer the hello (no hook,
another protocol version) or cannot be executed, halts the child at once with
the persistent `containment-unavailable` condition (nothing runs). An owner
that cannot install the hook itself (a test harness, whose `main` is
`libtest`'s) names another executable that has it with
`ReaperExecutable::Path`; it is trusted like the owner itself. On Windows
there is no reaper and the hook does nothing.

**`ah` installs the hook.** The `ah` binary — the unified daemon and every
foreground Active Proxy — calls `main_if_requested()` as the first statement
of its `main` (`crates/ah-cli/src/main.rs`), before the entrypoint thread, the
Tokio runtime, logging and its panic hook, so an `ah`-embedded `PluginHost`
can keep the default `CurrentExe`. An ordinary invocation passes straight
through (the hook only records itself); `ah` started with the reserved
argument by anything but an owner (no control socket and event pipe at the
reserved descriptors) does nothing and exits with status 125 instead of
reaching argument parsing; on Windows the reserved argument is refused as an
unknown argument. `crates/ah-cli/tests/plugin_host_reaper_hook.rs` proves all
three against the built binary and, on Linux, runs a real `PluginHost` whose
reaper is the built `ah` (the child becomes ready, its parent is an `ah`
reaper with the reserved argument, and that reaper's own memory does not grow
while the owner rewrites a 256 MiB heap). Measured on Linux with a debug `ah`
(474 MiB executable, WSL2 kernel 6.18): the `ah` reaper's own (anonymous)
memory is about 14.5 MiB (14 840 KiB; 13 928 KiB of it the executable's
relocated read-only-after-relocation pages), with 53 MiB resident (mostly
clean pages of the shared executable), unchanged after the owner rewrote its
heap; the fixture reaper holds about 0.5 MiB. (Right after `ah` is linked its
not-yet-written-back page-cache pages also count as the reaper's dirty pages,
about 32 MiB more `Private_Dirty`; they are file pages, not reaper memory.) Each live plugin generation of
an `ah` owner therefore costs one such reaper on Linux / macOS. The release
footprint is not measured.

**macOS runs the owner's executable by path.** It has no name for a running
image (Linux uses `/proc/self/exe`), so an upgrade that replaces or removes
the binary under a long-running owner changes what `CurrentExe` runs. The hook
records the identity of the file at start-up, and a launch whose reaper fails
while the path no longer names that file reports the upgrade: a path that
cannot be executed (removed, or still being written) fails the launch
transiently, naming the upgrade, and is retried; a replacement that does not
answer as this owner's reaper (another reaper protocol version) halts the
child with `containment-unavailable` and a diagnostic to restart the owner (or
restore the executable and reset the circuit); a replacement that still
answers is simply used.

**`/proc` must be the owner's own (Linux).** `pidfd_open` and `kill` name
processes in the caller's PID namespace, while every proof of descent reads
`/proc/<pid>`, which names processes in the namespace of whoever mounted
`/proc`. Under `unshare --pid` without `--mount-proc`, or `bwrap
--unshare-pid` with the host's `/proc`, the process checked would not be the
process signalled. So the owner (before launching), the reaper (before
forking the root) and every guard (before arming) require `/proc/self/status`
to list exactly one namespace PID (`NSpid`), equal to `getpid()`, and
`/proc/self` to name it; otherwise the launch fails with the persistent
`containment-unavailable` condition and nothing is executed or signalled. There
is no fallback mode: such an owner runs no plugin until it is given its own
`/proc`. A `/proc/self/status` that exists but cannot be read (no descriptor or
memory left) decides nothing: that launch is a transient spawn failure,
retried, never taken for a foreign `/proc`.

On every unix the reaper observes the root's exit without reaping it, and
reaps it only after the tree was killed, so its PID/PGID cannot be recycled
while the tree is still addressed. Owner death on unix (`SIGKILL` runs no
destructors) is covered by the same reaper: it holds one end of a socket whose
other end only the owner holds, plus the owner's ends of the child's stdio (so
the child cannot notice the owner's death and exit before the reaper acts). It
blocks every signal and leaves the owner's session. End-of-file on the socket —
the owner retiring the generation, or dying — makes it kill the tree, reap every
process of it, remove the cgroup, report and exit. It is not in the data path:
the child's stdio connects child and owner directly.

**Reaper death** (the OOM killer, a crash, an administrator, or a same-user
process killing it) is noticed by the owner at once — end-of-file on the
reaper's event pipe, which only the reaper holds — and failed over as far as
the OS allows:

| Containment      | When the reaper dies                                                                                                                                                                                                                                                      |
| ---------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `LinuxCgroup`    | The root dies with it (`PR_SET_PDEATHSIG(SIGKILL)`, set before it executes, unless it lost it — see below); the owner writes `cgroup.kill` (5.14+), which kills every member, the root included, and removes the emptied cgroup: the whole tree dies.                     |
| `LinuxSubreaper` | The root dies with it (`PR_SET_PDEATHSIG`) unless it lost its parent-death signal (below). **Not covered:** the root's descendants, reparented to `init` (or the nearest other subreaper) where nothing can prove them part of the tree; and a root that lost the signal. |
| macOS            | **Not covered:** macOS has neither a parent-death signal nor cgroups; nothing is signalled.                                                                                                                                                                               |
| `WindowsJob`     | No reaper (the kill-on-close Job holds the tree).                                                                                                                                                                                                                         |

**The root's parent-death signal is not guaranteed.** The kernel clears it
when the root executes a set-user-ID, set-group-ID or file-capability image
(its credentials change), and the root may clear it itself with
`prctl(PR_SET_PDEATHSIG, 0)`. No interface outside the root shows it (it is in
no `/proc` file), so the reaper cannot detect a root that lost it; such a root
survives its reaper's death unless a cgroup covers it.

In every uncovered case the owner still ends the generation as a crash and
closes the child's stdio, so a well-behaved plugin exits at end-of-file. If
the owner and the reaper die together, only the root's parent-death signal
(Linux) remains. Kernels before 5.14 have no `cgroup.kill`: there a dead
reaper's cgroup members other than the root are not killed either.

Linux `memory-max-bytes` is `RLIMIT_DATA` per process; macOS has no enforced
memory limit (`memory_enforcement()` reports `NotEnforced`). Trees are killed —
always before the child's stdio is closed — on graceful shutdown (after the
adapter's shutdown request and `shutdown-grace-ms`), owner cancellation, owner
drop, owner death, failed handshakes, crashes, protocol violations, hang and
grace kills, and `stop_child`. The kill waits for its answer — on unix the
reaper's (at most its 2 s proof bound, or the 5 s command timeout if it is
stuck), on Windows the Job's termination (waited for, up to 5 s, because
`TerminateJobObject` completes asynchronously) — so the host runs it on Tokio's
blocking pool; only an owner's `Drop`, which cannot await, kills synchronously
on the dropping thread. Teardown then confirms retirement before the phase
leaves `Terminating`: on unix the reaper kills and reaps until it has no child
left — with a child subreaper (Linux) that proves every descendant dead; on
macOS a complete walk must also find none alive — and, with a cgroup, confirms
the cgroup empty and removed (after a reaper's death, the owner's failover
confirms it for a cgroup and cannot otherwise); on Windows the Job is empty.
If that does not happen within 10 s the host reports the retirement as
unconfirmed — a `warn` trace event and `retirement-unconfirmed` telemetry —
instead of waiting forever.

**CI coverage, honestly.** The foreign-`/proc` and `hidepid` containment tests
run in the `sandbox-isolation` job (an ephemeral guest whose prerequisites
verify unprivileged user, PID and mount namespaces); they fail rather than
skip. They include the hidden-member end-to-end, which a single-uid user
namespace can build: `hidepid` hides whatever the viewer may not `ptrace`, and
the kernel refuses that for a non-dumpable process even to a viewer of its own
uid without `CAP_SYS_PTRACE`. The test remounts its namespace's `/proc`
`hidepid=ptraceable` (the mode without a `gid=` exemption), drops every
capability (bounding set included, so the reaper it starts holds none), and
has the real reaper kill a tree whose `setsid()` escapee made itself
non-dumpable: the escapee must die — only the reaper's children path can reach
it — the kill must be answered "unconfirmed", and the retirement reported
clean only by the "no child left" proof. One gap remains: the `LinuxCgroup`
containment's `cgroup.kill` / `cgroup.events` paths need a writable
**delegated** cgroup; the namespace run is not pinned to one, so those
assertions degrade to a log line without one and CI does not guarantee
`LinuxCgroup` coverage (exercised in the campaign's WSL2 runs with both
containments; see the milestone). macOS is compiled and clippy-checked, and
its platform-neutral decisions (a hidden process makes a listing partial; the
`sysctl` fallback; the `kinfo_proc` layout) are unit-tested on every unix
host, but the suite has not yet run on macOS: the cross-user read through
`sysctl(KERN_PROC_PID)` rests on XNU's sources, not on an observed run.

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
  [`activity_feed_sanitization`](../crates/ah-tui/tests/activity_feed_sanitization.rs)
  discipline to plugin content. A plugin _may_ supply a size-limited per-item
  frame, but never controls where the item sorts.
- **`slot`** is a tiny box in a host-managed inline location. The host
  registers each location and the content it accepts; a manifest names the
  location of each slot it contributes (`"slots": [{ "id": "ci", "location":
"session-viewer.status-bar" }]`). The first location is
  `session-viewer.status-bar`: a widget the user names in the status bar's
  template as `<plugin-id>.<id>`. It takes typed content through `slot/upsert`
  (its forms widest first, each a short text with an optional theme role, whether
  it is visible, and an action that opens one of the plugin's panels, runs one
  of its input commands or opens a link), not a frame, so the host fits and
  degrades it like a built-in widget
  ([Session-Viewer-Status-Bar.md § Contributed widgets](Session-Viewer-Status-Bar.md#contributed-widgets)).
  The method and the manifest's `location` field are an additive minor of the
  frozen v1 contract ([V1 Contract Freeze](#v1-contract-freeze)): protocol
  `1.1`, with a deliberate re-freeze of the baseline. The deployed host
  (`serve.ts`) says `hello` with the manifests of each tenant's enabled
  plugins before any plugin runs, and relays a `slot/upsert` only for a slot
  the plugin's own manifest declares, under its own plugin id; the server
  relays both, and whether the host is up, on the TUI frame stream the session
  viewer reads. Each viewer tells the plugin the session and the view it
  shows, and the plugin may address its content to that viewer alone
  ([Per-viewer slot content](#per-viewer-slot-content)).

**Targeting is explicit.** Because each extension point declares its tier, a
plugin's **manifest makes plain what it targets** — and a plugin that contributes
to _any_ commercial-tier point is a commercial plugin: on an OSS deployment those
contributions are never loaded, fetched, or rendered (the same way the
`commercialAnalytics` / `promptFeed` capabilities gate today). The marketplace
surfaces each extension's targets and tier so install-time expectations are legible.

### Per-viewer slot content

Specified 2026-11-23 (operator decision); serves
[Session-Viewer-Status-Bar.md SVSB-AREQ9](Session-Viewer-Status-Bar.md#svsb-areq9).
Protocol `1.4`. Several session viewers of one tenant can show the same
`session-viewer.status-bar` widget while each views a different session, so
the plugin is told what each viewer shows and may send each its own content.

- **The viewer's id.** Each session viewer chooses its own id when it
  connects: at least 128 random bits, written in 1 to 64 characters of
  `A`–`Z`, `a`–`z`, `0`–`9`, `-` and `_`. It names the id on its TUI frame
  stream (`GET /api/v1/plugin/tui-frames?viewer=<id>`) and in every message
  below. A viewer id means something only within its tenant: the tenant of
  the stream and of each message is authorized as on every plugin route, so a
  viewer can neither read nor open another tenant's widgets.
- **Open.** When a viewer starts showing a contributed widget (its template
  names it and the host's `hello` declares it), it sends
  `contribution/open { contributionId, surface: "tui", viewer, session, view, box }`
  for the widget's slot (`<plugin-id>:<slot-id>`), and sends it again whenever
  the viewed session or the view changes. `session` is the viewed session's
  id. `view` is `native-live` (the native live recorder), `post-record` (the
  native post-record viewer and the `.ahr` replay viewer) or `activity` (the
  Agent Activity view), the names the per-view template keys use
  ([Session-Viewer-Status-Bar.md § Configuration](Session-Viewer-Status-Bar.md#configuration)).
  `box` is `{ w, h: 1 }`, `w` the status row's width when it was sent; the
  plugin supplies forms, not a frame, so it never lays out for it. The viewer
  posts it to `POST /api/v1/plugin/open`. The live recorder and
  `ah session view` name the launch's session; the `.ahr` replay viewer names
  the session its recording's `session_metadata` event names, and with none
  it opens nothing.
- **Close.** When the viewer stops showing the widget, it sends
  `contribution/close { contributionId, viewer }`
  (`POST /api/v1/plugin/close`). When a viewer's TUI frame stream ends, the
  server closes every widget that viewer opened, so a viewer that exits
  without closing is forgotten.
- **What the plugin receives.** The host delivers an open to the plugin's
  worker for the stream's tenant as a `contribution/event` of the slot with
  `type: "open"` and `value: { viewer, session, view }`, and a close as
  `type: "close"` with `value: { viewer }`. The server keeps the open widgets
  per tenant, viewer and widget and replays them to a new host generation
  after its handshake, and the host replays them to a restarted worker after
  `activate`, as it does boxes ([Box size](#box-size)): a plugin always knows
  every viewer that shows its widget. Only a tenant-tier worker is told: a
  session id is tenant data and the shared tier is tenant-blind
  ([Shared and Tenant Tiers](#shared-and-tenant-tiers-experimental)), so a
  widget of a shared-scope unit is never opened per viewer and shows only
  unaddressed content.
- **Addressed content.** The plugin sends a viewer its content with
  `slot/upsert`'s `viewer` (in the plugin API, `ctx.upsertSlot(slotId,
{ ...content, viewer })`). The host relays an addressed upsert only while
  that viewer has the widget open for that tenant, and drops it otherwise: a
  plugin cannot address a viewer that did not open its widget. The server
  sends an addressed upsert only to the tenant's TUI frame streams that name
  that viewer, so only that viewer draws it. An upsert with no `viewer` goes,
  as before, to every stream of the tenant.
- **What a viewer draws.** A viewer applies the upserts it receives in order,
  so the latest wins, addressed or not; a plugin that addresses one viewer
  should address all its content to the viewers it was told of. The server
  keeps the latest addressed upsert per tenant, viewer and widget beside the
  latest unaddressed one, and a stream that connects is sent, for each
  widget, its viewer's addressed content when there is some, else the
  unaddressed content. A close, and the end of the viewer's stream, drop the
  viewer's kept content. The update cap (4 per second per plugin) is applied
  by each viewer to what it receives.
- **Bounds.** The server and the host each keep at most 1024 open widgets,
  and the server at most 1024 kept addressed upserts per tenant; a new one
  beyond that evicts the least recent. The server buffers at most 1024 opens
  and closes for the host and drops the oldest beyond that, which loses
  nothing a host needs, as its handshake replays the open widgets. The server refuses (`400`) an open or close whose
  viewer id, session id (at most 256 bytes) or contribution id is not of the
  shape above, or whose `view` is not one of the three.

**Granted intents.** A granted popup or account switch of the viewer's own
session is sent back to that viewer on its own stream
(`specs/Intents.md` § Where the layer runs, the `viewed` path), as a
`plugin.viewer.intent` SSE event whose data is
`{"viewer": <id>, "intent": <ViewerIntent>}`. Like a viewer-addressed
`slot/upsert`, it reaches that viewer's stream alone. It is sent only to a
viewer with an open widget in the tenant; otherwise the requester's
`intent/result` is `unavailable`.

### Panel placement hint (`span`)

✓ Implemented 2026-11-12 (specified 2026-11-11, operator decision; serves
[PF-AREQ1](#pf-areq1)). A `panel` declaration, in `contributes.panels[]` and
in `registerPanel(panel)` alike, takes an optional `span` beside `minSize`:

| `span`          | WebUI Analytics screen                                                | TUI Analytics band |
| --------------- | --------------------------------------------------------------------- | ------------------ |
| absent          | One cell of the plugin-panel grid (today's placement)                 | No effect          |
| `"row"`         | The whole row of the grid (`grid-column: 1 / -1`) at every grid width | No effect          |
| any other value | Ignored: treated as absent, never rejected                            | No effect          |

- **A hint, opt-in.** The container owns placement; `span` asks, as `minSize`
  does. A panel that declares nothing is placed exactly as before. Unknown
  values, including a non-string, are ignored rather than rejected, by the
  unknown-field rule of [Status and Stability](#status-and-stability), so a
  later minor can add values (for example a column count) without breaking
  older hosts.
- **WebUI.** The box of a `"row"` panel spans every column of the
  plugin-panel grid on the Analytics screen; the other panels flow into the
  cells before and after it in their usual order. The box's height stays the
  content's, and the plugin lays its content out with CSS inside the box (see
  [Box size](#box-size)).
- **TUI.** No effect. The TUI container is stacked/tabbed and already gives
  the focused panel the band's whole width, so `ah-tui` does not read `span`.
- **How it travels.** The declaration reaches the core in `hello` /
  `panels/register` (preserved there like any manifest field). The browser
  never sees the manifest, so the host copies a panel's `span`, when it is
  `"row"`, into every `panel/web/frame` of that contribution as an optional
  `span` field; the server's SSE relay carries it in the web-frame payload
  beside `contributionId`, `html` and `morph`; and the client runtime applies
  it where it creates or updates the contribution's box. The latest frame
  decides: a frame without `span` leaves the box in one cell.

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
- **Styling.** ☐ Planned, approved 2026-12-17: a fragment built with the Extension Page Kit
  (`class="ah-kit"` on its root) gets the WebUI's controls and follows every
  theme live, with no `<style>` of its own; its `renderTui` uses `ah-tui-kit`
  ([Design-System/UI-Kit.md](Design-System/UI-Kit.md)). The kit is the
  WebUI's own stylesheet and runtime code, so the trust boundary above is
  unchanged.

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
- **Cells.** The parser is the recorder's (the vt100 fork that follows xterm
  and tmux, [ah-agent-record.md](ah-agent-record.md) § 7.2, "Where the parser
  follows xterm"), and each cell of its screen is drawn in the box's cell at
  the same row and column, with the cell's colours and attributes. A cell
  draws its first character, and a wide cell draws it over both its columns,
  except a wide cell that holds more than one character: a character with
  VARIATION SELECTOR-16 or an emoji cluster (a ZWJ sequence, an emoji with a
  skin-tone modifier, a flag). That cell draws all its characters, without
  a ZWJ it ends with, when `unicode-width` measures them two columns wide,
  which ratatui lays out as one grapheme over both columns; the session
  viewer draws such a cell the same way. Its first character alone can be
  one column wide (`❤` of `❤️‍🔥`, a regional indicator) and would drop the
  rest of the cluster. An empty cell, or one starting with a control
  character, draws a blank.
- **Focus + input.** When a contribution is focused, `ah-tui` forwards key
  events to the plugin; resize sends new box dimensions so the plugin re-renders
  to the new size ([Box size](#box-size)).

A plugin that wants both surfaces implements two renderers (`renderWeb` →
HTML, `renderTui` → cells) over shared internal state/data logic. This is the
accepted cost of surface-native fidelity; the framework does **not** derive both
from one representation.

### Box size

✓ Implemented 2026-11-18 (PMON-M2; specified 2026-11-11, operator decision;
serves [PF-AREQ3](#pf-areq3)). Code: `ah-tui`'s
`LivePluginPanels::take_box_reports` (`crates/ah-tui/src/view/plugin_panel.rs`),
called by the dashboard loop after each frame; the server's kept boxes and
replay (`PluginFrameHub::last_boxes`, `plugin_host_supervisor.rs`); the host's
`BoxMemory` (`js-libs/plugin-host/src/box-memory.ts`, used by `serve.ts`).

- **What the size is.** A TUI contribution's box is the content `Rect` the
  compositor draws its frame into: on the Analytics screen, the plugin band's
  width and its height less the container's one-row tab strip (118 × 6 in a
  120-column terminal today). `ah-tui` computes the size it reports from the
  same layout it renders, never from the whole terminal.
- **When it is sent.** `ah-tui` sends the box when it first lays a
  contribution out (it opens contributions on their first frame, so right
  after that frame) and whenever the box changes: a terminal resize, a change
  of the band's height or of the tab strip. An unchanged box is not resent.
  The wire message is `contribution/resize { contributionId, surface: "tui",
box: { w, h } }` (columns, rows), which the dashboard posts to
  `POST /api/v1/plugin/resize` and the server forwards to the host;
  `contribution/open`'s `box` carries the same size where a surface relays it.
- **What the plugin receives.** The host delivers each box to the plugin's
  worker as a `contribution/event` of `type: "resize"` with `value: { w, h }`,
  and the plugin answers with a `panel/tui/frame` laid out for that size. The
  server keeps the last box per tenant and contribution and replays it to a new
  host generation after its handshake, and the host replays it to a restarted
  worker after `activate`, so a plugin knows its box before its first frame
  after any restart. A plugin that has received no box renders for its
  `minSize`, else a size of its choosing; the compositor clips or blank-fills
  whatever does not match.
- **Several viewers.** Panel frames are per tenant, not per viewer: the last
  box reported for a contribution wins, and every TUI viewer of that tenant
  composites the frame for that box (a smaller viewer clips it, a larger one
  blank-fills). A status row widget's typed content is per viewer when its
  plugin addresses it ([Per-viewer slot content](#per-viewer-slot-content)):
  the TUI frame stream names its viewer, and the server routes addressed
  content to that viewer's stream only.
- **Web.** No size is sent. A web panel lays itself out with CSS inside its
  box (a grid cell, or the grid row under [`span`](#panel-placement-hint-span)),
  using container queries when it needs a narrow layout; the WebUI sends no
  `contribution/resize`, and a plugin must not depend on a box size for web.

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
  [`ah-agents`](../crates/ah-agents) (`AgentExecutor`), lifted into the
  plugin layer.
- **Brokering + credential ownership.** Cross-plugin calls route through the
  host, never peer-to-peer, so the host enforces capability scoping and rate
  limits. The security property this buys: **the provider owns the credential,
  the network egress, and the webhook; the consumer owns none of them.**
  `repo-stats` calls `forge.listOpenPRs(repo)` and gets normalized data — it
  never holds the GitHub token and cannot exfiltrate it. This is AMPA's
  tenant-safety property applied between plugins. The provider may also be the
  server itself ([Core providers](#core-providers)), which holds the
  credential in the server process.
- **Interface ownership.** An interface may be defined by a plugin (simplest —
  the consumer owns the contract) or promoted to a **host-level shared
  contract** once a second consumer appears. `repo-stats` defines
  `forge.provider` / `ci.provider` initially (drafted in [Forge & CI Provider
  Contracts](Forge-CI-Provider-Contracts.md)); promotion is an
  [open question](#open-questions).

### Core providers

✓ Implemented 2026-11-22 (PMON-M4; specified 2026-11-22, the operator's
decision (2), approved 2026-11-22 by the operator, relayed by the promotions
manager; serves [PF-AREQ5](#pf-areq5)). A **core provider** is a service
interface the server implements for consumer plugins, so that the server
makes the calls with its own credential and no plugin, and no plugin host,
receives it. Today there is one: `core:github`, the server's
`forge.provider@1.1` for GitHub
([Forge & CI Provider Contracts](Forge-CI-Provider-Contracts.md#the-cores-github-provider-coregithub)),
offered when a GitHub token is configured for the server.

- **Naming.** A core provider's id starts with `core:` (`core:github`). No
  plugin can take it: a plugin id never contains `:`, which separates it from
  the contribution in every contribution id.
- **Announcement.** The supervisor starts the host with
  `AH_PLUGIN_HOST_CORE_PROVIDERS`, a JSON list of
  `{ id, interface, forge? }` (`[{ "id": "core:github", "interface":
"forge.provider@1.1", "forge": "github" }]`): ids and versions, never a
  credential. A core that offers none sets nothing, and a host of an older
  minor ignores it.
- **Who is offered one.** The broker lists a core provider to a tenant-tier
  consumer beside the plugin providers of its tenant, but only when the
  consumer's `consumes` entry for the interface requires **minor 1 or later**
  (`"version": "1.1"`). A consumer of `^1`, written against 1.0, knows none of
  the 1.1 capability flags and is never offered a core provider, which serves
  only the 1.1 reads (`history: false`). A shared-tier consumer is offered
  none.
- **A call.** The broker checks it as it checks a call to a plugin provider
  (the consumer is enabled for its tenant, consumes the interface at the
  required minor, is within its rate limit), then writes one `service/invoke`
  line to the core, tagged with the consumer's tenant (`scope: "tenant"`,
  `tenant`) and naming the calling `plugin` and the `provider`; the core
  answers with one `service/result` that echoes `requestId` and `plugin`,
  tagged with the same tenant, carrying `value`, or `error` with a `code`
  ([Plugin Protocol](#plugin-protocol)). The consumer's `invokeService`
  resolves with the value or rejects with an `Error` carrying the `code`.
- **Defense in depth.** The core checks each call again: a shared-tier line is
  refused `shared-tier`, a provider it does not have `no-provider`, an
  interface of another name or major `invalid`, and a plugin that the tenant's
  `hello` did not name with a `consumes` entry of minor 1 or later (so also a
  plugin the tenant has not enabled) `not-granted`.
- **Time out.** The host answers the consumer `unavailable` when the core has
  not answered within `AH_PLUGIN_HOST_SERVICE_TIMEOUT_MS` (120 s by default):
  that is what a core of protocol 1.5 or older does, which drops the method.
- **Recorded provider (tests only).** When the host's environment sets
  `AH_PLUGIN_HTTP_FIXTURES` to a directory holding `core-github.json`, the host
  offers `core:github` itself and answers it from that recorded capture, never
  asking the core. The variable belongs to whoever starts the host (a test),
  never to a tenant.

## Host Capabilities

The resource-access layer. Capabilities are requested in the manifest and
granted at install; "trusted-ish" still means _scoped_.

| Capability                                                                                                                      | Grants                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             | Backed by                                                                                                                                              |
| ------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `data.read`                                                                                                                     | Scoped, tenant-safe read of the `ah-analytics` rollup + event stream, honoring the host's current scope + time range                                                                                                                                                                                                                                                                                                                                                                                               | [`ah-analytics`](../crates/ah-analytics) views                                                                                                         |
| `timeseries`                                                                                                                    | A plugin-namespaced append/query time-series store; host owns retention + rollup (◐ served by the JavaScript plugin host from its own store, CFM-M1; [Time series](#time-series))                                                                                                                                                                                                                                                                                                                                  | `ah-analytics` substrate (plugin-namespaced series)                                                                                                    |
| `secrets`                                                                                                                       | Named secrets from the host secret store (e.g. `github_token`)                                                                                                                                                                                                                                                                                                                                                                                                                                                     | Host secret store                                                                                                                                      |
| `network`                                                                                                                       | Egress to an allow-listed host set                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 | Host egress proxy                                                                                                                                      |
| `webhook`                                                                                                                       | An inbound, signature-verified route `POST /extensions/{plugin}/webhook`                                                                                                                                                                                                                                                                                                                                                                                                                                           | `ah-rest-server`                                                                                                                                       |
| `poll`                                                                                                                          | A managed poll scheduler with durable cursors (watermark resume)                                                                                                                                                                                                                                                                                                                                                                                                                                                   | Host scheduler                                                                                                                                         |
| `storage` (◐ CFM-M1, [PF-AREQ7](#pf-areq7))                                                                                     | A private directory per `(tenant, plugin)` on the server's disk, persisting across restarts ([Plugin storage](#plugin-storage))                                                                                                                                                                                                                                                                                                                                                                                    | The plugin host's state root                                                                                                                           |
| `sessions.read`                                                                                                                 | Read-only, tenant-scoped visibility of the server's sessions (id, description, status, awaiting input, last change, host); never their content                                                                                                                                                                                                                                                                                                                                                                     | `ah-rest-server` session store                                                                                                                         |
| `repositories.read` (◐ implemented, protocol 1.7, RSF-M3; _Approved 2026-12-01 by ZK (RSF-M3 wording on plugin protocol 1.7)._) | Read-only, tenant-scoped Git-visible facts of repositories the tenant's model holds (branches, tips, default branch, freshness, ahead/behind, containment), and interest registration by forge URL for the repositories the plugin's own options name in fields marked `format: repository-url`, at most 200 per plugin per tenant (_Approved 2026-11-30 by ZK (option fields that name repositories are marked format: repository-url)._ _Approved 2026-11-30 by ZK (the 200-repository cap counts per tenant)._) | `ah-repository-fetcher` model ([Repository-State-Fetcher.md](Repository-State-Fetcher.md#promotion-monitor-plugin-capability-repositoriesread-rsf-m3)) |

The `timeseries` capability is the one that makes "time series for X" cheap for
_every_ plugin: a plugin computes and stores a view, it does not reinvent
collection, storage, retention, or rollup.

### Sessions read

✓ Implemented 2026-11-22 (PMON-M3; specified 2026-11-22, operator decision,
approved 2026-11-22 by the operator, relayed by the promotions manager; serves
[PF-AREQ4](#pf-areq4)). The `sessions.read` capability gives a plugin a
read-only view of the sessions of the tenant it runs for.

- **Grant.** A plugin declares `"capabilities": { "sessions": ["read"] }` in its
  manifest; install prompts for `sessions.read` on its own line, and the host
  grants it per `(tenant, plugin)` like every other capability
  (`CapabilityGrants.sessions_read` / `sessionsRead`). It is **never implied**
  by `data.read` (whatever its `scopes`), by `secrets` or by anything else. A
  plugin enabled for a tenant without the declaration is refused
  `not-granted`.
- **Tenant scope.** The read returns the sessions of the worker's tenant only:
  the host sends the query tagged with the tenant of the worker that asked,
  and the core reads that tenant's (organization's) sessions through the same
  tenant rule as `GET /api/v1/sessions`, then filters the result by it again.
  The single-tenant default tenant `t1` reads the single-user server's
  sessions (tenant zero), as the plugin routes treat a tenant-zero viewer as
  `t1`. There is no parameter that names another tenant.
- **Shared tier.** Denied, like every tenant-scoped capability
  ([Shared and Tenant Tiers](#shared-and-tenant-tiers-experimental)): the host
  refuses a shared-tier worker before any grant is read, and the core refuses a
  `sessions/query` whose routing tag is `scope: "shared"`. Both answer
  `shared-tier`.
- **Defense in depth.** The host's broker checks the grant before it sends
  anything; the core checks it again against the manifests of the tenant's
  `hello` (the plugins that tenant has enabled, with their declared
  capabilities), so a query for a plugin that tenant has not enabled, or that
  did not declare the capability, is refused even if a host sent it.
- **What a session shows.** `id` (the full session id), `description` (the
  operator's `--description`, when set), `status` (the status word
  `ah session list` prints, e.g. `running`), `awaitingInput` (whether it
  waits for input, from the persisted wait state the session list and the
  inbox use), `updatedAt` (RFC 3339, UTC) and `host` (the host its workspace
  runs on, when known): what `promotion-status` reads from
  `ah session list --json` to join sessions to repositories. Never the prompt,
  events, logs, terminal, files, cost or any other content. At most 1000
  sessions, most recently updated first, with `truncated` set when more
  matched.
- **No write.** The capability has one read method and nothing else: a plugin
  cannot create, stop, prompt or annotate a session through it.
- **One-shot query, no subscription.** `ctx.sessions.list({ status? })` sends
  one `sessions/query` and resolves with the one `sessions/result`
  ([Plugin Protocol](#plugin-protocol)). A plugin that needs fresh data polls
  (the promotion monitor reads at every refresh); a subscription can be a later
  additive minor if a plugin needs one.
- **Refusals.** A refused or failed read rejects with an error whose `code` is
  `not-granted`, `shared-tier`, `invalid` (a malformed query, or a status
  filter that is not a status word), `unavailable` (the host or core has no
  session source, or the core did not answer within the host's timeout, 15 s
  by default: a core of protocol 1.2 or older drops the query as an unknown
  method) or `failed` (the core's read failed; the reason stays in the server
  log). A later minor may add codes, which a plugin treats as `failed`.

### Repositories read

◐ Implemented 2026-11-30 (milestone RSF-M3 of
[Repository-State-Fetcher.md](Repository-State-Fetcher.md#promotion-monitor-plugin-capability-repositoriesread-rsf-m3);
the direction decided 2026-11-26 by the operator, relayed via
promotions/main-manager/fm-mgr; this section's wording: _Approved 2026-12-01 by ZK (the RSF-M3 amendments as built)._
The option marking and the cap's scope below are each approved as marked
there.) The `repositories.read` capability gives a plugin a
read-only view of the Git-visible state of its tenant's repositories, as the
repository state fetcher models them, and lets it ask the fetcher to keep
the repositories its own options name.

- **Grant.** A plugin declares `"capabilities": { "repositories": ["read"] }`
  in its manifest; install prompts for `repositories.read` on its own line,
  and the host grants it per `(tenant, plugin)` like every other capability
  (`CapabilityGrants.repositories_read` / `repositoriesRead`). It is **never
  implied**: not by `data.read`, `sessions.read`, `network` or anything else.
- **Tenant scope, shared tier, defense in depth.** As for `sessions.read`:
  the host tags the query with the asking worker's tenant and the core
  answers from the fetcher's model of that tenant's organization (the
  single-tenant default tenant `t1` is tenant zero); there is no parameter
  that names another tenant or organization. The host refuses a shared-tier
  worker and the core a `scope: "shared"` query (`shared-tier`); the host's
  broker checks the grant, and the core checks it again against the
  manifests of the tenant's `hello`, so a plugin that tenant has not enabled,
  or that did not declare the capability, is refused (`not-granted`).
- **The query.** `ctx.repositories.query(url, { relations? })` names one
  repository by forge URL (at most 2048 bytes, any spelling Git accepts);
  the core canonicalizes it (a local path or `file://` URL has no canonical
  form and is `invalid`). `relations`, at most 64, asks for `ahead-behind`
  (`a`, `b`: the commits reachable from `a` and not `b`, and from `b` and not
  `a`) or `contains` (`tip`, `commit`: whether `commit` is reachable from
  `tip`, a commit containing itself) between two revisions, each a branch of
  the remote as the model names it or a full commit id (40 or 64 hexadecimal
  digits). A revision that is neither (an unknown branch, an expression such
  as `main~1`) never reaches Git and answers unknown.
- **The answer.** `canonical`, `fetched` and `remotes`: the tenant's remotes
  of that canonical form, each with `state`, `error` (the user info of every
  URL in it removed), `confirmedAt`, `defaultBranch`, `defaultTip`,
  `branches` (name to tip, at most 1000 by name, `branchesTruncated` when it
  has more) and `relations` (each echoing what was asked, with `known`, and
  `ahead` and `behind` or `contains` when known). `known: false` is unknown:
  a revision the model or the mirror does not hold, never an error and never
  "no". `fetched: false` is "not fetched yet" (no remote of that form, or
  none fetched successfully yet), never an empty repository. Nothing else of
  the model (URLs, mirror location) and nothing of a mirror's content is
  returned; no diff and no Git command is reachable, and the relations never
  fetch.
- **Interest.** `ctx.repositories.registerInterest(url)` (one
  `repositories/register`, answered by one `repositories/register-result`)
  asks the fetcher to keep the repository in its set, under the consumer
  `plugin-<id>` keyed by the canonical form, so it is fetched in the next
  pass. The core accepts it only when the plugin's current, validated
  options for that tenant name the repository in a field whose schema
  carries `"format": "repository-url"` ([Plugin Options](#plugin-options);
  _Approved 2026-11-30 by ZK (option fields that name repositories are marked format: repository-url)._), and refuses it `not-named` otherwise; and at most 200 per plugin per
  tenant, counted in that tenant's model, so one tenant's 200 do not limit
  another (_Approved 2026-11-30 by ZK (the 200-repository cap counts per tenant)._): the 201st is refused
  `limit`, naming the limit, and the first 200 stay. The interest is renewed
  while the options name the repository and released when they stop
  ([Repository-State-Fetcher.md](Repository-State-Fetcher.md#promotion-monitor-plugin-capability-repositoriesread-rsf-m3)
  has the details).
- **No write, one-shot.** One read method and the interest registration, no
  subscription; a plugin that needs fresh state asks again.
- **Refusals.** `not-named` and `limit` (interest only), `not-granted`,
  `shared-tier`, `invalid` (a malformed query,
  a URL with no canonical form or over 2048 bytes, more than 64 relations, a
  relation of an unknown kind or without its two revisions), `unavailable`
  (no repository state fetcher runs there, which is not the same as empty;
  or the core did not answer within the host's timeout, the sessions read's
  15 s: a core of protocol 1.6 or older drops the query as an unknown
  method) or `failed` (a read of the model or a mirror failed; the reason
  stays in the server log). A later minor may add codes, which a plugin
  treats as `failed`.
- **Protocol 1.8 (◐ implemented 2026-12-01, RSF-M4).** The direction: _Approved 2026-12-01 by ZK (RSF-M4: build the prefix filter, the compare call and repositories/changed)._ The details
  are _Approved 2026-12-03 by ZK (RSF-M4 repositories.read prefix, compare and change notices)._
  ([Repository-State-Fetcher.md](Repository-State-Fetcher.md#promotion-monitor-part-two-prefixes-comparisons-and-change-notices-rsf-m4)).
  `ctx.repositories.query(url, { branchPrefix? })` lists only the branches
  whose names start with the prefix (at most 255 bytes).
  `ctx.repositories.compare(url, base, { heads | branchPrefix })` answers,
  per head, the commits it has that the base lacks, the reverse, and its
  tip's committer date (`repositories/compare` → `repositories/compare-result`).
  `ctx.repositories.onChanged(handler)` receives the `repositories/changed`
  notices for the repositories the plugin holds interest in; they are not
  durable, so a plugin re-reads on start and on a suspected gap. With 1.8 the
  capability is no longer one-shot, but still writes nothing. As
  implemented (amended in RSF-M4; _Approved 2026-12-03 by ZK (RSF-M4 repositories.read prefix, compare and change notices)._): `compare` resolves
  with `canonical`, `fetched` and per remote `baseTip`, `heads` (`head`,
  `known`, and when known `ahead`, `behind`, `committedAt`) and
  `truncated`; a notice reaches the handler as
  `{ canonical, generation, branches?, defaultChanged?, state? }`, only in
  the worker of the tenant
  whose model changed, and only for a plugin holding a live interest in
  that canonical form for that tenant and granted the capability. The host
  refuses a malformed prefix or comparison `invalid` itself.

### Time series

◐ Implemented in the JavaScript plugin host (CFM-M1; serves
[PF-AREQ6](#pf-areq6); approved 2026-12-16 by ZK). A plugin granted
`timeseries` (`"capabilities": { "timeseries": true }`) gets
`ctx.timeseries`:

- **`append(series, points)`** stores up to 1000 points per call. A point is
  `{ ts, value, unit?, labels? }`. `ts` is milliseconds since the epoch or an
  RFC 3339 time. `value` is a finite number. `labels` holds at most 32 string
  pairs, each key matching `[A-Za-z0-9_.-]{1,64}` and each value at most 256
  bytes. `unit` is at most 32 bytes. The series name matches
  `[A-Za-z0-9_.:-]{1,128}`. The call resolves `{ appended }` only after the
  points are on disk. A malformed call is refused `invalid` and stores
  nothing.
- **`query(series, { from?, to?, labels?, latestBy?, perGroup?, limit? })`**
  returns `{ points, truncated }`, oldest first. `from` and `to` bound `ts`,
  inclusive. `labels` keeps the points whose labels include every pair
  given. `latestBy` (an array of label keys) groups the points by those
  labels' values and keeps the newest `perGroup` (default 1, at most 100) of
  each group. `limit` (default and maximum 10,000) caps the answer, keeping
  the newest, and sets `truncated` when points were dropped. Points with
  equal `ts`, `value`, `unit` and labels are returned once.
- **Isolation.** Every series is keyed by `(tenant, plugin, series)`: no
  parameter names another plugin or tenant. A shared-tier worker is refused
  (`shared-tier`), and a plugin that did not declare the capability is
  refused (`not-granted`), before anything is read.
- **Retention (host-owned).** The host keeps at most 50,000 points per series
  and drops points older than 400 days. It compacts a series when its file
  has grown a quarter past that cap. A deployment may lower both with
  `AH_PLUGIN_HOST_TIMESERIES_MAX_POINTS` and
  `AH_PLUGIN_HOST_TIMESERIES_MAX_AGE_DAYS`.
- **Where it lives.** One append-only JSON Lines file per series under
  `<state root>/tenants/<tenant>/plugins/<plugin>/timeseries/`. The state
  root is the plugin host's, as for [Plugin storage](#plugin-storage). The
  files are the host's, not the plugin's: the plugin reaches them only
  through `ctx.timeseries`, and they are not inside its storage directory.
  Writes to one series are serialized in the host, and compaction replaces
  the file atomically (written beside it, then renamed).
- **Refusals.** `not-granted`, `shared-tier`, `invalid`, `unavailable` (a host
  with no state root; the in-process batch host and live session host keep
  none and answer every such call `unavailable` at once) and `failed` (the
  disk write or read failed; the reason goes to the host's stderr). A plugin
  treats a code it does not know as `failed`.
- **The wire.** The calls are answered inside the JavaScript host: no line
  goes to the core, so the frozen Host→Core `timeseries/append` and
  `timeseries/query` lines stay as specified and unused. Moving the store
  into `ah-analytics`, so that plugin series can be correlated with core
  metrics, is a later step: it would use those lines and add a reply method
  as a new additive minor.

### Plugin storage

◐ Implemented in the JavaScript plugin host (CFM-M1; serves
[PF-AREQ7](#pf-areq7); approved 2026-12-16 by ZK). A plugin that declares
`"capabilities": { "storage": ["dir"] }` gets
`ctx.storage.dir()`, which resolves to the absolute path of its private
directory and creates it (mode `0700`) on first use.

- **Per tenant and plugin.** The directory is
  `<state root>/tenants/<tenant>/plugins/<plugin>/storage/`. Each path
  segment is percent-encoded, with `.` encoded too, so no tenant or plugin
  id can name another directory. A shared-tier worker is refused
  (`shared-tier`), and a plugin without the declaration is refused
  (`not-granted`).
- **The state root** is `AH_PLUGIN_HOST_STATE_DIR` when set, else
  `$XDG_STATE_HOME/agent-harbor/plugin-host`, else
  `~/.local/state/agent-harbor/plugin-host`. A host with no usable state
  root (a relative `AH_PLUGIN_HOST_STATE_DIR`, no home directory, or an
  in-process batch host or live session host) refuses `unavailable`. The layout under
  the root is a contract: an Extension's own tools, such as a CLI that hands
  files to its plugin, compute the same path for the same tenant and plugin.
- **What the host does not do.** It sets no quota and does not clean the
  directory. It does not stop plugin code from reaching other paths: like
  every other grant, the capability is a declaration that install prompts
  for, and a marketplace review checks, within the trusted-ish tier
  ([Trust and Security Model](#trust-and-security-model)).
- **Install prompt.** `storage.dir` is prompted for on its own line. ☐ The
  Rust install planner (`ah_plugin_protocol::marketplace::requested_capabilities`)
  does not list it yet (CFM-M6); the JavaScript host's planner does.

## Plugin Options

✓ Implemented 2026-11-17 (PMON-M2; specified 2026-11-11, operator decision;
serves [PF-AREQ2](#pf-areq2)), except the two parts marked ☐ below. A
plugin's settings are **options** in the sense of
[Extensions → Options & Schema-Driven Dialogs](Extensions.md#options--schema-driven-dialogs):
declared with a schema, set per scope in configuration, validated, and passed
to the plugin by the host. There is no second settings model.

- **Declaration.** The manifest's optional `options` array declares each
  option with the fields of an Extension's `[[options]]`: `key` (unique in the
  manifest), `type`, `label`, `description`, `default`, `enum` (for `enum`),
  `required`, and `schema` (for `json`). The types are Extensions': `string`,
  `bool`, `int`, `enum`, `duration` and `json`, except `secret-ref`, which a
  plugin manifest may not declare (see Secrets below).
- **Fields that name repositories.** A `json` option's schema marks a string
  field that names a repository by forge URL with
  `"format": "repository-url"` (protocol 1.7; _Approved 2026-11-30 by ZK (option fields that name repositories are marked format: repository-url)._ _Approved 2026-12-01 by ZK (RSF-M3 wording on plugin protocol 1.7)._): those are the repositories a plugin granted
  [`repositories.read`](#repositories-read) may register interest in. The
  format is an annotation: option validation does not assert it (neither
  validator asserts formats, and the host declares `repository-url` known so
  it is not warned about), and the core refuses a URL with no canonical form
  when a plugin registers it. A `string` option has no schema and cannot be
  marked; a single URL is a `json` option with the schema
  `{ "type": "string", "format": "repository-url" }`.
- **Where values come from.** The `extensions.<name>.options.<key>` keys of the
  `extensions` config fragment, merged across scopes by the general engine
  ([Extensions → Layering](Extensions.md#layering-defaults--per-task-overrides)),
  for the tenant a worker runs for: the same resolution, store and write paths
  (`ah extensions options <name> --set`, the settings dialog, REST) as the
  plugin's enablement. `<name>` is the name the plugin's enablement key uses:
  the plugin's id for a plugin installed on its own
  (`extensions.<plugin>.enabled`, today's install path), or the Extension's
  `name` when an Extension lists the plugin under `[[ui_plugins]]` (☐ not
  built: the projection reads `extensions.<plugin>.options` for the enabled
  plugin ids only).
- **Validation.** Install-time validation rejects a manifest whose option has
  an unknown type, a `default` that is not valid for its type, or a key an
  enclosing Extension declares with another type, `enum` or `schema`, naming
  the option. A write is validated against the declared type (the `duration`
  syntax, `int`, `enum` membership, `json` against its `schema`) and writes
  nothing when malformed (☐ not built for plugin options: the write paths,
  `ah extensions options <name> --set` first, resolve only an Extension's
  `[[options]]`, so they do not yet know a plugin's declaration; the host's
  resolution below still refuses any invalid value). A value the host still finds invalid when it resolves
  the options (written before the schema changed, or by a layer the engine does
  not validate) is replaced by the option's default, and the host reports
  `plugin_option_invalid` naming the plugin, key and scope, never the value.
  An option with no value and no default is absent; a `required` one is also
  reported (`plugin_option_missing`), and the plugin still activates and
  renders its own "not configured" state.
- **How the plugin receives them.** The activation context carries
  `ctx.options`: a frozen object holding, for every declared key, the
  configured value or else the default (keys with neither are absent;
  undeclared keys are never passed; a `duration` stays the string as written).
  `ctx.onOptionsChanged(handler)` registers a handler the host calls with the
  new object, after replacing `ctx.options`, when a configuration change alters
  the resolved values for that worker. The worker is not restarted, so a
  plugin keeps its state and applies the change (a new poll interval, a new
  campaign map) on its own. A **shared-tier** worker has no tenant, so it
  receives only the declared defaults
  ([Shared and Tenant Tiers](#shared-and-tenant-tiers-experimental)).
- **Wire.** The resolved values travel with enablement: the enablement
  projection the host reads at every (re)spawn gains an optional
  `options: { <tenant>: { <plugin>: { <key>: <value> } } }` beside `tenants`,
  so the values reach `activate`; and the core sends the host a `plugin/options
{ plugin, tenant, options }` notification when a configuration reload changes
  them, instead of reloading the host (a reload restarts every worker and loses
  every plugin's state). Inside the JavaScript host, the worker's `activate`
  message gains `options` and an `optionsChanged` message carries an update.
- **Secrets stay in the `secrets` capability.** An option never carries
  secret material, and an Extension `secret-ref` option is not passed to a
  plugin. A plugin reads a credential only through the
  [`secrets` capability](#host-capabilities) (`ctx.secret(name)`), granted at
  install.

**Implementation.** Declaration and install-time validation:
[`plugin_options.rs`](../crates/ah-plugin-protocol/src/plugin_options.rs)
(`declared_options`, run by `plan_install` in
[`marketplace.rs`](../crates/ah-plugin-protocol/src/marketplace.rs)) and its
host-side twin [`plugin-options.ts`](../js-libs/plugin-host/src/plugin-options.ts)
(`parseOptionDecls`, run by `planInstall`; `resolvePluginOptions` is the host's
one interpreter of the values, normalizing a `bool` or `int` stored as a string
and a `json` value stored as JSON text). Projection and reload:
[`plugin_tenancy.rs`](../crates/ah-rest-server/src/plugin_tenancy.rs)
(`projected_options`, `reload_plugin_options`, called by the general
`POST /api/v1/config/reload`), the supervisor's `send_plugin_options`
([`plugin_host_supervisor.rs`](../crates/ah-rest-server/src/plugin_host_supervisor.rs)).
Host: [`serve.ts`](../js-libs/plugin-host/src/serve.ts) (the file's `options`,
the `plugin/options` line), `LiveServiceHost.setConfiguredOptions` /
`updateOptions` ([`live-services.ts`](../js-libs/plugin-host/src/live-services.ts)),
[`worker.mjs`](../js-libs/plugin-host/src/worker.mjs) (`ctx.options`,
`ctx.onOptionsChanged`, the `optionsChanged` message). A host with no
configuration (the batch `PluginHost`, a `LiveSession`) passes the defaults.
Reports go to the host's stderr, which the supervisor logs, as
`plugin_option_invalid plugin=<id> key=<key> scope=tenant:<tenant>|shared`.
Tests: [`plugin-options.test.ts`](../js-libs/plugin-host/tests/plugin-options.test.ts),
[`plugin_options.rs`](../crates/ah-plugin-protocol/tests/plugin_options.rs),
[`plugin_options_projection.rs`](../crates/ah-rest-server/tests/plugin_options_projection.rs),
[`promotion-monitor-options.test.ts`](../js-libs/plugin-host/tests/promotion-monitor-options.test.ts).

Example, the promotion monitor (the motivating case): its refresh interval and
its campaign map (which session works on which repositories, until sessions
carry an owner and labels, [Fleet-Monitoring](Fleet-Monitoring.md)) are
options, not constants in its code. Since PMON-M6 a repository may be written
as `owner/name` or as its forge URL; only the URL alternative is marked
`format: repository-url`, so only repositories named by URL can have the
[repository state fetcher's interest](#repositories-read) registered (the
core finds no canonical form in `owner/name` and skips it, without refusing
the option). The monitor treats both spellings as one repository:

```jsonc
"options": [
  { "key": "refresh-interval", "type": "duration", "default": "5m",
    "label": "Refresh interval" },
  { "key": "campaigns", "type": "json", "label": "Campaign map",
    "description": "Session description -> the repositories it promotes.",
    "schema": { "type": "object",
                "additionalProperties": { "type": "array", "items": { "anyOf": [
                  { "type": "string", "pattern": "^[A-Za-z0-9._-]+/[A-Za-z0-9._-]+$" },
                  { "type": "string", "format": "repository-url",
                    "pattern": "^https://github\\.com/[A-Za-z0-9._-]+/[A-Za-z0-9._-]+/?$" }
                ] } } } }
]
```

```toml
[extensions.promotion-monitor.options]
refresh-interval = "10m"

[extensions.promotion-monitor.options.campaigns]
"promote-gui-assert@promotions" = ["https://github.com/metacraft-labs/GuiAssert", "metacraft-labs/TermAssert"]
```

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
  capability — `secrets`, `data.read`, `timeseries`, `sessions.read`, and every other capability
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

A panel that needs the whole row of the Analytics grid and takes its settings
from configuration declares `span` and `options` (✓, 2026-11-16 and
2026-11-17; see
[Panel placement hint](#panel-placement-hint-span) and
[Plugin Options](#plugin-options)):

```jsonc
{
  "id": "promotion-monitor",
  "version": "0.2.0",
  "experimental": true,
  "surfaces": ["web", "tui"],
  "contributes": {
    "panels": [
      { "id": "promotions", "title": "Promotions", "minSize": { "w": 40, "h": 3 }, "span": "row" },
    ],
  },
  "options": [{ "key": "refresh-interval", "type": "duration", "default": "5m" }],
  "consumes": [{ "interface": "forge.provider", "version": "1.1", "cardinality": "one" }],
  "capabilities": { "sessions": ["read"], "repositories": ["read"] },
}
```

The promotion monitor also reads its tenant's sessions, so it declares
[`sessions.read`](#sessions-read) explicitly (✓, 2026-11-22). It reads GitHub
through `forge.provider@1.1`, which the server provides
([Core providers](#core-providers), ✓ 2026-11-22), so it declares no `network`
and no `secrets`.
It reads the Git-visible facts (branches, tips, comparisons with `dev`)
through [`repositories.read`](#repositories-read), also declared explicitly,
and the forge only for pull requests and their checks (✓, PMON-M6,
2026-12-05).

## Plugin Protocol

JSON-RPC-style, host ↔ core, over stdio or WS. Versioned and negotiated at
`hello`.

```
Host → Core
  hello                 { protocol: "1", plugins: [{ id, version, contributes, consumes, provides, capabilities }] }
  panel/web/frame       { contributionId, viewer, html, morph: "outer" | "inner", span?: "row" }
  panel/tui/frame       { contributionId, viewer, ansi | cells, cursor? }
  activity/item         { contributionId, item: { kind, sortKey, ts, title, body, links, frame? } }  // → activity feed (commercial)
  inbox/upsert          { contributionId, item: { kind, title, body, urgency, actions, state, links, ts } }  // → dashboard inbox
  inbox/retract         { contributionId, itemId }
  slot/upsert           { contributionId, viewer?, visible, forms: [{ text, style? }], action? }  // → a host slot, e.g. the session viewer status bar (1.1)
                        // action: { kind: "panel", panel } | { kind: "command", command } | { kind: "link", href }
                        //       | { kind: "intent", url }   // an agent-harbor:// intent, the plugin's Extension its origin (1.5)
  data/subscribe        { scope: "session" | "project" | "global", id?, metrics: [...] }
  data/query            { ... }                          // one-shot rollup read
  sessions/query        { requestId, plugin, status? }   // sessions.read: the tenant's sessions (1.3)
  intent/run            { requestId, plugin, url, viewer? }   // ctx.intents.run: an agent-harbor:// intent (1.5)
  service/invoke        { requestId, interface, method, args, plugin, provider }   // to a core provider (1.6)
  repositories/query    { requestId, plugin, url, relations? }   // repositories.read: one repository of the tenant (1.7)
  repositories/register { requestId, plugin, url }   // repositories.read: interest in a repository the options name (1.7)
                        // repositories/query also takes branchPrefix? (1.8)
  repositories/compare  { requestId, plugin, url, base, heads? | branchPrefix? }   // repositories.read: a base against many heads (1.8)
  timeseries/append     { series, points: [{ labels, value, unit?, ts }] }
  timeseries/query      { series, scope, range, rollup }

Core → Host
  contribution/open     { contributionId, surface, viewer, box: {w,h}, scope, timeRange, theme, session?, view? }  // session, view: a status row widget's viewer (1.4)
  contribution/event    { contributionId, surface, event: { type: "action" | "input" | "key", name, value } }   // type "theme" (TUI): value { base: "dark"|"light", depth: "truecolor"|"256"|"16"|"none", glyphs: "unicode"|"ascii" } (Design-System/UI-Kit.md)
  contribution/resize   { contributionId, box }
  contribution/close    { contributionId, viewer? }      // viewer: that viewer stopped showing the widget (1.4)
  plugin/options        { plugin, tenant, options: { <key>: <value> } }   // resolved option values changed
  sessions/result       { requestId, plugin, sessions?: [{ id, description?, status, awaitingInput, updatedAt, host? }], truncated?, error?: { code, message } }   // (1.3)
  intent/result         { requestId, plugin, ok, error?: { code, message } }   // code: not-granted | invalid | unavailable | refused (1.5)
  data/sample           { ... }                          // streamed metric samples
  service/invoke        { requestId, interface, method, args }   // broker → provider
  service/result        { requestId, value | error, plugin?, code? }   // plugin, code: from a core provider (1.6)
  repositories/result   { requestId, plugin, canonical?, fetched?, remotes?: [{ state, error?, defaultBranch?, defaultTip?, confirmedAt?, branches, branchesTruncated?, relations? }], error?: { code, message } }   // (1.7)
  repositories/register-result { requestId, plugin, canonical?, error?: { code, message } }   // code: not-granted | shared-tier | invalid | not-named | limit | unavailable | failed (1.7)
  repositories/compare-result { requestId, plugin, canonical?, fetched?, remotes?: [{ baseTip?, heads: [{ head, known, ahead?, behind?, committedAt? }], truncated? }], error?: { code, message } }   // (1.8)
  repositories/changed  { plugin, canonical, generation, branches?: [{ name, old?, new? }], defaultChanged?, state? }   // a notice, no reply; tagged with the tenant (1.8)
```

✓ Protocol `1.2` is in effect with `span` (2026-11-16) and with options and
`plugin/options` (2026-11-17). The 2026-11-11 additions
([PF-AREQ1](#pf-areq1) to [PF-AREQ3](#pf-areq3)) are one **additive minor** of
the frozen v1 contract ([V1 Contract Freeze](#v1-contract-freeze)): the
optional `span` on `panels[]` and `panel/web/frame`, the optional `options` in
the manifest and in the enablement projection, and the new `plugin/options`
notification. No existing field is removed, retyped or made required, and
`contribution/resize` and `contribution/open` are unchanged (only now sent with
the real TUI box). It is protocol `1.2`, the minor after the slot method's
`1.1`, with a deliberate re-freeze of the baseline as each part lands. A host
or core of an older minor ignores `span` (one grid cell), passes no options
(the plugin finds no `ctx.options` and shows its unconfigured state) and drops
`plugin/options` as an unknown method.

✓ Protocol `1.3` is in effect with `sessions.read` (2026-11-22; operator
decision of 2026-11-22, [PF-AREQ4](#pf-areq4)). It is one **additive minor**:
the optional `sessions` key in the manifest's free-form `capabilities`, and
the new `sessions/query` request with its `sessions/result` reply, which
echoes the query's `requestId` and `plugin`; exactly one of `sessions` and
`error` is set. Both lines carry the routing tag every routed line carries
(`scope`, `tenant`): the host tags the query with the asking worker's tenant,
and the core tags the reply with it. Nothing existing changed, and the
baseline was re-frozen at `1.3` with the `1.2` record kept beside the `1.0`
and `1.1` ones. A core of an older minor drops `sessions/query` as an
unknown method, and the host answers the plugin `unavailable` when its
timeout passes; a host of an older minor never sends it, so its plugins find
no `ctx.sessions`.

Protocol `1.4` is per-viewer status row content (2026-11-23; operator
decision of 2026-11-23, [Per-viewer slot content](#per-viewer-slot-content)).
It is one **additive minor**: the optional `session` and `view` on
`contribution/open` (`view` one of `native-live`, `post-record`,
`activity`) and the optional `viewer` on `contribution/close`; `slot/upsert`
already carried `viewer`. Nothing existing changed, and the baseline is
re-frozen at `1.4` with the `1.3` record kept beside the older ones. A host
of an older minor reads no `contribution/open` or `contribution/close` from
the core, so its plugins are never told a viewer and address nothing; a core
of an older minor never sends them and its stream sends every upsert to every
viewer; and a plugin that never addresses its content draws the same content
in every viewer, as before.

Protocol `1.5` is the intents layer (2026-11-25; operator approval of
[Intents.md](Intents.md) on 2026-11-25, D5). It is one **additive minor**:
the new `intent/run` request a plugin's `ctx.intents.run(url, { viewer })`
becomes, with its `intent/result` reply echoing `requestId` and `plugin`
(`ok`, or `error` with a code: `not-granted`, `invalid`, `unavailable`,
`refused`; a reader treats an unknown code as `refused`), and the `intent`
kind of a `slot/upsert` action with its `url` (an `agent-harbor://` URL of at
most 2048 bytes). Both lines carry the routing tag; the host refuses a
shared-tier worker's intent (`not-granted`), a URL that is not
`agent-harbor://` or is too long and a viewer that is not a viewer id
(`invalid`) without asking the core, and the core decides the rest with the
plugin's Extension as the origin
([Intents.md § Capabilities](Intents.md#capabilities)). Nothing existing
changed, and the baseline is re-frozen at `1.5` with the `1.4` record kept
beside the older ones. A core of an older minor drops `intent/run`, and the
host answers the plugin `unavailable` when its timeout passes; a host or core
of a minor from `1.1` to `1.4` does not list `intent` among the action kinds,
so its viewer shows such a widget with no action.

✓ Protocol `1.6` is in effect with the [core providers](#core-providers)
(2026-11-22; the operator's decision (2) of 2026-11-22,
[PF-AREQ5](#pf-areq5); built as `1.4`, and renumbered `1.5` and then `1.6`
because the per-viewer slot content and then the intents layer landed first
as `1.4` and `1.5`). It is one **additive minor**: `service/invoke`, until
now a message between the broker and a provider worker inside the host, also
travels from the host to the core when the provider is a core provider,
carrying two new optional fields, the calling `plugin` and the `provider`, and
the core's `service/result` carries two new optional fields, the echoed
`plugin` and the failure's `code` (not enumerated, so a later minor's code is
not a schema error; a reader treats an unknown one as `failed`). Both lines
carry the routing tag (`scope`, `tenant`). Nothing existing changed, and the
baseline was re-frozen at `1.6` with the `1.5` record kept beside the others.
A core of an older minor drops the line, and the host answers the consumer
`unavailable` when its timeout passes; a host of an older minor never sends
one, so its consumers find no core provider.

Protocol `1.7` is the [`repositories.read`](#repositories-read) capability
(implemented 2026-11-30, RSF-M3; the direction decided 2026-11-26 by the
operator; this wording: _Approved 2026-12-01 by ZK (the RSF-M3 amendments as built)._ Planned as
`1.6` and numbered `1.7` because the core providers took `1.6` first.) It is one **additive minor**:
the optional `repositories` key in the manifest's free-form `capabilities`,
and the new `repositories/query` request with its `repositories/result`
reply, which echoes the query's `requestId` and `plugin`; exactly one of
`remotes` and `error` is set; and the `repositories/register` request with
its `repositories/register-result` reply (exactly one of `canonical` and
`error`). Both lines carry the routing tag (`scope`,
`tenant`). Nothing existing changed, and the baseline is re-frozen at `1.7`
with the `1.6` record kept beside the others. A core of an older minor drops
`repositories/query` as an unknown method, and the host answers the plugin
`unavailable` when its timeout passes, and `repositories/register` the
same way; a host of an older minor never sends them, so its plugins find no
`ctx.repositories`.

Protocol `1.8` (◐ implemented 2026-12-01, RSF-M4; the direction: _Approved 2026-12-01 by ZK (RSF-M4: build the prefix filter, the compare call and repositories/changed)._ this wording:
_Approved 2026-12-03 by ZK (RSF-M4 repositories.read prefix, compare and change notices)._) extends [`repositories.read`](#repositories-read) as one
**additive minor**: the optional `branchPrefix` of `repositories/query`, the
`repositories/compare` request with its `repositories/compare-result` reply
(echoing `requestId` and `plugin`, exactly one of `remotes` and `error`), and
the `repositories/changed` notification from the core (routing tag `scope`,
`tenant`; no `requestId`). The baseline is re-frozen at `1.8` with the `1.7`
record kept. A core of an older minor drops `repositories/compare` (the host
answers `unavailable` at its timeout) and sends no notices; a host of an
older minor never sends a compare and passes no notice on.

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
  no UI); `data.read` / `timeseries` / `sessions.read` reads are denied across tenants and no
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

## Deployment: a packaged server runs plugins

> **Status:** ☐ Proposed 2026-12-17 (PMON-M7 to PMON-M9 in
> [2026-11-04-Promotion-Monitor.milestones.org](../milestones/2026-11-04-Promotion-Monitor.milestones.org)).
> Serves [PF-AREQ8](#pf-areq8). Until it is built, the supervisor starts the
> JavaScript host only from a source checkout (`tsx` and `serve.ts`, found
> upward from the working directory or named in the environment), and no Nix
> output ships the host or a plugin.

The JavaScript plugin host and the plugins Agent Harbor bundles ship in the
Agent Harbor package. A server installed from that package runs plugins
with nothing else on the machine.

### The packaged plugin host

Serves [PF-AREQ8](#pf-areq8).

- **One Nix output,** `agent-harbor-plugin-host`
  (`nix/plugin-host.nix`, to be added by PMON-M7). It holds:
  - `share/agent-harbor/plugin-host/serve.mjs`: `serve.ts` and the host
    modules it imports, compiled to JavaScript at build time, with their
    runtime dependencies (`ajv`, `re2js`) bundled in. `worker.mjs` sits beside
    it, because the host starts each worker from the file next to its own
    module.
  - `share/agent-harbor/plugins/<id>/`: each bundled plugin package, a
    directory holding `ah-plugin.json`, copied as it is in
    `js-libs/plugin-host/plugins/`. Today that is `promotion-monitor` and
    `cloud-fit-monitor`. The test sample `hello-panel` is not shipped.
  - `bin/ah-plugin-host`: a launcher that runs `serve.mjs` with the Node.js
    the package was built with (a Nix store path, so the host never takes a
    `node` from `PATH`). By default the host speaks the protocol on its
    stdin and stdout, as a child of the supervisor. With `--listen-fd` it
    speaks it on the one connection it accepts from a socket that systemd
    passes (fd 3), and exits when that connection closes
    ([The fleet hub](#the-fleet-hub)).
- **Narrow source.** The derivation's source is `js-libs/plugin-host` (its
  `src/`, `plugins/`, `package.json`) and the workspace's lockfile entries for
  its dependencies, and nothing else, so an edit elsewhere in the tree (a
  spec, a crate) does not rebuild it.
- **The server package names it** as `passthru.pluginHost`, so a deployment
  takes the host that was built from the same revision as the server.
- **How the supervisor finds it.**
  - `AH_PLUGIN_HOST_RUNNER`, when set, is the program that runs the serve
    entry: `bin/ah-plugin-host`, or `node`. `AH_PLUGIN_HOST_TSX_BIN`, the
    variable used before, keeps working as a synonym.
  - `AH_PLUGIN_HOST_SERVE_ENTRY` is the entry: `serve.mjs` in a package,
    `serve.ts` in a source checkout. The launcher needs no entry; when the
    runner is `bin/ah-plugin-host` the supervisor passes none.
  - Neither set: the source-checkout search, as before (`node_modules/.bin/tsx`
    and `js-libs/plugin-host/src/serve.ts`, upward from the working directory).
  - `AH_PLUGIN_HOST_PLUGINS_DIR` stays required: no plugins directory, no
    host. A packaged deployment points it at the package's
    `share/agent-harbor/plugins`.
  - When the variables name a file that does not exist, the server logs
    `plugin_host_unavailable reason=<variable> path=<path>` once and starts
    without plugins, as it does with the gate off. It does not crash-loop the
    host.
- **A read-only plugins directory.** The package's plugins directory is in the
  Nix store. A server whose plugins directory is not writable, or that runs in
  socket mode, changes no plugin package. It refuses with
  `plugins-dir-read-only`, naming the directory, and writes nothing:
  - an Extension install that would stage a `[[ui_plugins]]` part;
  - an Extension update that would replace one (`POST /api/v1/extensions/update`);
  - an automatic update, which it does not attempt. Its auto-update pass
    skips such an Extension and logs `plugins-dir-read-only` once.

  Its bundled plugins are enabled and configured as usual
  ([Shared and Tenant Tiers](#shared-and-tenant-tiers-experimental),
  [Plugin Options](#plugin-options)). A new plugin version reaches it only
  with a new package.

### The fleet hub

Serves [PF-AREQ8](#pf-areq8).

On the fleet hub the plugin host runs as **its own systemd service, as a
different user from the hub**, and the hub never runs plugin code itself.
_audit-mgr's security requirement (2026-12-17, review of 96a73375f4), pending
the operator's approval, before plugins are enabled on a server that holds
key material:_ the hub's executor CA, token-signing key and enrollment
database are files, and only a different user keeps plugin code from reading
them. An environment allowlist does not.

The NixOS module `ah-fleet-hub`
([`nix/nixos-modules/ah-fleet-hub.nix`](../nix/nixos-modules/ah-fleet-hub.nix))
has a `plugins` option set. `plugins.enable` (default off) adds what
follows.

**The shared directory and socket.** `/run/ah-plugin-host/` is created by
`systemd-tmpfiles`, owned by the hub's user, group `ah-plugin-host`, mode
`2750` (setgid, so what the hub writes there belongs to the group). It holds
two things and nothing else:

- `host.sock`, the listening socket of `ah-plugin-host.socket`, created by
  systemd, owned by `root:ah-plugin-host`, mode `0660`;
- `enablement.json`, the enablement and options projection the hub writes
  (`AH_PLUGIN_HOST_ENABLEMENT_FILE`), owned by the hub's user, group
  `ah-plugin-host`, mode `0640`. The host reads it on every connection, and
  `plugin/options` still carries option changes in-band.

The hub's service gets `SupplementaryGroups=ah-plugin-host`. Nothing else of
the hub's is shared with the host.

**`ah-plugin-host.service`.** It is socket-activated (`Accept=no`). Its
`ExecStart` is `bin/ah-plugin-host --listen-fd` from `plugins.package`
(default: the server package's `passthru.pluginHost`), a Nix store path, and
its plugins directory is that package's `share/agent-harbor/plugins`. Nothing
is installed, updated or fetched at run time. The service runs with:

- `DynamicUser=yes` and `SupplementaryGroups=ah-plugin-host`;
- `StateDirectory=ah-plugin-host`, which is the host's state root
  (`AH_PLUGIN_HOST_STATE_DIR`). Plugin [storage](#plugin-storage) and
  [time series](#time-series) live there, not under the hub's state;
- filesystem: `ProtectSystem=strict`, `ProtectHome=yes`, `PrivateTmp=yes`,
  `PrivateDevices=yes`, `TemporaryFileSystem=/run`, with only
  `/run/ah-plugin-host/enablement.json` bound back read-only
  (`BindReadOnlyPaths=`). Also `InaccessiblePaths=` over the hub's state
  directory and over `/nix/var/nix/daemon-socket` (the Nix daemon can fetch
  and build). `/run` being empty also hides `/run/agenix`, D-Bus
  (`/run/dbus`), systemd-resolved and the systemd private sockets
  (`/run/systemd`), and the hub's runtime directory;
- **no network of any kind:** `PrivateNetwork=yes`, which also leaves the
  host no abstract unix socket outside its own namespace,
  `RestrictAddressFamilies=AF_UNIX`, and `IPAddressDeny=any`. The listening
  socket systemd passes still works, because a passed descriptor does not
  depend on the namespace. The plugin host needs no network. A plugin reaches
  GitHub only through the server's [`core:github`](#core-providers), and the
  packaged plugins declare no `network` capability. A plugin that declares
  `network` cannot work on the hub, and the host logs
  `plugin_network_unavailable plugin=<id>` once;
- process: `NoNewPrivileges=yes`, an empty `CapabilityBoundingSet=` and
  `AmbientCapabilities=`, `ProtectKernelTunables=yes`,
  `ProtectKernelModules=yes`, `ProtectKernelLogs=yes`,
  `ProtectControlGroups=yes`, `ProtectClock=yes`, `ProtectHostname=yes`,
  `ProtectProc=invisible`, `ProcSubset=pid`, `RestrictNamespaces=yes`,
  `RestrictRealtime=yes`, `RestrictSUIDSGID=yes`, `LockPersonality=yes`,
  `SystemCallArchitectures=native`, `SystemCallFilter=@system-service`
  and `~@privileged @resources`, `UMask=0077`. `MemoryDenyWriteExecute=` is
  not set, because V8's JIT compiler needs writable executable memory;
- no credential at all: no `LoadCredential=`, and no token in its
  environment.

**The hub connects instead of spawning.** `AH_PLUGIN_HOST_SOCKET=<path>`
puts the supervisor in socket mode. It connects to the socket and speaks the
same NDJSON [Plugin Protocol](#plugin-protocol) it speaks over a child's
stdio. It never starts a host process, and it refuses to start in socket mode
when `AH_PLUGIN_HOST_RUNNER`, `AH_PLUGIN_HOST_TSX_BIN` or
`AH_PLUGIN_HOST_SERVE_ENTRY` is also set. What each supervision action
becomes:

- spawn: connect;
- stop, and the stop of a reload: close the connection. The host stops its
  workers and exits when its connection closes, and the next connection
  starts it again;
- a crash: the connection ends, and the supervisor reconnects with the same
  backoff it uses for restarts.

The supervisor's pid slot stays empty in socket mode, because systemd owns
the process.

**Who may use the plugin routes on the hub.** The hub's `/api/v1/plugin/*`
routes (the frame and inbox streams, events, resize, enable, disable) need a
**user login**. On the hub the fallback that takes the tenant from the request
(`X-AH-Tenant`, `?tenant=`, the default `t1`;
[Shared and Tenant Tiers](#shared-and-tenant-tiers-experimental)) is off:
the tenant is always the logged-in user's organization, and a request without
a user login is refused `401`. Machine, fleet and executor credentials
(executor SVIDs, enrollment and bootstrap tokens, fleet API keys) are refused
`403` on these routes. `POST /api/v1/plugin/enable` and `.../disable` need the
**Organization owner or operator** role of the user's organization, the same
role as the [options write](#publishing-options-to-a-server).

**The GitHub token** stays with the server:

- `plugins.githubTokenFile` is passed to `ah-fleet-hub.service` only, through
  `LoadCredential=`. The server accepts a credential file only when it is
  `0600` and owned by its own user, and a `LoadCredential=` file is
  neither. So the hub's start script copies it, running as the hub's user,
  into the hub's `0700` runtime directory as a `0600` file, as it already
  does for the API keys. It then sets `AH_PLUGIN_FORGE_GITHUB_TOKEN_FILE` to
  the copy. The server makes the GitHub calls for `core:github` with it
  ([PF-AREQ5](#pf-areq5)).
- **Which tenants may use it:** `plugins.githubTokenTenants`, a non-empty
  list, passed as `AH_PLUGIN_FORGE_GITHUB_TENANTS`. The server offers
  `core:github` only to plugins enabled for one of these tenants. Any other
  tenant is offered no core provider, even when it enables the monitor, so a
  tenant cannot read the token's organization through the hub. The module
  refuses a token without the list. On this hub the list is the one tenant of
  the operator's organization.
- **What the hub may do with it on a plugin's behalf** (audit-mgr's
  requirement, 2026-12-17): only the read-only calls on this allowlist, which
  lives in `CoreGithubProvider::invoke`
  ([`plugin_forge_github.rs`](../crates/ah-rest-server/src/plugin_forge_github.rs)).
  The `forge.provider@1.1` methods are `id` and `capabilities` (answered
  without a request), and `getBranches`, `listBranches`, `compareRefs` and
  `listPullRequestHeads`. Each is one GraphQL **query** that the server
  builds from the method's validated arguments (an `owner/name`, ref names, a
  branch prefix), sent to one endpoint, `POST` to the configured GraphQL URL
  (`https://api.github.com/graphql` by default). A plugin never supplies
  query text, a URL, a REST path or headers. The server sends no GraphQL
  mutation and no REST request. Any other method is refused `unsupported`,
  and a repository on another forge is refused `invalid`. Adding a method to
  the allowlist is a spec change.
- **What the token is:** a fine-grained personal access token whose resource
  owner is the one organization the monitor reads, with access to that
  organization's repositories only, and read-only repository permissions:
  Metadata, Contents, Pull requests and Commit statuses, all Read; no
  organization or account permission, and no write. If minting it shows that
  the check rollup needs one more read permission, that one is added, read
  only, and recorded here. Its expiry is at most 90 days.
- **Rotation:** a new token is minted before the old one expires (the
  operator, or an agent under the operator's minting rule, audited). It is
  re-encrypted as the same agenix secret, and it takes effect at the hub's
  next system switch, which restarts the hub. The old token is revoked once
  the hub runs with the new one.
- **Revocation:** revoking the token on GitHub (the operator's token
  settings, or the organization's personal access token settings) cuts it
  off at once. The server then gets `401` from GitHub, and the monitor shows
  that reading GitHub failed. Nothing on the hub has to change for the
  revocation to take effect.

Enabling a plugin for a tenant, and its options, are tenant configuration
that the hub keeps in its database (`POST /api/v1/plugin/enable`,
[Publishing options](#publishing-options-to-a-server)). None of it is in the
NixOS module, so changing it needs no rebuild and no restart.

**How this is checked.** `systemd-analyze security ah-plugin-host.service`
rates the unit `OK` or better. A NixOS VM test runs the unit next to the hub
and checks, from inside the unit's sandbox (a probe plugin, or `systemd-run`
with the unit's properties), that it:

- cannot read the hub's state directory, its key files or `/run/agenix`
  (`EACCES` or `ENOENT`);
- cannot open an `AF_INET` or `AF_INET6` socket;
- cannot connect to the Nix daemon's socket, D-Bus, systemd-resolved, the
  systemd private socket, or an abstract unix socket that the hub's side
  listens on;
- has no token in its environment.

The same test checks that the hub still gets the monitor's frames over the
socket, that `/api/v1/plugin/*` refuses an unauthenticated request and an
executor credential, and that a tenant outside
`plugins.githubTokenTenants` is offered no `core:github`.

The hub's sessions are the fleet's sessions, so the monitor's
[`sessions.read`](#sessions-read) on the hub sees every fleet session of
its tenant. It needs no other source to find the session that owns a
repository.

### Publishing options to a server

Serves [PF-AREQ8](#pf-areq8) and [PF-AREQ2](#pf-areq2).

The promotion monitor's campaign map changes whenever the promotions manager
starts or ends a campaign. It is a plugin option (`campaigns`,
[Plugin Options](#plugin-options)), so it belongs to the server that runs
the plugin, and whoever runs the campaigns publishes it there:

- `PUT /api/v1/extensions/{name}/options?scope=tenant`
  ([REST API](REST-Service/API.md) § Extensions), for a plugin's declared
  options. The server validates each value against the plugin's manifest
  (type, and a `json` option's `schema`, [Extensions](Extensions.md)). A value
  that fails is refused, `400` with the key and the schema error, and nothing
  is written. A valid request writes the keys into the caller's tenant's
  `extensions` fragment and sends the running host `plugin/options` at once,
  as a configuration reload does. The caller needs the **Organization owner or
  operator** role of the tenant's organization.
  Only the `tenant` scope is served for plugin options; the other scopes are
  refused `400 scope-unsupported` until a plugin reads them.
- `ah extensions options <NAME> --set KEY=VALUE … [--api-base-url <hub>]`
  ([CLI](CLI/extensions.md)) uses that endpoint in Remote Mode, with the
  caller's login to that server. `--set campaigns=@<file>` reads a `json`
  value from a file.
- The promotions manager runs that command whenever its map changes. Its
  `~/.local/state/promotions/campaigns.json` stays its working copy; the hub
  never reads it.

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
  granted scopes or another plugin's namespaced series. A plugin's `storage`
  directory and its series are keyed by `(tenant, plugin)`
  ([Time series](#time-series), [Plugin storage](#plugin-storage)). `sessions.read` returns
  only the asking worker's tenant's sessions, only their identifying fields,
  and only to a plugin that declared it ([Sessions read](#sessions-read)).
- **Credential isolation.** Secrets are held by the provider that declares them,
  or by the server for a [core provider](#core-providers) (`core:github`'s
  GitHub token never enters the plugin host: not its environment, not a
  protocol line); consumers reach data only through host-brokered service
  calls.
- **Resource budgets.** Per-frame size and per-contribution frame-rate budgets
  prevent a plugin from wedging the render loop; workers are killed and
  restarted with backoff on crash or budget breach.
- **Plugins on a server that holds key material** (the fleet hub holds the
  executor CA, the token-signing key and the enrollment database). Before
  plugins are enabled on such a server, all of the following must hold
  (audit-mgr's security requirements and fleet-review-2's review, 2026-12-17,
  pending the operator's approval):
  - the plugin host runs as a different user from the server, in its own
    hardened systemd unit that cannot read the server's state or secrets, has
    no network and no other local socket, and the server never runs plugin
    code ([The fleet hub](#the-fleet-hub));
  - only packaged plugins run, pinned by Nix store path. The plugins
    directory is the package's, read-only, nothing is fetched at run time, and
    Extension installs, updates and automatic updates are refused
    (`plugins-dir-read-only`);
  - no credential reaches the plugin host. The GitHub token is fine-grained,
    read-only, limited to one organization, readable only by the server's
    service, offered only to the tenants on its list, and used only for the
    allowlisted read-only calls;
  - the plugin routes need a user login, take the tenant from that login
    only, and refuse machine credentials. Enabling a plugin and writing its
    options need the Organization owner or operator role;
  - `sessions.read` gives the monitor only session identity fields, never
    content ([Sessions read](#sessions-read)).
- **The tenant of each request is the host's to say, and the core's to
  check.** The host tags every line it sends the core (`sessions/query`,
  `repositories/*`, `service/invoke`) with the tenant of the worker that asked.
  A plugin cannot name another tenant. The core answers only within that
  tenant and only for a plugin enabled and granted there, whether the host
  runs as a child or as a separate service.
- **The plugin host's environment** carries no credential and no variable
  naming a key file or the server's state, on every server and not only the
  hub. Today the supervisor passes the server's environment on, minus the
  server secrets (`ah_core::server_secrets`) and `GH_TOKEN`/`GITHUB_TOKEN`.
  A host the supervisor starts is started from an explicit allowlist
  instead: `PATH`, `HOME`, `TMPDIR`, `TZ`, `LANG`, `LC_ALL`, `LC_CTYPE`,
  `XDG_STATE_HOME`, `AH_EXPERIMENTAL_PLUGINS`, `AH_PLUGIN_COMMERCIAL`, and
  the host's own settings `AH_PLUGIN_HOST_PLUGINS_DIR`,
  `AH_PLUGIN_HOST_ENABLEMENT_FILE`, `AH_PLUGIN_HOST_STATE_DIR`,
  `AH_PLUGIN_HOST_CORE_PROVIDERS`, `AH_PLUGIN_HOST_SERVICE_TIMEOUT_MS`,
  `AH_PLUGIN_HOST_SESSIONS_TIMEOUT_MS`, `AH_PLUGIN_HOST_TIMESERIES_MAX_POINTS`
  and `AH_PLUGIN_HOST_TIMESERIES_MAX_AGE_DAYS`. On Windows the variables
  Node.js needs to start are added. A debug build (the test suites) also
  passes `AH_PLUGIN_HTTP_FIXTURES`. A release build never does. Anything else
  the server has, such as `AH_HOME` or a key file's path, does not reach it.
  Where the host shares the server's user, this hides paths but does not
  protect files. That is why the hub runs the host as a different user.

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
was renamed to Cloud Setup Mixins to free the name, and the stale
[Notification Routing](Notification-Routing.md) reference to it as "the AH plugin
loader" now points here. That installer and its `EXTRAS` environment variable are
retired ([Cloud-Environments.md](Cloud-Environments.md) § What this replaces); neither
was related to the marketplace.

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
3. **Extension packaging / manifest location.** _Resolved:_ the extension
   manifest is the unified `extension.toml` superset defined in [Extensions](Extensions.md),
   which lists the extension's parts — `[[skills]]` / `[[mcp_servers]]` /
   `[[credentials]]` / `[[plugins]]` and `[[ui_plugins]]` (each referencing a
   per-plugin `ah-plugin.json` directory), so a plugin and its agent pieces share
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
   became Cloud Setup Mixins, since retired; this spec is the Plugin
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

**A separate user for the plugin host on a key-holding server
(2026-12-17).** audit-mgr's security requirement, pending the operator's
approval: it is required before plugins are enabled on such a server, and it
is built as the hub's own systemd unit ([The fleet hub](#the-fleet-hub)).
It does not wait for a general sandboxed spawner (SEC-869). Recorded from
audit-mgr's review of 96a73375f4
(`high-mem-server:~/audit-mgr/findings/pmon-hub-plugin-host-clearance.md`).
