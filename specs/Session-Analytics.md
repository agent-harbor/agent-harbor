---
title: Session Analytics
status: Draft
last_updated: 2026-11-14
---

<!-- cspell:ignore cutime cstime -->

# Session Analytics

## Summary

Session Analytics defines how Agent Harbor collects, aggregates, and presents operational
metrics about agent execution at three tiers — **per-session**, **per-project**, and
**global**. It is the source of truth for _what each metric means_, _where its data comes
from_, _how often it is sampled_, and _how it rolls up_. The metrics surface in two places:

- Inline **indicators** in the session viewer status bar and the WebUI Task Details page
  (prevented-halts count; snapshots + disk footprint) — see
  [`Session-Viewer-Status-Bar.md`](Session-Viewer-Status-Bar.md) and
  [`WebUI-PRD.md`](WebUI-PRD.md).
- A dedicated **Analytics screen** reachable from the TUI dashboard and the WebUI top-bar
  navigation menu — see [`TUI-PRD.md`](TUI-PRD.md) and [`WebUI-PRD.md`](WebUI-PRD.md).

This spec covers the open-source product. Commercial-platform-only metrics (tokens spent per
user, equivalent API-rate cost per subscription/credentials account) layer on top of this
model and are specified in [`Platform-Analytics.md`](../platform/specs/Platform-Analytics.md).

## Goals

- Define a precise collection methodology for each metric so values are comparable across
  sessions, projects, and an organization.
- Reuse existing data sources (recording pipeline, request capture, command tracing, the
  anti-halting resource sampler, FS-snapshot providers) rather than introducing new probes.
- Specify the three aggregation tiers and the rollup model between them.
- Define snapshot/disk accounting and the reclamation operation behind the snapshot
  management modal.
- Specify what each tier of the Analytics screen presents (UX placement lives in the PRDs).

## Non-Goals

- UI layout and keybindings for the indicators, the snapshot management modal, and the
  Analytics screen — those are specified in the PRDs listed above.
- The prevented-halts counting rule (a derivation over objective events) — specified in [`Prevented-Halts-Metric.md`](Prevented-Halts-Metric.md).
- Commercial metrics — specified in [`Platform-Analytics.md`](../platform/specs/Platform-Analytics.md).

## Aggregation Tiers

| Tier        | Scope                                        | Primary use                          |
| ----------- | -------------------------------------------- | ------------------------------------ |
| **Session** | A single agent session                       | Status-bar/Task-Details indicators   |
| **Project** | All sessions across a project's repositories | Per-project Analytics view, heatmaps |
| **Global**  | All sessions the caller may read             | Organization-wide Analytics view     |

**Rollup model.** Metrics are collected at the session tier and rolled up. Counters
(prevented halts, tokens, referenced snapshot bytes) sum across the contained sessions;
exclusive snapshot bytes do not
([Snapshots & disk footprint per session](#snapshots--disk-footprint-per-session)). Time series
(context occupancy, CPU/IO samples, wait time) are stored per session and re-bucketed when
aggregated to project/global, so a project heatmap is the union of its sessions' series.

**Authorization comes before aggregation.** Every tier selects the sessions the caller may
read, with the visibility the session listing applies (the caller's organization, narrowed
to the teams it may see), and only then rolls them up; a total, an empty result and a
drill-down are computed from that selection alone. A materialized rollup or cache is keyed
by that authorized scope. Reporting across organizations is not a tier of this view: it
belongs to the platform operator's own routes
([`Platform-Analytics.md`](../platform/specs/Platform-Analytics.md)).

The **raw inputs** largely exist: per-exchange token/model data in the AHR `LlmRequest`
stream ([`AHR-Event-Fusion.md`](AHR-Event-Fusion.md),
[`LLM-Request-Capture.md`](LLM-Request-Capture.md)), the per-session diagnostic `events`
table, and the durable event-append log. The **derived layer does not exist yet** and must
be built: there is no analytics counter table, no time-series/sample table, and no rollup
code today. The recommended substrate is a small typed sample/counter store written from the
same code that already consumes recorder/`TurnComplete` events, with project/global tiers
computed as `GROUP BY` rollups (or replay-on-read over the per-session event rows) rather
than a bespoke time-series engine. Two join keys also need work (see
[Current Reality and Feasibility](#current-reality-and-feasibility)): **project** is only
stored inside a `runtime_config` JSON blob today (no `projects` table), and **per-user**
attribution does not exist at all in the open-source schema.

## Metric Methodologies

Each metric below specifies: **definition**, **data source**, **sampling cadence**, **unit**,
and **rollup**.

### Session Activity Model (idle, non-idle, turn)

Several metrics below are derived from a single model of when a session is _working_ versus
_waiting on the user_. The model is defined once here so those metrics are consistent.

- **Idle**: the session is idle whenever it has stopped making progress and **requires user
  action to continue** — whether because it asked a question and is waiting for the answer, or
  because it ended its turn and would just sit there until the user tells it to continue
  ([`WebUI-PRD.md`](WebUI-PRD.md) Input Required states;
  [`Long-Horizon-Task-Execution.md`](Long-Horizon-Task-Execution.md) feedback lifecycle).
  **When the Manager continues the session on the user's behalf — answering the question or
  giving a "continue"/steer — the system is considered never to have gone idle** (that interval
  is non-idle active time). This is the Manager-driven prevented halt in
  [`Prevented-Halts-Metric.md`](Prevented-Halts-Metric.md): the system kept the session working
  instead of letting it stall on the user. (An automatic loop-driver continuation needs no user
  action, so it was never idle to begin with.)
  A session paused by a spend budget is idle too: it waits for a human approval from its
  `BudgetCircuitBreakerTripped` to the `SessionResumed` that the approval emits
  ([`Spend-Circuit-Breakers.md`](Spend-Circuit-Breakers.md)), however long that takes.
- **Non-idle (active)**: any wall-clock time the session is not idle — the agent is working.
  This includes model/proxy waits (those are _agent wait time_, not _idle time_) **and any
  interval where the session would have awaited the user but the Manager continued it**.
- **Turn**: a turn opens when the session takes up user input (or at session start) and closes
  at the next moment the session **would await user action and becomes idle**. A
  Manager-driven continuation does **not** close a turn (the session never went idle), so a
  turn may span several Manager exchanges. A turn's duration is the non-idle span of one round
  of work; idle intervals sit _between_ turns and are not part of any turn.

These intervals are reconstructed from session lifecycle boundaries: session start/end
(`sessions.started_at`/`ended_at`, which exist today) and the points where the session
requests human input and later resumes. **Note (current reality):** discrete
idle/feedback-request/resume/turn-boundary events do **not** exist in the recorded event
stream today — the `SessionEvent`/`SessionStatus` enums and the session-file watchers have no
such variants, and `TurnComplete` is an _LLM_ turn, not the human-input turn defined here.
The only durable signal today is the `feedback_requests` table (`created_at` → `updated_at` +
status). Realizing this model therefore requires emitting explicit idle-open / resume /
turn-boundary events (see [Current Reality and Feasibility](#current-reality-and-feasibility)
and [`Session-Events.md`](Session-Events.md)); until then any idle/turn metric is an
approximation derived from feedback records and misses idling that does not go through the
feedback API.

### CPU-time vs. I/O-wait ratio per process

- **Definition.** For each tracked process, the ratio of CPU time consumed to time spent
  blocked in I/O, over a sampling window. Highlights I/O-bound vs. compute-bound work.
- **Data source.** Two samplers. Per command: the anti-halting progress sampler
  ([`Agent-Anti-Halting.md`](Agent-Anti-Halting.md)) keyed by PID, correlated to commands via
  the trace shim's `CommandStart`/`ppid` ([`Command-Execution-Tracing.md`](Command-Execution-Tracing.md));
  it samples only a command suspected of stalling. Per session: the recorder's **session
  resource sampler** ([`OpenTelemetry-Observability-Export.md`](OpenTelemetry-Observability-Export.md)
  § "OpenTelemetry Metrics", "The session resource sampler"), which samples the recorded
  agent's whole process tree continuously — cumulative CPU time (`utime + stime` with the
  waited-for children's `cutime + cstime`) and file bytes read and written (`/proc/<pid>/io`
  `read_bytes` / `write_bytes` plus tmpfs write bytes, defined as the growth of the tmpfs and
  ramfs files the tree holds open for writing, whoever writes them, each file counted once
  however many processes hold it) — while the session exports telemetry,
  on Linux. It reuses the progress sampler's readers (`IoSampler`, and `TmpfsFileScan` beside
  `TmpfsWriteTracker`); it is additional probing, beside the on-demand anti-halting sampler,
  approved by the operator on 2026-11-12. Its windows are session-wide (the whole tree
  summed), so they feed the session's `ah.session.cpu.utilization` and `ah.session.io.bytes`,
  not this per-process ratio, which is derived from per-process samples.
- **Cadence.** The anti-halting sampler at its own interval (~500ms default) while a command
  is suspected stuck; the session resource sampler once a second for the whole session.
- **Important caveat (current reality).** The sampler today records CPU **time**
  (`/proc/<pid>/stat` utime+stime) and I/O **bytes** (`/proc/<pid>/io`), but **not I/O-wait
  time** — `delayacct_blkio_ticks` / PSI are not sampled. So a true CPU-seconds /
  I/O-wait-seconds ratio is **not collectible today**. Two options: (1) ship the metric as
  CPU-time vs. I/O-**bytes** (both already sampled — feasible now), or (2) add Linux
  `delayacct_blkio_ticks` parsing for genuine I/O-wait-seconds (macOS has no easy equivalent
  without entitlements). The unit below assumes option (2); option (1) is the recommended
  first cut.
- **Unit.** Dimensionless ratio (CPU-seconds / I/O-wait-seconds), plus the raw components.
- **Rollup.** Per-process at the session tier; aggregated to a per-project / global
  distribution (e.g. by command name) at higher tiers.

### Agent wait time

- **Definition.** Wall-clock time an agent session spends _waiting_ rather than doing active
  work, decomposed into: waiting on the model (request in flight), waiting on the proxy
  (credential/rate-limit recovery), and waiting on user/Manager input.
- **Data source.** Request-capture timing ([`LLM-Request-Capture.md`](LLM-Request-Capture.md))
  for model/proxy waits; feedback-request and Manager-reply lifecycle
  ([`Long-Horizon-Task-Execution.md`](Long-Horizon-Task-Execution.md)) for input waits.
- **Cadence.** Event-driven (request start/end, feedback open/close).
- **Unit.** Seconds, broken down by wait category. A category's seconds are the union of its
  wait intervals, so two model requests in flight at once count their overlap once; the plain
  sum of request latencies is a separate measure, _request-seconds_.
- **Rollup.** Per session as above; summed and averaged per project/global.

### Average session non-idle (active) time

- **Definition.** The mean non-idle time per session, per the
  [Session Activity Model](#session-activity-model-idle-non-idle-turn) — how long a session
  spends actually working, averaged across sessions.
- **Data source.** The idle/non-idle intervals reconstructed from session lifecycle events.
- **Cadence.** Event-driven; the average recomputed on rollup.
- **Unit.** Seconds (mean per session).
- **Rollup.** Averaged across the sessions in a **project** and **globally**. Per-**user**
  breakdown is commercial-platform-only — see
  [`Platform-Analytics.md`](../platform/specs/Platform-Analytics.md).

### Average turn time

- **Definition.** The mean duration of a **turn** (the non-idle span between taking up user
  input and the next request for user input), per the
  [Session Activity Model](#session-activity-model-idle-non-idle-turn).
- **Data source.** Turn boundaries derived from session lifecycle events (input-received →
  next feedback-request/idle).
- **Cadence.** Event-driven; one observation per closed turn.
- **Unit.** Seconds (mean per turn).
- **Rollup.** Averaged over turns within a session, a **project**, and **globally**.
  Per-**user** breakdown is commercial-platform-only — see
  [`Platform-Analytics.md`](../platform/specs/Platform-Analytics.md).

### Average idle time

- **Definition.** The mean idle time per session — time the session spends waiting for
  actual **human** user input after requesting it, per the
  [Session Activity Model](#session-activity-model-idle-non-idle-turn). Questions the Manager
  resolves on the user's behalf never enter idle time (the session is treated as never having
  gone idle).
- **Data source.** Idle intervals reconstructed from session lifecycle events.
- **Cadence.** Event-driven; one observation per idle interval.
- **Unit.** Seconds (mean per session, and optionally mean per idle interval).
- **Rollup.** Averaged across the sessions in a **project** and **globally**. Per-**user**
  breakdown is commercial-platform-only — see
  [`Platform-Analytics.md`](../platform/specs/Platform-Analytics.md).

### Average human response time to feedback requests

- **Definition.** The mean latency between a session **requesting human input** (a feedback
  request that opens an idle interval) and the **human responding**. Unlike average idle
  time, this is measured **per feedback request** rather than per session, and counts only
  intervals actually ended by a human response — requests the Manager resolves on the user's
  behalf never go idle and are therefore excluded, and requests that end by cancellation,
  expiry, or session termination are recorded as non-responses, not as long response times.
- **Data source.** The feedback-request lifecycle — request opened → human response received
  ([`WebUI-PRD.md`](WebUI-PRD.md) Input Required / feedback flow;
  [`Long-Horizon-Task-Execution.md`](Long-Horizon-Task-Execution.md) feedback lifecycle).
  This is the **best-supported** activity metric today: the `feedback_requests` table carries
  `created_at`, `updated_at` (set on response), and a `status` discriminator
  (`Answered`/`Expired`/`Withdrawn`) — so latency, response rate, and non-response handling
  are all computable now at the session/project/global tiers. (The "exclude Manager-resolved"
  caveat is currently moot — the Manager-answer behavior does not exist yet; see
  [`Prevented-Halts-Metric.md`](Prevented-Halts-Metric.md). The per-user/responding-human cut needs
  the missing identity join — see [Current Reality and Feasibility](#current-reality-and-feasibility).)
- **Cadence.** Event-driven; one observation per human-answered feedback request.
- **Unit.** Seconds (mean per feedback request); response rate (answered / total) reported
  alongside so a low average isn't read as good when many requests went unanswered.
- **Rollup.** Averaged over feedback requests within a session, a **project**, and
  **globally**. Per-**user** breakdown (the responding human) is commercial-platform-only —
  see [`Platform-Analytics.md`](../platform/specs/Platform-Analytics.md).

### Context-size heatmap per project and per agent role

- **Definition.** Context-window occupancy (tokens used / window size) sampled over the life
  of each session, bucketed by **project** and by **agent role**. Roles are the loop-driver
  session roles defined in [`Long-Horizon-Task-Execution.md`](Long-Horizon-Task-Execution.md)
  §Session Roles: `startup_agent`, `planning`, `research`, `implementation`, `coordinator`,
  `reviewer`, `supervisor`.
- **Data source.** The context occupancy of each `main` request, as
  [`LLM-Request-Capture.md` § LRC-AREQ3](LLM-Request-Capture.md#lrc-areq3) defines it (the
  figure the status bar's `N% ctx` shows).
- **Cadence.** Per turn / per request (whenever occupancy changes materially).
- **Unit.** Percent occupancy (and absolute tokens), as a 2-D heatmap (role × time, or
  project × role).
- **Rollup.** Series per (session, role); aggregated to project × role and global × role
  heatmaps.
- **Caveat (current reality).** Two gaps: (1) occupancy is computed **live only** today
  (an in-memory ViewModel reset per session) — it is **not historized**, so the time axis
  needs per-turn samples persisted (feasible by sampling/replaying the already-flowing
  `TurnComplete` events); (2) **agent role is not persisted** anywhere queryable — it is a
  TypeScript loop-driver tag, absent from the `sessions` schema and the canonical `Session`
  record — so the role axis needs a persisted `role` on session records. See
  [Current Reality and Feasibility](#current-reality-and-feasibility).

### Models used per project

- **Definition.** The distinct models invoked within a project and each model's share of
  usage (by request count and by tokens).
- **Data source.** Request capture ([`LLM-Request-Capture.md`](LLM-Request-Capture.md)) — the
  model id and token usage extracted per request.
- **Cadence.** Per request.
- **Unit.** Counts and token totals per model; share as a percentage.
- **Rollup.** Per project (the headline tier for this metric) and global.

### Overall tokens spent per workspace

- **Definition.** Total tokens (input/output, with cache-hit breakdown where available)
  consumed by all sessions belonging to a workspace.
- **Data source.** Normalized token usage from request capture.
- **Cadence.** Per request.
- **Unit.** Tokens (input, output, cached), and a derived total.
- **Rollup.** Summed to the workspace; workspaces aggregate to global.

### Prevented-halts count

- **Definition.** Number of prevented-halt episodes, as defined and counted in
  [`Prevented-Halts-Metric.md`](Prevented-Halts-Metric.md).
- **Data source.** A derivation over the qualifying **objective events** (proxy credential
  rotation, rate-limit absorb, dispatcher restart, `SessionResumed` with deliverer = Manager,
  anti-halting resume-confirmed) — there is no separate event type; the metric is a projection
  with per-source dedup (see [`Prevented-Halts-Metric.md`](Prevented-Halts-Metric.md)).
- **Cadence.** Event-driven.
- **Unit.** Count, broken down by leaf (the `leaf=<key>` dimension; the keys and names are
  [`Prevented-Halts-Metric.md`](Prevented-Halts-Metric.md) § "Leaf counters and their names").
- **Rollup.** Per session (the displayed indicator); summed to project and global.

### Snapshots & disk footprint per session

- **Definition.** The number of filesystem snapshots a session holds and the disk space they
  consume.
- **Data source.** The active FS-snapshot provider (`zfs`, `btrfs`, `agentharborfs`, `git`, per the
  TUI/WebUI FS-snapshot selection), queried for the session's snapshots and their on-disk
  size. The WebUI AgentHarborFS Snapshot Browser already surfaces a provider storage-usage bar and
  snapshot count (`WebUI-PRD.md` §AgentHarborFS Snapshot Browser) and is backed by
  `GET /api/v1/sessions/:id/snapshots`.
- **Cadence.** On snapshot create/delete and on demand when an indicator/modal is opened.
- **Unit.** Count and bytes.
- **Rollup.** Per session (the displayed indicator). Nominal bytes sum to project and global
  as _referenced_ bytes. Exclusive bytes do not sum to a storage cost (a block shared by two
  snapshots is exclusive to neither), so project and global show the provider's _physical_
  snapshot allocation for the scope where the provider reports one, and "unknown" otherwise
  ([Snapshot Disk Accounting & Reclamation](#snapshot-disk-accounting--reclamation)).

## Snapshot Disk Accounting & Reclamation

The snapshots+disk indicator and the **snapshot management modal** (specified in
[`Agent-Activity-TUI-PRD.md`](Agent-Activity-TUI-PRD.md) and [`WebUI-PRD.md`](WebUI-PRD.md))
are backed by the following methodology:

- **Per-session disk usage.** Computed per provider. Where the provider distinguishes
  _exclusive_ (referenced only by this snapshot) from _shared_ bytes (e.g. ZFS/btrfs CoW),
  the modal reports both the snapshot's nominal size and the **reclaimable** bytes (what is
  actually freed if deleted), since deleting a snapshot whose blocks are shared frees less
  than its nominal size.
- **Deletability.** The session's current/active snapshot and any snapshot that is a branch
  point with live descendants are non-deletable (or guarded behind explicit confirmation),
  to avoid breaking time-travel/branch flows ([`ah-agent-record.md`](ah-agent-record.md)).
- **What a selection frees.** Deleting several snapshots can free more than the sum of their
  reclaimable bytes, since blocks shared only among them are freed too. The modal shows the
  provider's estimate for deleting the selection together where the provider gives one
  (ZFS: a dry-run destroy of the set), and otherwise the sum of the selected snapshots'
  reclaimable bytes labelled as a lower bound ("frees at least").
- **Reclaim operation.** Deleting a selection of snapshots recomputes the per-session
  footprint and updates the indicator live. The operation reuses the snapshots REST surface;
  a delete/reclaim verb is added there (see milestones).
- **Aggregate view.** Project/global tiers present referenced and physical snapshot storage
  (physical where the provider reports it, "unknown" otherwise) so operators can find the
  costliest sessions/projects to reclaim; they never present a sum of exclusive bytes as a
  storage total.
- **Per-provider reality (current).** The provider trait already exposes the right shape —
  `SnapshotUsage { used_bytes (exclusive/reclaimable), referenced_bytes (nominal) }` — and
  **ZFS** (`zfs list -o used,referenced`) and **btrfs** (`qgroup show -e`, needs quotas
  enabled) report both. **AgentHarborFS-interpose** and the **git** provider cannot report
  exclusive bytes (content lives on the host / no override) — these report nominal only or
  "not reportable". Today the session-scoped REST listing hardcodes `provider:"agentharborfs"` and
  ships nominal `size_bytes`, so surfacing reclaimable bytes requires threading
  `snapshot_usage()` through REST. Deletion is wired end-to-end only for AgentHarborFS via
  `DELETE /api/v1/snapshots/:id`; ZFS/btrfs deletion exists at the daemon layer and needs a
  trait-level verb plus the active/branch-point guard (`used_in_branches` data exists for
  the guard). The modal should label non-reportable providers honestly rather than show a
  wrong reclaimable figure.

## Analytics Screen (shared data requirements)

The Analytics screen is presented in the TUI (entered from the dashboard) and the WebUI
(entered from the top-bar navigation menu). This section is the source of truth for _what
data_ each tier shows; placement, navigation, and styling are in the PRDs.

- **Session view.** Prevented halts (by `kind`), agent wait-time breakdown, CPU/IO ratio
  per process, context occupancy over time, models used, tokens, snapshots + disk footprint,
  the session's non-idle/idle time and turn durations, and human response time to its
  feedback requests.
- **Project view.** Context heatmap (role × time) for the project, models used per project,
  tokens, prevented-halts totals, aggregate snapshot storage, per-process CPU/IO
  distribution, average session non-idle time, average turn time, average idle time, and
  average human response time to feedback requests.
- **Global view.** Organization-wide rollups of all the above, over the sessions the caller
  may read; on the commercial platform,
  this view also hosts the per-user token metric, the per-subscription equivalent API-rate
  cost, the per-user activity breakdowns (including human response time), and average
  concurrent sessions per user from
  [`Platform-Analytics.md`](../platform/specs/Platform-Analytics.md).

## Commercial Platform Extension

The commercial platform adds metrics that depend on authenticated user identity and billing
data: **overall tokens spent per user**, **equivalent API-rate cost per subscription
(credentials account)**, **per-user breakdowns** of average session non-idle time, average
turn time, average idle time, and average human response time to feedback requests, and
**average concurrent sessions per user**. Their methodology and rollup are specified in
[`Platform-Analytics.md`](../platform/specs/Platform-Analytics.md), layered on the tiers,
the [Session Activity Model](#session-activity-model-idle-non-idle-turn), and the data
sources defined here.

## Current Reality and Feasibility

A codebase feasibility review (2026-06-24) established what is collectible today versus what
must be built. This section is the authoritative status; the per-metric "caveat" notes above
defer to it. Verdicts: **Ready** (raw data exists; only a rollup query/view is missing),
**Plumbing** (the signal is computed but not emitted/exposed, or a join exists but no
rollup), **New instrumentation** (the data is not collected at all today).

| Metric                                                           | Verdict                            | Key gap                                                                                                         |
| ---------------------------------------------------------------- | ---------------------------------- | --------------------------------------------------------------------------------------------------------------- |
| Tokens per workspace                                             | Ready                              | session→workspace exists; needs sum-over-`TokenUsage` rollup                                                    |
| Models used per project                                          | Ready                              | `model` on every `LlmRequest`; needs group-by + project join                                                    |
| Human response time to feedback                                  | Ready                              | `feedback_requests.created_at/updated_at/status` is sufficient                                                  |
| Snapshot count + nominal bytes                                   | Ready (AgentHarborFS)              | other providers via trait, not yet via REST                                                                     |
| Snapshot reclaimable bytes                                       | Plumbing                           | `SnapshotUsage.used_bytes` exists for ZFS/btrfs; not threaded to REST; N/A for git & AgentHarborFS-interpose    |
| Snapshot delete/reclaim                                          | Plumbing                           | AgentHarborFS wired; ZFS/btrfs need a trait verb + active/branch-point guard                                    |
| `proxy_credential_switch` / `proxy_rate_limit_absorbed`          | Plumbing                           | proxy computes these but only `warn!`-logs them; promote to typed events                                        |
| `dispatcher_restart`                                             | Plumbing                           | loop-driver restart emits `phase_change`; needs a keyed event + `campaign_id`                                   |
| CPU vs I/O-wait ratio                                            | New instrumentation                | sampler records I/O **bytes** + CPU **time**, not I/O-**wait time** (use bytes, or add `delayacct_blkio_ticks`) |
| Agent wait time                                                  | New instrumentation                | no request-start/latency captured; proxy-wait measured but discarded to logs                                    |
| Session Activity Model (idle/non-idle/turn) + the three averages | New instrumentation                | no idle/resume/turn-boundary events; only the feedback table gives partial signal                               |
| `manager_reply`                                                  | New behavior, then instrumentation | the Manager-answers-on-behalf behavior does not exist yet                                                       |
| `anti_halting` events                                            | New instrumentation                | anti-halting emits detections, not resume-confirmed events; no `session_id`/`intervention_id` for idempotency   |
| Context-size heatmap                                             | New instrumentation                | occupancy is live-only (not historized); agent `role` not persisted                                             |
| Analytics rollup store                                           | New instrumentation (greenfield)   | no counter/time-series tables, no aggregation code today                                                        |

**Highest-leverage prerequisites** (all scoped as concrete milestones — nothing deferred):
(1) a small typed sample/counter store with `GROUP BY`/replay rollups — the landing pad
everything else needs; (2) persisted **`role`** and indexed **`project_id`** on session
records (today role is a TS-only tag and project lives in a `runtime_config` JSON blob);
(3) the canonical **session lifecycle events** (`SessionStarted`/`AwaitingInput`/`Resumed`/
`Ended`) — built by the [Session Lifecycle](Session-Lifecycle.md) initiative, which this
campaign depends on; (4) promoting the proxy's credential-switch / rate-limit-absorb
transitions from logs to typed **objective events** the prevented-halts processor reads (no
bespoke event type); (5) the **`manager_reply`** behavior
— built by the Manager Decision-Making initiative on top of the [Session](Session-Lifecycle.md)
abstraction (the Manager answering a parked question and resuming the session). Per-user/
commercial prerequisites (the `created_by_user_id` join, a token meter, a price table,
per-request account stamping) are tracked in
[`Platform-Analytics.md`](../platform/specs/Platform-Analytics.md). The Session abstraction
itself ([Session Lifecycle](Session-Lifecycle.md)) is the cross-cutting foundation for the
lifecycle events, `manager_reply`, and session-leadership migration.

## Cross-References

- [`Prevented-Halts-Metric.md`](Prevented-Halts-Metric.md) — the prevented-halts counting rule (derivation over objective events).
- [`LLM-Request-Capture.md`](LLM-Request-Capture.md) — token/model/timing source.
- [`Command-Execution-Tracing.md`](Command-Execution-Tracing.md),
  [`AHR-Event-Fusion.md`](AHR-Event-Fusion.md) — process and session event sources.
- [`Agent-Anti-Halting.md`](Agent-Anti-Halting.md) — resource sampler feeding CPU/IO metrics.
- [`Long-Horizon-Task-Execution.md`](Long-Horizon-Task-Execution.md) — agent roles for the
  context heatmap.
- [`ah-agent-record.md`](ah-agent-record.md), [`Agent-Activity-TUI-PRD.md`](Agent-Activity-TUI-PRD.md),
  [`TUI-PRD.md`](TUI-PRD.md), [`WebUI-PRD.md`](WebUI-PRD.md) — indicators, snapshot modal,
  and Analytics screen UX.
- [`Platform-Analytics.md`](../platform/specs/Platform-Analytics.md) — commercial metrics.

## Implementation

- [`crates/ah-analytics`](../crates/ah-analytics): Session analytics engine, metric computation, and aggregation routines
- [`crates/ah-recorder`](../crates/ah-recorder): AHR binary recording capture, event stream indexing, and span tracking
- [`crates/ah-rest-server/src/ahr_events.rs`](../crates/ah-rest-server/src/ahr_events.rs): REST event publishing and SSE streaming for analytics dashboards

## Key Integration Tests

- [`crates/ah-analytics/tests/prevented_halts.rs`](../crates/ah-analytics/tests/prevented_halts.rs): Verification of prevented-halts metric calculation and telemetry emissions
- [`crates/ah-analytics/tests/verification.rs`](../crates/ah-analytics/tests/verification.rs): Statistical accuracy and aggregation validation across recorded sessions

### Native CLI turn boundaries

Claude's per-session `Stop` hook emits `SessionAwaitingInput` with source
`claude-stop-hook`. `UserPromptSubmit` emits `SessionResumed` attributed to the
human. The hook uses recorder IPC independently of filesystem snapshots, so a
missing snapshot provider does not suppress the lifecycle signal.

For Codex recordings, the native `task_complete` event is turn-end evidence.
The recorder labels the resulting wait `codex-task-complete`. Assistant
preambles, silent reasoning and model/proxy waits are insufficient, regardless
of their duration. A subsequent native work event resumes the session.

Native activity forwarding uses a bounded queue so a slow daemon cannot block
PTY or recorder IPC handling. Queue overflow is counted and logged; the native
recording retains the durable activity when live projection is unavailable.

Launch VCS metadata must remove URL credentials before storage. Session failure
reasons preserve the first causal error, not later cleanup diagnostics. Exported
agent text is labelled external and rendered as literal Markdown content.

Session inspection projects these durable boundaries as `awaiting_input` and
`awaiting_input_source`. The last three events populate `recent_events`; activity
advances `updatedAt`. Public event timestamps and history cursors use milliseconds,
including when the underlying recording used legacy seconds.
